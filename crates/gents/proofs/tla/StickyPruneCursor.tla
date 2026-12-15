---- MODULE StickyPruneCursor ----
\* lean: Compaction.PruneCursor.shouldAdvancePruneCursor, Compaction.PruneCursor.decidePruneWriteFinite, PromptAssembly.RequestContext.keepsStoredContext
\* crates: gents, gents-session, gents-loop
\* models: Compaction.PruneCursor.decideWrite, Compaction.PruneCursor.effectivePruneCursor
EXTENDS Naturals, Sequences, FiniteSets, LeanDecision_Compaction_PruneCursor, LeanDecision_PromptAssembly_RequestContext

\* Concurrent request workers (including stale-lease / competing writers),
\* clock progression, in-flight crash/recovery, unconsumed local checkpoint
\* precedence (`ProviderContextReduction`), and session compaction over one
\* durable `PruneEntry` chain.
\*
\* Every pure decision (`shouldAdvancePruneCursor`, `decidePruneWriteFinite`,
\* `keepsStoredContext`) is read from the generated Lean tables.
\*
\* Timing alignment with Lean:
\* - `lastTouch` updates at dispatch (`startedAtSec`), matching `CacheEvidence.touched`.
\* - Each fresh request publishes its Turn-0 `<context>` + body rows at entry
\*   with its real `currentStart` so `keepsStoredContext(_, TRUE, _)` is exercised
\*   on every dispatch and resume.
\*
\* Safeguards, each removed by one constant:
\*   RespectCacheTtl            fresh entry consults Lean `shouldAdvancePruneCursor`
\*                              and `CommitPrune` re-checks coldness at commit;
\*   UseLeanContextRetention    context filtering consults Lean `keepsStoredContext`
\*                              rather than dropping prior `<context>` rows while warm;
\*   CommitBeforeDispatch       staged `PruneEntry` commits before dispatch so
\*                              in-flight crash + resume reproduces the exact prefix;
\*   CheckCompactionGenOnCommit `decidePruneWriteFinite` checks `compactionTipMatches`
\*                              and manifest validity against live `compactionCursor`.

CONSTANTS
  RespectCacheTtl,
  UseLeanContextRetention,
  CommitBeforeDispatch,
  CheckCompactionGenOnCommit

Workers == {"w1", "w2"}
MaxSeq == 6
MaxTime == 3
Ttl == 2

IsContextRow(s) == s % 2 = 1

EffectivePruneCursor(cc, chain) ==
  IF Len(chain) = 0 THEN 0
  ELSE LET latest == chain[Len(chain)].cursor
       IN IF latest > cc THEN latest ELSE 0

RenderRow(s, pruneCur, currentStart) ==
  LET covered == pruneCur > 0 /\ s <= pruneCur
      isCurrent == s >= currentStart
  IN IF IsContextRow(s) THEN
       LET keep == IF UseLeanContextRetention
                   THEN keepsStoredContext("dispatch", isCurrent, covered)
                   ELSE isCurrent
       IN IF keep THEN "ctx" ELSE "drop"
     ELSE
       IF covered THEN "stub" ELSE "raw"

ProjectPrefix(len, cc, pruneCur, currentStart) ==
  [s \in 1..len |->
     IF s <= cc THEN "compacted"
     ELSE RenderRow(s, pruneCur, currentStart)]

VARIABLES
  now,
  lastTouch,
  storedLen,
  compactionCursor,
  compactionGen,
  pruneChain,
  lastSent,
  sessionLease,
  worker

vars == <<now, lastTouch, storedLen, compactionCursor, compactionGen,
          pruneChain, lastSent, sessionLease, worker>>

IdleWorker ==
  [phase |-> "idle",
   resume |-> FALSE,
   currentStart |-> 1,
   obsPruneGen |-> 0,
   obsCompGen |-> 0,
   obsCompCursor |-> 0,
   stagedCursor |-> 0,
   hasLocalCheckpoint |-> FALSE,
   localProj |-> [s \in 1..1 |-> "ctx"],
   localLen |-> 1,
   inFlightSent |-> FALSE,
   inFlightCompGen |-> 0,
   inFlightLen |-> 1,
   inFlightProj |-> [s \in 1..1 |-> "ctx"],
   dispatchedCursor |-> 0,
   dispatchedAuthOk |-> TRUE,
   dispatchedWarmExtendsOk |-> TRUE,
   dispatchedResumeMatchesOk |-> TRUE,
   dispatchedProj |-> [s \in 1..1 |-> "ctx"],
   dispatchedLen |-> 1]

Init ==
  /\ now = 0
  /\ lastTouch = 0
  /\ storedLen = 2
  /\ compactionCursor = 0
  /\ compactionGen = 0
  /\ pruneChain = <<>>
  /\ lastSent = [valid |-> TRUE,
                 isLocal |-> FALSE,
                 compGen |-> 0,
                 pruneGen |-> 0,
                 len |-> 2,
                 proj |-> ProjectPrefix(2, 0, 0, 1)]
  /\ sessionLease = "none"
  /\ worker = [w \in Workers |-> IdleWorker]

IsCold ==
  IF lastTouch < 0 THEN TRUE
  ELSE now >= lastTouch + Ttl

\* Candidate cursor strictly above compactionCursor and effective prune cursor,
\* strictly before `activeMin` (the current request's published Turn-0 row),
\* landing on an even (non-context, completed-request) boundary.
CandidateCursor(cc, effPrune, activeMin) ==
  LET prior == IF cc > effPrune THEN cc ELSE effPrune
      cands == { s \in 1..(activeMin - 1) : s % 2 = 0 /\ s > prior }
  IN IF cands = {} THEN 0
     ELSE CHOOSE c \in cands : \A x \in cands : c >= x

\* Step 1: Fresh request publishes its Turn-0 `<context>` + prompt rows (`curStart..newLen`)
\* and decides via Lean `shouldAdvancePruneCursor` whether to stage a `PruneEntry`.
ObserveFresh(w) ==
  /\ worker[w].phase = "idle"
  /\ sessionLease = "none"
  /\ storedLen + 2 <= MaxSeq
  /\ LET curStart == storedLen + 1
         newLen == storedLen + 2
         eff == EffectivePruneCursor(compactionCursor, pruneChain)
         cand == CandidateCursor(compactionCursor, eff, curStart)
         shouldAdv ==
           IF RespectCacheTtl
           THEN shouldAdvancePruneCursor("cache_ttl", FALSE, IsCold, TRUE, cand > 0)
           ELSE (cand > 0)
     IN /\ storedLen' = newLen
        /\ sessionLease' = w
        /\ worker' = [worker EXCEPT ![w] =
             [@ EXCEPT
               !.phase = IF shouldAdv THEN "staged" ELSE "observed",
               !.resume = FALSE,
               !.currentStart = curStart,
               !.obsPruneGen = Len(pruneChain),
               !.obsCompGen = compactionGen,
               !.obsCompCursor = compactionCursor,
               !.stagedCursor = IF shouldAdv THEN cand ELSE 0,
               !.hasLocalCheckpoint = FALSE,
               !.inFlightSent = FALSE]]
  /\ UNCHANGED <<now, lastTouch, compactionCursor, compactionGen, pruneChain, lastSent>>

\* Step 2a: Commit staged `PruneEntry` via Lean `decidePruneWriteFinite` CAS.
\* When `RespectCacheTtl` holds, re-checks coldness at commit so another worker
\* warming the cache between observe and commit aborts the stale cold prune.
CommitPrune(w) ==
  /\ worker[w].phase = "staged"
  /\ Len(pruneChain) < 2
  /\ LET st == worker[w]
         stillCold == IF RespectCacheTtl THEN IsCold ELSE TRUE
         pruneTipMatches == st.obsPruneGen = Len(pruneChain)
         compTipMatches == IF CheckCompactionGenOnCommit
                           THEN st.obsCompGen = compactionGen
                           ELSE TRUE
         eff == EffectivePruneCursor(compactionCursor, pruneChain)
         checkedCC == IF CheckCompactionGenOnCommit THEN compactionCursor ELSE st.obsCompCursor
         prior == IF checkedCC > eff THEN checkedCC ELSE eff
         cursorValid == st.stagedCursor > prior /\ st.stagedCursor < st.currentStart
         manifestNonEmpty == st.stagedCursor > compactionCursor
         manifestValid == IF CheckCompactionGenOnCommit THEN manifestNonEmpty ELSE TRUE
         existing ==
           IF st.obsPruneGen < Len(pruneChain) THEN
             LET row == pruneChain[st.obsPruneGen + 1]
             IN IF row.req = w /\ row.cursor = st.stagedCursor /\ row.obsCompGen = st.obsCompGen
                THEN "exact_match"
                ELSE IF row.req = w THEN "same_request_different_payload"
                ELSE "different_request"
           ELSE "absent"
         outcome == decidePruneWriteFinite(
                      pruneTipMatches, compTipMatches, cursorValid,
                      manifestValid, TRUE, existing)
     IN IF ~stillCold THEN
          \* Another worker warmed the cache before our commit -> drop staged prune and dispatch warm
          /\ UNCHANGED pruneChain
          /\ worker' = [worker EXCEPT ![w] =
               [@ EXCEPT
                 !.phase = "observed",
                 !.obsPruneGen = Len(pruneChain),
                 !.obsCompGen = compactionGen,
                 !.obsCompCursor = compactionCursor,
                 !.stagedCursor = 0]]
        ELSE IF outcome = "create" THEN
          /\ pruneChain' = Append(pruneChain,
               [req |-> w, cursor |-> st.stagedCursor,
                obsCompGen |-> st.obsCompGen,
                manifestAboveCompaction |-> manifestNonEmpty])
          /\ worker' = [worker EXCEPT ![w] =
               [@ EXCEPT
                 !.phase = "observed",
                 !.obsPruneGen = Len(pruneChain) + 1,
                 !.stagedCursor = 0]]
        ELSE IF outcome = "idempotent_replay" THEN
          /\ UNCHANGED pruneChain
          /\ worker' = [worker EXCEPT ![w] =
               [@ EXCEPT
                 !.phase = "observed",
                 !.obsPruneGen = Len(pruneChain),
                 !.stagedCursor = 0]]
        ELSE
          /\ UNCHANGED pruneChain
          /\ worker' = [worker EXCEPT ![w] =
               [@ EXCEPT
                 !.phase = "observed",
                 !.obsPruneGen = Len(pruneChain),
                 !.obsCompGen = compactionGen,
                 !.obsCompCursor = compactionCursor,
                 !.stagedCursor = 0]]
  /\ UNCHANGED <<now, lastTouch, storedLen, compactionCursor, compactionGen, lastSent, sessionLease>>

\* Step 2b (Broken path when CommitBeforeDispatch = FALSE): dispatch staged view before commit.
DispatchBeforeCommit(w) ==
  /\ ~CommitBeforeDispatch
  /\ worker[w].phase = "staged"
  /\ LET st == worker[w]
         eff == EffectivePruneCursor(compactionCursor, pruneChain)
         proj == ProjectPrefix(storedLen, st.obsCompCursor, st.stagedCursor, st.currentStart)
         authOk == st.stagedCursor = eff
     IN /\ lastTouch' = now
        /\ worker' = [worker EXCEPT ![w] =
             [@ EXCEPT
               !.phase = "dispatched",
               !.dispatchedCursor = st.stagedCursor,
               !.dispatchedAuthOk = authOk,
               !.dispatchedWarmExtendsOk = TRUE,
               !.dispatchedResumeMatchesOk = TRUE,
               !.dispatchedProj = proj,
               !.dispatchedLen = storedLen,
               !.inFlightSent = TRUE,
               !.inFlightCompGen = st.obsCompGen,
               !.inFlightLen = storedLen,
               !.inFlightProj = proj]]
  /\ UNCHANGED <<now, storedLen, compactionCursor, compactionGen, pruneChain, lastSent, sessionLease>>

\* Step 3: Dispatch provider call using the committed projection (or unconsumed local
\* `ProviderContextReduction` checkpoint on recovery). Updates `lastTouch` at dispatch start.
DispatchObserved(w) ==
  /\ worker[w].phase = "observed"
  /\ LET st == worker[w]
         activePruneGen == Len(pruneChain)
         eff == EffectivePruneCursor(compactionCursor, pruneChain)
         genCurrent == st.obsPruneGen = activePruneGen /\ st.obsCompGen = compactionGen
         proj == IF st.hasLocalCheckpoint THEN st.localProj
                 ELSE ProjectPrefix(storedLen, compactionCursor, eff, st.currentStart)
         pLen == IF st.hasLocalCheckpoint THEN st.localLen ELSE storedLen
         \* Goal property 1: if cache is warm at dispatch (and not restoring a local
         \* reduction) under the same compactionGen and same pruneGen (or when
         \* RespectCacheTtl was bypassed, even if pruneGen moved while warm!), prefix
         \* must extend lastSent.proj.
         warmExtendsOk ==
           IF ~st.hasLocalCheckpoint /\ lastSent.valid /\ ~lastSent.isLocal /\ ~IsCold /\
              st.obsCompGen = lastSent.compGen /\ pLen >= lastSent.len /\
              (activePruneGen = lastSent.pruneGen \/ ~RespectCacheTtl)
           THEN \A s \in 1..lastSent.len : proj[s] = lastSent.proj[s]
           ELSE TRUE
         \* Goal property 2: if resuming after an in-flight crash under the same
         \* compactionGen and no newer cold prune landed after the crash, resumed
         \* projection must match the in-flight projection.
         resumeMatchesOk ==
           IF st.resume /\ st.inFlightSent /\ st.obsCompGen = st.inFlightCompGen /\
              pLen >= st.inFlightLen
           THEN \A s \in 1..st.inFlightLen : proj[s] = st.inFlightProj[s]
           ELSE TRUE
         authOk == st.hasLocalCheckpoint \/ (eff = EffectivePruneCursor(compactionCursor, pruneChain))
     IN IF genCurrent \/ st.hasLocalCheckpoint THEN
          /\ lastTouch' = now
          /\ lastSent' = [valid |-> TRUE,
                          isLocal |-> st.hasLocalCheckpoint,
                          compGen |-> st.obsCompGen,
                          pruneGen |-> activePruneGen,
                          len |-> pLen,
                          proj |-> proj]
          /\ worker' = [worker EXCEPT ![w] =
               [@ EXCEPT
                 !.phase = "dispatched",
                 !.dispatchedCursor = eff,
                 !.dispatchedAuthOk = authOk,
                 !.dispatchedWarmExtendsOk = warmExtendsOk,
                 !.dispatchedResumeMatchesOk = resumeMatchesOk,
                 !.dispatchedProj = proj,
                 !.dispatchedLen = pLen,
                 !.inFlightSent = TRUE,
                 !.inFlightCompGen = st.obsCompGen,
                 !.inFlightLen = pLen,
                 !.inFlightProj = proj]]
        ELSE
          /\ UNCHANGED <<lastTouch, lastSent>>
          /\ worker' = [worker EXCEPT ![w] =
               [@ EXCEPT
                 !.obsPruneGen = activePruneGen,
                 !.obsCompGen = compactionGen,
                 !.obsCompCursor = compactionCursor]]
  /\ UNCHANGED <<now, storedLen, compactionCursor, compactionGen, pruneChain, sessionLease>>

\* Step 4a: Crash either after commit before send (`observed`) OR while in flight (`dispatched`).
\* Keeps the session lease held by the crashed request until resumed (Gents does not start
\* a newer request ahead of an unfinished active request in the same session).
CrashWorker(w) ==
  /\ worker[w].phase \in {"observed", "dispatched"}
  /\ worker' = [worker EXCEPT ![w] = [@ EXCEPT !.phase = "crashed"]]
  /\ UNCHANGED <<now, lastTouch, storedLen, compactionCursor, compactionGen,
                 pruneChain, lastSent, sessionLease>>

\* Step 4b: Resume crashed worker. Branches on Lean `shouldAdvancePruneCursor(..., TRUE, ...)`
\* rather than using it as an enabling guard; preserves unconsumed local checkpoint if any.
ResumeCrashed(w) ==
  /\ worker[w].phase = "crashed"
  /\ LET st == worker[w]
         eff == EffectivePruneCursor(compactionCursor, pruneChain)
         cand == CandidateCursor(compactionCursor, eff, st.currentStart)
         shouldAdv == shouldAdvancePruneCursor("cache_ttl", TRUE, IsCold, TRUE, cand > 0)
     IN worker' = [worker EXCEPT ![w] =
          [@ EXCEPT
            !.phase = IF shouldAdv THEN "staged" ELSE "observed",
            !.resume = TRUE,
            !.obsPruneGen = Len(pruneChain),
            !.obsCompGen = compactionGen,
            !.obsCompCursor = compactionCursor,
            !.stagedCursor = IF shouldAdv THEN cand ELSE 0]]
  /\ UNCHANGED <<now, lastTouch, storedLen, compactionCursor, compactionGen,
                 pruneChain, lastSent, sessionLease>>

\* Step 4c: Save a request-local `ProviderContextReduction` checkpoint while dispatched
\* (models unconsumed local checkpoint precedence on subsequent crash/recovery).
SaveLocalCheckpoint(w) ==
  /\ worker[w].phase = "dispatched"
  /\ ~worker[w].hasLocalCheckpoint
  /\ worker' = [worker EXCEPT ![w] =
       [@ EXCEPT
         !.hasLocalCheckpoint = TRUE,
         !.localProj = worker[w].dispatchedProj,
         !.localLen = worker[w].dispatchedLen]]
  /\ UNCHANGED <<now, lastTouch, storedLen, compactionCursor, compactionGen,
                 pruneChain, lastSent, sessionLease>>

\* Step 4d: Complete dispatch cleanly and release the session lease.
CompleteDispatch(w) ==
  /\ worker[w].phase = "dispatched"
  /\ sessionLease' = "none"
  /\ worker' = [worker EXCEPT ![w] = IdleWorker]
  /\ UNCHANGED <<now, lastTouch, storedLen, compactionCursor, compactionGen,
                 pruneChain, lastSent>>

\* Step 5: Advance clock (within or past TTL).
AdvanceClock ==
  /\ now < MaxTime
  /\ now' = now + 1
  /\ UNCHANGED <<lastTouch, storedLen, compactionCursor, compactionGen,
                 pruneChain, lastSent, sessionLease, worker>>

\* Step 6: Session compaction advances compactionCursor & compactionGen
\* (may advance partially so a racing prune commit must detect the stale compactionGen).
CommitCompaction ==
  /\ compactionGen < 2
  /\ \E c \in (compactionCursor + 1)..storedLen :
       /\ c % 2 = 0
       /\ compactionCursor' = c
       /\ compactionGen' = compactionGen + 1
  /\ UNCHANGED <<now, lastTouch, storedLen, pruneChain, lastSent, sessionLease, worker>>

\* Bounded-horizon stuttering once all finite counters reach their model caps.
HorizonStutter ==
  /\ now = MaxTime
  /\ storedLen + 2 > MaxSeq
  /\ sessionLease = "none"
  /\ UNCHANGED vars

Next ==
  \/ \E w \in Workers :
       \/ ObserveFresh(w)
       \/ CommitPrune(w)
       \/ DispatchBeforeCommit(w)
       \/ DispatchObserved(w)
       \/ CrashWorker(w)
       \/ ResumeCrashed(w)
       \/ SaveLocalCheckpoint(w)
       \/ CompleteDispatch(w)
  \/ AdvanceClock
  \/ CommitCompaction
  \/ HorizonStutter

Spec == Init /\ [][Next]_vars

\* ---------------- Goal Invariants ----------------

WarmDispatchExtendsLastSent ==
  \A w \in Workers :
    worker[w].phase = "dispatched" => worker[w].dispatchedWarmExtendsOk

DispatchMatchesAuthorizedCursor ==
  \A w \in Workers :
    worker[w].phase = "dispatched" => worker[w].dispatchedAuthOk

ResumedDispatchMatchesInFlight ==
  \A w \in Workers :
    worker[w].phase = "dispatched" => worker[w].dispatchedResumeMatchesOk

CommitManifestValidAboveCompaction ==
  \A i \in 1..Len(pruneChain) :
    /\ pruneChain[i].cursor <= storedLen
    /\ pruneChain[i].manifestAboveCompaction
    /\ (i > 1 => pruneChain[i - 1].cursor < pruneChain[i].cursor)

====

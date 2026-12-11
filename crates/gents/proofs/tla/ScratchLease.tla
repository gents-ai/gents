---- MODULE ScratchLease ----
\* lean: Scratch.disposition, Scratch.staysDue
\* crates: gents-store
\* models: Scratch.nextGeneration
EXTENDS Naturals, FiniteSets, LeanDecision_Scratch

\* One leased scratch directory of one owner (a source workspace or a preview
\* session). A step acquires the directory under the registry lock: the next
\* generation, its lease and its attempt directory in one registry update. A
\* step that ends drops its attempt directory and its lease and leaves its
\* sealed output; a step orphaned by a crash leaves its attempt directory.
\* The runtime sweeps in concurrent passes (Sweepers). A pass is three steps:
\* under the lock it reads whether a lease is recorded and the generation and
\* takes the sweep request; outside the lock it reads the owner's liveness;
\* under the lock it applies the Lean decision to what it read. A crash ends
\* every pass in flight and the boot requests the sweep.
\*
\* `harm` is a ghost of what a pass destroyed that it owed: "live" is the
\* directory or sealed output of an owner alive when the pass acted, "held"
\* is anything while a lease was recorded, "unknown" is anything on a liveness
\* read that could not decide.
\*
\* DeadOwnerIsEventuallyRemoved is promised once acquires, revivals and
\* crashes stop (the bounds). A pass that could not decide raises the request
\* itself, so the next pass needs no later release, deletion or boot. The
\* fairness assumed: a step ends, an orphan exits, a pass in flight takes its
\* next step, and a conclusive liveness read eventually arrives.
\*
\* Each constant is one safeguard:
\*   SweepHonoursHold           the pass reads the lease records.
\*   UnknownIsNotDead           a liveness read that could not decide is not
\*                              taken for a dead owner.
\*   RemoveChecksGeneration     the last step compares the generation the
\*                              pass read with the registry's under the lock.
\*   SweepAfterRelease          a release requests the sweep.
\*   LeasesSurviveCrash         a lease record outlives the runtime that wrote
\*                              it, and is released once its holder has exited.
\*   AtomicRegistrySnapshot     the pass reads the lease records and the
\*                              generation in one step under the lock; FALSE
\*                              reads the leases, then the generation.
\*   GenerationSurvivesRemoval  removing the directory keeps the registry's
\*                              generation, so no generation is issued twice;
\*                              FALSE removes the record and restarts it.
\*   RequestTakenAtSnapshot     the pass takes the sweep request at its locked
\*                              read, so a request raised later survives it;
\*                              FALSE takes it when it acts.
\*   ReviveThroughRegistry      a dead owner is live again only by an acquire;
\*                              FALSE revives it without one.

CONSTANTS Sweepers, MaxGen, MaxCrashes, MaxRevivals, SweepHonoursHold, UnknownIsNotDead,
          RemoveChecksGeneration, SweepAfterRelease, LeasesSurviveCrash, AtomicRegistrySnapshot,
          GenerationSurvivesRemoval, RequestTakenAtSnapshot, ReviveThroughRegistry

VARIABLES alive, gen, leases, working, orphans, dir, tmp, sealed, spc, obs, due, crashes,
          revivals, harm
vars == <<alive, gen, leases, working, orphans, dir, tmp, sealed, spc, obs, due, crashes,
          revivals, harm>>

Gens == 1..MaxGen
Liveness == {"live", "dead", "unknown"}
Obs == [liveness : Liveness, held : BOOLEAN, gen : 0..MaxGen]
NoObs == [liveness |-> "unknown", held |-> FALSE, gen |-> 0]

TypeOK ==
  /\ alive \in BOOLEAN /\ gen \in 0..MaxGen
  /\ leases \subseteq Gens /\ working \subseteq Gens /\ orphans \subseteq working
  /\ dir \in BOOLEAN /\ tmp \subseteq Gens /\ sealed \in BOOLEAN
  /\ spc \in [Sweepers -> {"idle", "held_read", "snapped", "probed"}]
  /\ obs \in [Sweepers -> Obs]
  /\ due \in BOOLEAN /\ crashes \in 0..MaxCrashes /\ revivals \in 0..MaxRevivals
  /\ harm \subseteq {"live", "held", "unknown"}

Init ==
  /\ alive = TRUE /\ gen = 0 /\ leases = {} /\ working = {} /\ orphans = {}
  /\ dir = FALSE /\ tmp = {} /\ sealed = FALSE
  /\ spc = [s \in Sweepers |-> "idle"] /\ obs = [s \in Sweepers |-> NoObs]
  /\ due = FALSE /\ crashes = 0 /\ revivals = 0 /\ harm = {}

Registered ==
  /\ gen < MaxGen
  /\ gen' = gen + 1
  /\ leases' = leases \cup {gen + 1}
  /\ working' = working \cup {gen + 1}
  /\ dir' = TRUE
  /\ tmp' = tmp \cup {gen + 1}

Acquire ==
  /\ Registered
  /\ UNCHANGED <<alive, orphans, sealed, spc, obs, due, crashes, revivals, harm>>

Revive ==
  /\ ~alive /\ revivals < MaxRevivals
  /\ alive' = TRUE /\ revivals' = revivals + 1
  /\ IF ReviveThroughRegistry THEN Registered
     ELSE UNCHANGED <<gen, leases, working, dir, tmp>>
  /\ UNCHANGED <<orphans, sealed, spc, obs, due, crashes, harm>>

Release(g) ==
  /\ g \in working \ orphans
  /\ working' = working \ {g}
  /\ leases' = leases \ {g}
  /\ tmp' = tmp \ {g}
  /\ sealed' = TRUE
  /\ due' = (due \/ SweepAfterRelease)
  /\ UNCHANGED <<alive, gen, orphans, dir, spc, obs, crashes, revivals, harm>>

ReleaseAny == \E g \in Gens : Release(g)

Crash ==
  /\ crashes < MaxCrashes
  /\ crashes' = crashes + 1
  /\ orphans' = working
  /\ leases' = IF LeasesSurviveCrash THEN leases ELSE {}
  /\ spc' = [s \in Sweepers |-> "idle"]
  /\ obs' = [s \in Sweepers |-> NoObs]
  /\ due' = TRUE
  /\ UNCHANGED <<alive, gen, working, dir, tmp, sealed, revivals, harm>>

OrphanExit(g) ==
  /\ g \in orphans
  /\ orphans' = orphans \ {g}
  /\ working' = working \ {g}
  /\ UNCHANGED <<alive, gen, leases, dir, tmp, sealed, spc, obs, due, crashes, revivals, harm>>

OrphanExitAny == \E g \in Gens : OrphanExit(g)

ReleaseOrphan(g) ==
  /\ g \in leases \ working
  /\ leases' = leases \ {g}
  /\ due' = (due \/ SweepAfterRelease)
  /\ UNCHANGED <<alive, gen, working, orphans, dir, tmp, sealed, spc, obs, crashes, revivals,
                 harm>>

ReleaseOrphanAny == \E g \in Gens : ReleaseOrphan(g)

Delete ==
  /\ alive
  /\ alive' = FALSE
  /\ due' = TRUE
  /\ UNCHANGED <<gen, leases, working, orphans, dir, tmp, sealed, spc, obs, crashes, revivals,
                 harm>>

Held == SweepHonoursHold /\ leases # {}
Reads == IF alive THEN {"live", "unknown"} ELSE {"dead", "unknown"}

Begin(s, to) ==
  /\ due /\ spc[s] = "idle"
  /\ spc' = [spc EXCEPT ![s] = to]
  /\ due' = (due /\ ~RequestTakenAtSnapshot)

SweepSnapshot(s) ==
  /\ AtomicRegistrySnapshot /\ Begin(s, "snapped")
  /\ obs' = [obs EXCEPT ![s] = [NoObs EXCEPT !.held = Held, !.gen = gen]]
  /\ UNCHANGED <<alive, gen, leases, working, orphans, dir, tmp, sealed, crashes, revivals, harm>>

SweepReadHeld(s) ==
  /\ ~AtomicRegistrySnapshot /\ Begin(s, "held_read")
  /\ obs' = [obs EXCEPT ![s] = [NoObs EXCEPT !.held = Held]]
  /\ UNCHANGED <<alive, gen, leases, working, orphans, dir, tmp, sealed, crashes, revivals, harm>>

SweepReadGeneration(s) ==
  /\ spc[s] = "held_read"
  /\ spc' = [spc EXCEPT ![s] = "snapped"]
  /\ obs' = [obs EXCEPT ![s].gen = gen]
  /\ UNCHANGED <<alive, gen, leases, working, orphans, dir, tmp, sealed, due, crashes, revivals,
                 harm>>

SweepLiveness(s, read) ==
  /\ spc[s] = "snapped" /\ read \in Reads
  /\ spc' = [spc EXCEPT ![s] = "probed"]
  /\ obs' = [obs EXCEPT ![s].liveness = read]
  /\ UNCHANGED <<alive, gen, leases, working, orphans, dir, tmp, sealed, due, crashes, revivals,
                 harm>>

SweepLivenessConclusive(s) == \E read \in {"live", "dead"} : SweepLiveness(s, read)

SweepAct(s) ==
  /\ spc[s] = "probed"
  /\ LET seen == IF obs[s].liveness = "unknown" /\ ~UnknownIsNotDead THEN "dead"
                 ELSE obs[s].liveness
         same == RemoveChecksGeneration => obs[s].gen = gen
         act == disposition(seen, obs[s].held, same)
         stays == staysDue(seen, obs[s].held, same)
         gone == (dir \/ sealed) /\ act = "remove"
         touched == gone \/ (tmp # {} /\ act # "keep")
     IN /\ dir' = (dir /\ act # "remove")
        /\ sealed' = (sealed /\ act # "remove")
        /\ tmp' = IF act = "keep" THEN tmp ELSE {}
        /\ gen' = IF act = "remove" /\ ~GenerationSurvivesRemoval THEN 0 ELSE gen
        /\ due' = IF RequestTakenAtSnapshot THEN due \/ stays ELSE stays
        /\ harm' = harm \cup (IF alive /\ gone THEN {"live"} ELSE {})
                        \cup (IF leases # {} /\ touched THEN {"held"} ELSE {})
                        \cup (IF obs[s].liveness = "unknown" /\ touched THEN {"unknown"} ELSE {})
  /\ spc' = [spc EXCEPT ![s] = "idle"]
  /\ obs' = [obs EXCEPT ![s] = NoObs]
  /\ UNCHANGED <<alive, leases, working, orphans, crashes, revivals>>

SweepSnapshotAny == \E s \in Sweepers : SweepSnapshot(s)
SweepReadHeldAny == \E s \in Sweepers : SweepReadHeld(s)
SweepReadGenerationAny == \E s \in Sweepers : SweepReadGeneration(s)
SweepLivenessConclusiveAny == \E s \in Sweepers : SweepLivenessConclusive(s)
SweepLivenessUnknownAny == \E s \in Sweepers : SweepLiveness(s, "unknown")
SweepActAny == \E s \in Sweepers : SweepAct(s)

Next ==
  \/ Acquire \/ Revive \/ ReleaseAny \/ Crash \/ OrphanExitAny \/ ReleaseOrphanAny \/ Delete
  \/ SweepSnapshotAny \/ SweepReadHeldAny \/ SweepReadGenerationAny
  \/ SweepLivenessConclusiveAny \/ SweepLivenessUnknownAny \/ SweepActAny

Fairness ==
  /\ \A g \in Gens : WF_vars(Release(g)) /\ WF_vars(OrphanExit(g)) /\ WF_vars(ReleaseOrphan(g))
  /\ WF_vars(SweepSnapshotAny) /\ WF_vars(SweepReadHeldAny)
  /\ \A s \in Sweepers :
       WF_vars(SweepReadGeneration(s)) /\ SF_vars(SweepLivenessConclusive(s)) /\ WF_vars(SweepAct(s))

Spec == Init /\ [][Next]_vars /\ Fairness

HeldIsNeverRemoved == \A g \in leases : dir /\ g \in tmp
WorkingIsNeverRemoved == \A g \in working : dir /\ g \in tmp
LiveOwnerIsNeverRemoved == "live" \notin harm
HeldIsNeverTouched == "held" \notin harm
UnknownPassTouchesNothing == "unknown" \notin harm
DeadOwnerIsEventuallyRemoved == <>[](alive \/ ~dir)
====

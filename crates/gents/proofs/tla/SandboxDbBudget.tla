---- MODULE SandboxDbBudget ----
\* lean: Pack.SandboxDbBudget.admitOperationGate
\* crates: gents-pack
\* models: Pack.SandboxDbBudget.stepTracker, Pack.SandboxDbBudget.admitOperation
(***************************************************************************)
(* Concurrent interleaving of `PageDbBudgetTracker` and `SubscriptionPermit` *)
(* across multiple worker threads sharing one page entry under a single    *)
(* mutex (`crates/gents-pack/src/plugin/db_budget.rs`).                    *)
(*                                                                         *)
(* Every admission decision calls the Lean owner                           *)
(* `Pack.SandboxDbBudget.admitOperationGate`. Five load-bearing safeguards *)
(* are each toggled by one constant:                                       *)
(*   AtomicSubAdmit    subscription check-and-increment runs under the     *)
(*                     tracker mutex; FALSE exposes a TOCTOU cap overrun.  *)
(*   DropReleasesSlot  `SubscriptionPermit::drop` decrements `active`      *)
(*                     under the mutex; FALSE leaks the held slot.         *)
(*   AtomicMutAdmit    mutation window prune, check, and append run under  *)
(*                     the mutex; FALSE exposes a TOCTOU rate overrun.     *)
(*   SweepReclaimsIdle dropping the last permit or sweeping expired        *)
(*                     mutations removes an idle page entry (`tracked`).   *)
(*   ClockUnderLock    the host monotonic clock is sampled inside the      *)
(*                     mutex critical section; FALSE samples `clock`       *)
(*                     before lock acquisition, allowing a delayed commit  *)
(*                     to record an already-expired timestamp.             *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets, LeanDecision_Pack_SandboxDbBudget

CONSTANTS
  Workers,
  SubCap,
  MutCap,
  MutWindow,
  MaxTime,
  AtomicSubAdmit,
  DropReleasesSlot,
  AtomicMutAdmit,
  SweepReclaimsIdle,
  ClockUnderLock

ASSUME /\ SubCap \in Nat \ {0}
       /\ MutCap \in Nat \ {0}
       /\ MutWindow \in Nat \ {0}
       /\ MaxTime \in Nat

VARIABLES
  active,        \* PageBudgetState.active_subscriptions
  recent,        \* PageBudgetState.recent_mutations_ms
  actualExecs,   \* real clock timestamps when each admitted mutation executed
  tracked,       \* whether the page entry is present in tracker.pages
  clock,         \* monotonic host clock (0..MaxTime)
  phase,         \* per worker: idle | sub_read | holding | mut_read | mut_clock | done
  seenActive,    \* subscription count read outside lock when ~AtomicSubAdmit
  seenMutCount,  \* in-window mutation count read outside lock when ~AtomicMutAdmit
  sampledClock   \* clock sampled outside lock when ~ClockUnderLock

vars == <<active, recent, actualExecs, tracked, clock, phase,
          seenActive, seenMutCount, sampledClock>>

InWindow(ts, now) ==
  MutWindow > 0 /\ (IF now >= ts THEN now - ts ELSE 0) < MutWindow

Prune(seq, now) ==
  SelectSeq(seq, LAMBDA ts : InWindow(ts, now))

InWindowCount(seq, now) ==
  Len(Prune(seq, now))

MaxWorkers == Cardinality(Workers)

TypeOK ==
  /\ active \in 0..MaxWorkers
  /\ recent \in Seq(0..MaxTime)
  /\ Len(recent) <= MaxWorkers
  /\ actualExecs \in Seq(0..MaxTime)
  /\ Len(actualExecs) <= MaxWorkers
  /\ tracked \in BOOLEAN
  /\ clock \in 0..MaxTime
  /\ phase \in [Workers -> {"idle", "sub_read", "holding", "mut_read", "mut_clock", "done"}]
  /\ seenActive \in [Workers -> 0..MaxWorkers]
  /\ seenMutCount \in [Workers -> 0..MaxWorkers]
  /\ sampledClock \in [Workers -> 0..MaxTime]

Init ==
  /\ active = 0
  /\ recent = <<>>
  /\ actualExecs = <<>>
  /\ tracked = FALSE
  /\ clock = 0
  /\ phase = [w \in Workers |-> "idle"]
  /\ seenActive = [w \in Workers |-> 0]
  /\ seenMutCount = [w \in Workers |-> 0]
  /\ sampledClock = [w \in Workers |-> 0]

\* Sweep expired mutation timestamps and reclaim the page entry when idle.
TrackedAfter(nextActive, nextRecent) ==
  IF nextActive > 0 \/ Len(nextRecent) > 0
    THEN TRUE
    ELSE IF SweepReclaimsIdle THEN FALSE ELSE tracked

\* Atomic subscription admission under the tracker mutex.
AdmitSub(w) ==
  /\ AtomicSubAdmit
  /\ phase[w] = "idle"
  /\ LET swept == Prune(recent, clock)
         decision == admitOperationGate("subscription", TRUE, active < SubCap, TRUE)
     IN IF decision = "admit"
          THEN /\ active' = active + 1
               /\ recent' = swept
               /\ tracked' = TRUE
               /\ phase' = [phase EXCEPT ![w] = "holding"]
          ELSE /\ active' = active
               /\ recent' = swept
               /\ tracked' = TrackedAfter(active, swept)
               /\ phase' = [phase EXCEPT ![w] = "done"]
  /\ UNCHANGED <<actualExecs, clock, seenActive, seenMutCount, sampledClock>>

\* Unlocked subscription read-then-increment (only enabled when ~AtomicSubAdmit).
ReadSub(w) ==
  /\ ~AtomicSubAdmit
  /\ phase[w] = "idle"
  /\ seenActive' = [seenActive EXCEPT ![w] = active]
  /\ phase' = [phase EXCEPT ![w] = "sub_read"]
  /\ UNCHANGED <<active, recent, actualExecs, tracked, clock, seenMutCount, sampledClock>>

CommitSub(w) ==
  /\ ~AtomicSubAdmit
  /\ phase[w] = "sub_read"
  /\ LET swept == Prune(recent, clock)
         decision == admitOperationGate("subscription", TRUE, seenActive[w] < SubCap, TRUE)
     IN IF decision = "admit"
          THEN /\ active' = active + 1
               /\ recent' = swept
               /\ tracked' = TRUE
               /\ phase' = [phase EXCEPT ![w] = "holding"]
          ELSE /\ active' = active
               /\ recent' = swept
               /\ tracked' = TrackedAfter(active, swept)
               /\ phase' = [phase EXCEPT ![w] = "done"]
  /\ UNCHANGED <<actualExecs, clock, seenActive, seenMutCount, sampledClock>>

\* `SubscriptionPermit::drop` running from whichever thread drops the permit.
DropPermit(w) ==
  /\ phase[w] = "holding"
  /\ LET nextActive == IF DropReleasesSlot THEN active - 1 ELSE active
     IN /\ active' = nextActive
        /\ tracked' = TrackedAfter(nextActive, recent)
        /\ phase' = [phase EXCEPT ![w] = "done"]
  /\ UNCHANGED <<recent, actualExecs, clock, seenActive, seenMutCount, sampledClock>>

\* Atomic mutation admission under the mutex sampling `clock` inside the lock.
AdmitMut(w) ==
  /\ AtomicMutAdmit /\ ClockUnderLock
  /\ phase[w] = "idle"
  /\ LET swept == Prune(recent, clock)
         decision == admitOperationGate("mutation", TRUE, TRUE,
                       MutWindow > 0 /\ Len(swept) < MutCap)
     IN IF decision = "admit"
          THEN /\ recent' = Append(swept, clock)
               /\ actualExecs' = Append(actualExecs, clock)
               /\ tracked' = TRUE
          ELSE /\ recent' = swept
               /\ actualExecs' = actualExecs
               /\ tracked' = TrackedAfter(active, swept)
  /\ phase' = [phase EXCEPT ![w] = "done"]
  /\ UNCHANGED <<active, clock, seenActive, seenMutCount, sampledClock>>

\* Unlocked mutation read-then-append (only enabled when ~AtomicMutAdmit).
ReadMut(w) ==
  /\ ~AtomicMutAdmit
  /\ phase[w] = "idle"
  /\ seenMutCount' = [seenMutCount EXCEPT ![w] = InWindowCount(recent, clock)]
  /\ phase' = [phase EXCEPT ![w] = "mut_read"]
  /\ UNCHANGED <<active, recent, actualExecs, tracked, clock, seenActive, sampledClock>>

CommitMut(w) ==
  /\ ~AtomicMutAdmit
  /\ phase[w] = "mut_read"
  /\ LET swept == Prune(recent, clock)
         decision == admitOperationGate("mutation", TRUE, TRUE,
                       MutWindow > 0 /\ seenMutCount[w] < MutCap)
     IN IF decision = "admit"
          THEN /\ recent' = Append(swept, clock)
               /\ actualExecs' = Append(actualExecs, clock)
               /\ tracked' = TRUE
          ELSE /\ recent' = swept
               /\ actualExecs' = actualExecs
               /\ tracked' = TrackedAfter(active, swept)
  /\ phase' = [phase EXCEPT ![w] = "done"]
  /\ UNCHANGED <<active, clock, seenActive, seenMutCount, sampledClock>>

\* Sampling `clock` before acquiring the mutex (only enabled when ~ClockUnderLock).
SampleMutClock(w) ==
  /\ AtomicMutAdmit /\ ~ClockUnderLock
  /\ phase[w] = "idle"
  /\ sampledClock' = [sampledClock EXCEPT ![w] = clock]
  /\ phase' = [phase EXCEPT ![w] = "mut_clock"]
  /\ UNCHANGED <<active, recent, actualExecs, tracked, clock, seenActive, seenMutCount>>

CommitStaleClockMut(w) ==
  /\ AtomicMutAdmit /\ ~ClockUnderLock
  /\ phase[w] = "mut_clock"
  /\ LET swept == Prune(recent, clock)
         decision == admitOperationGate("mutation", TRUE, TRUE,
                       MutWindow > 0 /\ Len(swept) < MutCap)
     IN IF decision = "admit"
          THEN /\ recent' = Append(swept, sampledClock[w])
               /\ actualExecs' = Append(actualExecs, clock)
               /\ tracked' = TRUE
          ELSE /\ recent' = swept
               /\ actualExecs' = actualExecs
               /\ tracked' = TrackedAfter(active, swept)
  /\ phase' = [phase EXCEPT ![w] = "done"]
  /\ UNCHANGED <<active, clock, seenActive, seenMutCount, sampledClock>>

\* Queries sweep expired entries and never consume subscription or mutation slots.
AdmitQuery(w) ==
  /\ phase[w] = "idle"
  /\ LET swept == Prune(recent, clock)
         decision == admitOperationGate("query", TRUE, active < SubCap,
                       MutWindow > 0 /\ Len(swept) < MutCap)
     IN /\ decision = "admit"
        /\ recent' = swept
        /\ tracked' = TrackedAfter(active, swept)
        /\ phase' = [phase EXCEPT ![w] = "done"]
  /\ UNCHANGED <<active, actualExecs, clock, seenActive, seenMutCount, sampledClock>>

\* Monotonic host clock advances.
Tick ==
  /\ clock < MaxTime
  /\ clock' = clock + 1
  /\ UNCHANGED <<active, recent, actualExecs, tracked, phase,
                 seenActive, seenMutCount, sampledClock>>

\* Explicit or admission-triggered sweep at current `clock`.
Sweep ==
  /\ LET swept == Prune(recent, clock)
     IN /\ recent' = swept
        /\ tracked' = TrackedAfter(active, swept)
  /\ UNCHANGED <<active, actualExecs, clock, phase, seenActive, seenMutCount, sampledClock>>

Next ==
  \/ Tick
  \/ Sweep
  \/ \E w \in Workers :
       \/ AdmitSub(w) \/ ReadSub(w) \/ CommitSub(w) \/ DropPermit(w)
       \/ AdmitMut(w) \/ ReadMut(w) \/ CommitMut(w)
       \/ SampleMutClock(w) \/ CommitStaleClockMut(w)
       \/ AdmitQuery(w)

Fairness ==
  \A w \in Workers :
    /\ WF_vars(DropPermit(w))
    /\ WF_vars(CommitSub(w))
    /\ WF_vars(CommitMut(w))
    /\ WF_vars(CommitStaleClockMut(w))

Spec == Init /\ [][Next]_vars /\ Fairness

(* Properties. *)

SubscriptionCapBound == active <= SubCap

PermitCountMatchesHolders ==
  active = Cardinality({w \in Workers : phase[w] = "holding"})

MutationWindowBound == InWindowCount(recent, clock) <= MutCap

ActualMutationRateBound == InWindowCount(actualExecs, clock) <= MutCap

NoIdleTrackedPage == tracked => (active > 0 \/ Len(recent) > 0)

AllPermitsReleased == \A w \in Workers : (phase[w] = "holding") ~> (phase[w] = "done")
====

---- MODULE FireBudgetAdmission ----
\* lean: TransactionReplay.disposition
\* crates: gents-store, gents-documents, gents-observe, gents-automation, gents-schemas
\* models: Triggers.FireBudget.commitConcurrent, Triggers.FireBudget.commitActorBudgeted, Triggers.FireBudget.commitGlobalSequence, Triggers.FireBudget.admitOn, TransactionFence.conflicts
\* Concurrent admissions of fires of one Trigger against its rolling budget,
\* including re-targeting across admitting Agents under `children` ACP,
\* bounded `TransactionMode::ConflictRetry` attempts (`Attempts` = 4), and
\* concurrent `Trigger` document runtime-field updates (`update_trigger_runtime_fields`,
\* `stop_trigger_for_budget`).
\*
\* Real atomic steps from the code:
\* - Admission (`lifecycle.admit_trigger_delivery` in `gents-observe`):
\*     Runs as the Trigger's current admitting actor `Target(a)`: under
\*     `children` ACP it reads only its own receipts (`receipts[Target(a)]`),
\*     counts them in `stage_budget`, point-reads the `Trigger` document by
\*     unique key (`validate_event_admission`,
\*     `TransactionFence.a_unique_key_read_is_a_point_read`), and inserts its
\*     receipt at `fire_sequence = seen[a]`.
\*     - With `UniqueSequence` and `ActorScoped` TRUE, the unique index
\*       `(owner_did, trigger_id, actor_did, fire_sequence)` aborts stale
\*       concurrent commits by the SAME actor while letting a re-targeted actor
\*       start cleanly at sequence `0`.
\*     - With `UniqueSequence = FALSE`, count-by-scan alone violates
\*       `BudgetBound`.
\*     - With `ActorScoped = FALSE`, a global `(owner_did, trigger_id,
\*       fire_sequence)` unique index collides permanently with the prior
\*       actor's sequence `0` after re-targeting, violating `AllSettle` (or
\*       `NoAdmitConflictLoss` under bounded retries).
\*     - With `RuntimeWrites = TRUE`, `validate_event_admission` point-reads
\*       `Trigger` (`triggerVer`), so any concurrent `update_trigger_runtime_fields`
\*       or `stop_trigger_for_budget` commit aborts the open admission with
\*       `TransactionConflict`. Retries are decided by Lean
\*       `TransactionReplay.disposition`; exhausting `Attempts` fails with
\*       `materialize: DefraDB transaction conflict` (`conflict_lost`).
\* - Runtime-field write (`EventSource::spawn_runtime_field_write` ->
\*     `update_trigger_runtime_fields` in `gents-documents`):
\*     Read-modify-writes `Trigger` (`fire_count += 1` on `"fired"`, plus
\*     `last_status`), bumping `triggerVer`.
\*
\* Safeguards judged for concurrent bursts:
\* - `TriggerLock`: node-scoped per-Trigger lock
\*     (`gents_documents::lock_trigger_delivery` via
\*     `gents_store::node_extension::keyed_gate`) held around each
\*     Trigger-contended transaction (`admit_trigger_delivery`,
\*     `update_trigger_runtime_fields`, `stop_trigger_for_budget`). Without it,
\*     detached runtime-field writes abort admissions (RED `NoLockBurst`) and
\*     >`Attempts` simultaneous admissions exhaust retries on the unique
\*     `fire_sequence` index (RED `NoLockConcurrent`).
\* - `AwaitRuntimeWrite`: `EventSource` awaits fire `a`'s runtime-field write
\*     before emitting fire `a + 1`. Without it, even with `TriggerLock`, a
\*     lagging detached writer from an earlier `"fired"` fire can commit after
\*     a later fire's `stop_trigger_for_budget` and overwrite
\*     `Trigger.last_status` from `"budget_exhausted"` back to `"fired"`
\*     (RED `DetachedStatusClobber`).
EXTENDS Naturals, LeanDecision_TransactionReplay

CONSTANTS
  Admissions,        \* fires of the Trigger admitted
  Actors,            \* distinct admitting actors (1 for single-agent, 2 for retarget)
  Budget,            \* max_fires_per_hour per admitting actor
  Seeded,            \* receipts already in actor 1's window
  UniqueSequence,    \* whether fire_sequence has a unique index
  ActorScoped,       \* whether the unique index includes actor_did
  BoundedRetry,      \* TRUE: Lean TransactionReplay.disposition bounded by Attempts
  Attempts,          \* TRANSACT_CONFLICT_MAX_RETRIES + 1 (4)
  SequentialEngine,  \* TRUE: EventSource dispatches 1..Admissions in order
  RuntimeWrites,     \* TRUE: settled fires run update_trigger_runtime_fields
  TriggerLock,       \* Safeguard 1: gents_documents::lock_trigger_delivery
  AwaitRuntimeWrite  \* Safeguard 2: EventSource awaits runtime write before next fire

ASSUME /\ Admissions \in Nat \ {0}
       /\ Actors \in Nat \ {0}
       /\ Budget \in Nat \ {0}
       /\ Seeded \in Nat
       /\ UniqueSequence \in BOOLEAN
       /\ ActorScoped \in BOOLEAN
       /\ BoundedRetry \in BOOLEAN
       /\ Attempts \in Nat \ {0}
       /\ SequentialEngine \in BOOLEAN
       /\ RuntimeWrites \in BOOLEAN
       /\ TriggerLock \in BOOLEAN
       /\ AwaitRuntimeWrite \in BOOLEAN

A == 1..Admissions
AC == 1..Actors

FreeLock == <<"free", 0>>

\* When Actors = 1, every admission runs as actor 1. When Actors > 1, admission 1
\* runs as actor 1 and remaining admissions run as actor 2 (re-targeted Trigger).
Target(a) == IF Actors = 1 THEN 1 ELSE IF a = 1 THEN 1 ELSE 2

VARIABLES
  receipts,        \* per actor: committed receipts in the window (sequences 0..receipts[ac]-1)
  triggerVer,      \* committed MVCC version of the Trigger document
  fireCount,       \* committed Trigger.fire_count
  triggerEnabled,  \* committed Trigger.enabled
  lastStatus,      \* committed Trigger.last_status
  lock,            \* FreeLock or <<kind, a>> holding the per-Trigger lock
  phase,           \* per admission: "idle"|"read"|"retry"|"stopping"|"stop_open"|"stop_retry"|"done"|"conflict_lost"
  seen,            \* per admission: the admitting actor's receipt count read
  snapTrig,        \* per admission: triggerVer read by the open attempt
  tries,           \* per admission: attempts spent on the current transaction
  rwPhase,         \* per admission: "none"|"pending"|"open"|"retry"|"done"|"lost"
  rwKind,          \* per admission: "none"|"fired"|"budget_exhausted"|"error"
  rwTries,         \* per admission: attempts spent on update_trigger_runtime_fields
  rwSnap,          \* per admission: triggerVer snapshot for runtime write
  rwReadCount      \* per admission: fire_count read by runtime write

vars == <<receipts, triggerVer, fireCount, triggerEnabled, lastStatus, lock,
          phase, seen, snapTrig, tries,
          rwPhase, rwKind, rwTries, rwSnap, rwReadCount>>

Replays(spent) ==
  IF BoundedRetry
    THEN disposition("conflict_retry", "commit", "conflict", FALSE, TRUE, spent < Attempts) = "retry"
    ELSE TRUE

AdmitSettled(a) == phase[a] \in {"done", "conflict_lost"}

RwSettled(a) == IF RuntimeWrites THEN rwPhase[a] \in {"done", "lost"} ELSE TRUE

FireDone(a) == AdmitSettled(a) /\ RwSettled(a)

AllDone == \A a \in A : FireDone(a)

MayStartFire(a) ==
  IF ~SequentialEngine \/ a = 1
    THEN TRUE
    ELSE /\ AdmitSettled(a - 1)
         /\ AwaitRuntimeWrite => RwSettled(a - 1)

LockFreeFor(holder) ==
  ~TriggerLock \/ lock = FreeLock \/ lock = holder

TypeOK ==
  /\ receipts \in [AC -> Nat]
  /\ triggerVer \in Nat
  /\ fireCount \in Nat
  /\ triggerEnabled \in BOOLEAN
  /\ lastStatus \in {"none", "fired", "budget_exhausted", "error"}
  /\ lock \in {FreeLock} \cup ({"admit", "stop", "rt"} \X A)
  /\ phase \in [A -> {"idle", "read", "retry", "stopping", "stop_open",
                      "stop_retry", "done", "conflict_lost"}]
  /\ seen \in [A -> Nat]
  /\ snapTrig \in [A -> Nat]
  /\ tries \in [A -> 0..Attempts]
  /\ rwPhase \in [A -> {"none", "pending", "open", "retry", "done", "lost"}]
  /\ rwKind \in [A -> {"none", "fired", "budget_exhausted", "error"}]
  /\ rwTries \in [A -> 0..Attempts]
  /\ rwSnap \in [A -> Nat]
  /\ rwReadCount \in [A -> Nat]

Init ==
  /\ receipts = [ac \in AC |-> IF ac = 1 THEN Seeded ELSE 0]
  /\ triggerVer = 0
  /\ fireCount = 0
  /\ triggerEnabled = TRUE
  /\ lastStatus = "none"
  /\ lock = FreeLock
  /\ phase = [a \in A |-> "idle"]
  /\ seen = [a \in A |-> 0]
  /\ snapTrig = [a \in A |-> 0]
  /\ tries = [a \in A |-> 0]
  /\ rwPhase = [a \in A |-> "none"]
  /\ rwKind = [a \in A |-> "none"]
  /\ rwTries = [a \in A |-> 0]
  /\ rwSnap = [a \in A |-> 0]
  /\ rwReadCount = [a \in A |-> 0]

\* Under `children` ACP, actor `Target(a)` reads only its own receipts and
\* point-reads the Trigger document (`validate_event_admission`).
Read(a) ==
  /\ phase[a] \in {"idle", "retry"}
  /\ phase[a] = "idle" => MayStartFire(a)
  /\ LockFreeFor(<<"admit", a>>)
  /\ lock' = IF TriggerLock THEN <<"admit", a>> ELSE lock
  /\ phase' = [phase EXCEPT ![a] = "read"]
  /\ seen' = [seen EXCEPT ![a] = receipts[Target(a)]]
  /\ snapTrig' = [snapTrig EXCEPT ![a] = triggerVer]
  /\ tries' = [tries EXCEPT ![a] = IF BoundedRetry THEN @ + 1 ELSE 1]
  /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled, lastStatus,
                 rwPhase, rwKind, rwTries, rwSnap, rwReadCount>>

\* Below the budget the admission inserts its receipt at sequence seen[a].
\* Under ActorScoped = TRUE, sequence conflicts check only Target(a)'s partition.
\* Under ActorScoped = FALSE, sequence conflicts check EVERY actor's receipts.
SeqConflict(a) ==
  IF ActorScoped
    THEN seen[a] # receipts[Target(a)]
    ELSE \E ac \in AC : seen[a] < receipts[ac]

TrigConflict(a) == RuntimeWrites /\ snapTrig[a] # triggerVer

Commit(a) ==
  /\ phase[a] = "read"
  /\ IF seen[a] >= Budget
       THEN IF RuntimeWrites
              THEN /\ phase' = [phase EXCEPT ![a] = "stopping"]
                   /\ tries' = [tries EXCEPT ![a] = 0]
                   /\ lock' = IF lock = <<"admit", a>> THEN FreeLock ELSE lock
                   /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                                  lastStatus, seen, snapTrig,
                                  rwPhase, rwKind, rwTries, rwSnap, rwReadCount>>
              ELSE /\ phase' = [phase EXCEPT ![a] = "done"]
                   /\ lock' = IF lock = <<"admit", a>> THEN FreeLock ELSE lock
                   /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                                  lastStatus, seen, snapTrig, tries,
                                  rwPhase, rwKind, rwTries, rwSnap, rwReadCount>>
       ELSE IF (UniqueSequence /\ SeqConflict(a)) \/ TrigConflict(a)
         THEN IF Replays(tries[a])
                THEN /\ phase' = [phase EXCEPT ![a] = "retry"]
                     /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                                    lastStatus, lock, seen, snapTrig, tries,
                                    rwPhase, rwKind, rwTries, rwSnap, rwReadCount>>
                ELSE /\ phase' = [phase EXCEPT ![a] = "conflict_lost"]
                     /\ lock' = IF lock = <<"admit", a>> THEN FreeLock ELSE lock
                     /\ rwPhase' = IF RuntimeWrites
                                     THEN [rwPhase EXCEPT ![a] = "pending"]
                                     ELSE rwPhase
                     /\ rwKind' = IF RuntimeWrites
                                    THEN [rwKind EXCEPT ![a] = "error"]
                                    ELSE rwKind
                     /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                                    lastStatus, seen, snapTrig, tries,
                                    rwTries, rwSnap, rwReadCount>>
         ELSE /\ receipts' = [receipts EXCEPT ![Target(a)] = @ + 1]
              /\ phase' = [phase EXCEPT ![a] = "done"]
              /\ lock' = IF lock = <<"admit", a>> THEN FreeLock ELSE lock
              /\ rwPhase' = IF RuntimeWrites
                              THEN [rwPhase EXCEPT ![a] = "pending"]
                              ELSE rwPhase
              /\ rwKind' = IF RuntimeWrites
                             THEN [rwKind EXCEPT ![a] = "fired"]
                             ELSE rwKind
              /\ UNCHANGED <<triggerVer, fireCount, triggerEnabled, lastStatus,
                             seen, snapTrig, tries, rwTries, rwSnap, rwReadCount>>

\* Begin or retry `stop_trigger_for_budget` after budget exhaustion.
BeginStop(a) ==
  /\ phase[a] \in {"stopping", "stop_retry"}
  /\ LockFreeFor(<<"stop", a>>)
  /\ lock' = IF TriggerLock THEN <<"stop", a>> ELSE lock
  /\ phase' = [phase EXCEPT ![a] = "stop_open"]
  /\ tries' = [tries EXCEPT ![a] = IF BoundedRetry THEN @ + 1 ELSE 1]
  /\ snapTrig' = [snapTrig EXCEPT ![a] = triggerVer]
  /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled, lastStatus,
                 seen, rwPhase, rwKind, rwTries, rwSnap, rwReadCount>>

\* Commit `stop_trigger_for_budget`: disables Trigger and sets last_status.
CommitStop(a) ==
  /\ phase[a] = "stop_open"
  /\ IF snapTrig[a] = triggerVer
       THEN /\ triggerVer' = triggerVer + 1
            /\ triggerEnabled' = FALSE
            /\ lastStatus' = "budget_exhausted"
            /\ phase' = [phase EXCEPT ![a] = "done"]
            /\ lock' = IF lock = <<"stop", a>> THEN FreeLock ELSE lock
            /\ rwPhase' = [rwPhase EXCEPT ![a] = "pending"]
            /\ rwKind' = [rwKind EXCEPT ![a] = "budget_exhausted"]
            /\ UNCHANGED <<receipts, fireCount, seen, snapTrig, tries,
                           rwTries, rwSnap, rwReadCount>>
       ELSE IF Replays(tries[a])
       THEN /\ phase' = [phase EXCEPT ![a] = "stop_retry"]
            /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                           lastStatus, lock, seen, snapTrig, tries,
                           rwPhase, rwKind, rwTries, rwSnap, rwReadCount>>
       ELSE /\ phase' = [phase EXCEPT ![a] = "conflict_lost"]
            /\ lock' = IF lock = <<"stop", a>> THEN FreeLock ELSE lock
            /\ rwPhase' = [rwPhase EXCEPT ![a] = "pending"]
            /\ rwKind' = [rwKind EXCEPT ![a] = "error"]
            /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                           lastStatus, seen, snapTrig, tries,
                           rwTries, rwSnap, rwReadCount>>

\* Begin or retry `update_trigger_runtime_fields` spawned from `on_result`.
BeginRuntimeWrite(a) ==
  /\ rwPhase[a] \in {"pending", "retry"}
  /\ LockFreeFor(<<"rt", a>>)
  /\ lock' = IF TriggerLock THEN <<"rt", a>> ELSE lock
  /\ rwPhase' = [rwPhase EXCEPT ![a] = "open"]
  /\ rwTries' = [rwTries EXCEPT ![a] = IF BoundedRetry THEN @ + 1 ELSE 1]
  /\ rwSnap' = [rwSnap EXCEPT ![a] = triggerVer]
  /\ rwReadCount' = [rwReadCount EXCEPT ![a] = fireCount]
  /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled, lastStatus,
                 phase, seen, snapTrig, tries, rwKind>>

\* Commit `update_trigger_runtime_fields`: bumps triggerVer, updates
\* last_status, and increments fire_count by 1 when rwKind = "fired".
CommitRuntimeWrite(a) ==
  /\ rwPhase[a] = "open"
  /\ IF rwSnap[a] = triggerVer
       THEN /\ triggerVer' = triggerVer + 1
            /\ fireCount' = IF rwKind[a] = "fired"
                              THEN rwReadCount[a] + 1
                              ELSE fireCount
            /\ lastStatus' = rwKind[a]
            /\ rwPhase' = [rwPhase EXCEPT ![a] = "done"]
            /\ lock' = IF lock = <<"rt", a>> THEN FreeLock ELSE lock
            /\ UNCHANGED <<receipts, triggerEnabled, phase, seen, snapTrig, tries,
                           rwKind, rwTries, rwSnap, rwReadCount>>
       ELSE IF Replays(rwTries[a])
       THEN /\ rwPhase' = [rwPhase EXCEPT ![a] = "retry"]
            /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                           lastStatus, lock, phase, seen, snapTrig, tries,
                           rwKind, rwTries, rwSnap, rwReadCount>>
       ELSE /\ rwPhase' = [rwPhase EXCEPT ![a] = "lost"]
            /\ lock' = IF lock = <<"rt", a>> THEN FreeLock ELSE lock
            /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                           lastStatus, phase, seen, snapTrig, tries,
                           rwKind, rwTries, rwSnap, rwReadCount>>

Next ==
  \E a \in A :
    \/ Read(a)
    \/ Commit(a)
    \/ BeginStop(a)
    \/ CommitStop(a)
    \/ BeginRuntimeWrite(a)
    \/ CommitRuntimeWrite(a)

Fairness ==
  \A a \in A :
    /\ WF_vars(Read(a))
    /\ WF_vars(Commit(a))
    /\ WF_vars(BeginStop(a))
    /\ WF_vars(CommitStop(a))
    /\ WF_vars(BeginRuntimeWrite(a))
    /\ WF_vars(CommitRuntimeWrite(a))

Spec == Init /\ [][Next]_vars /\ Fairness

BudgetBound ==
  \A ac \in AC :
    receipts[ac] <= (IF ac = 1 /\ Seeded > Budget THEN Seeded ELSE Budget)

NoAdmitConflictLoss == \A a \in A : phase[a] # "conflict_lost"

NoRuntimeWriteLoss == \A a \in A : rwPhase[a] # "lost"

StatusPreservedAfterBudgetStop ==
  (~triggerEnabled /\ AllDone) => lastStatus = "budget_exhausted"

FireCountAccurate ==
  (AllDone /\ RuntimeWrites) => fireCount = receipts[1] - Seeded

AllSettle == <>AllDone
====

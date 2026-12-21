---- MODULE FireBudgetAdmission ----
\* lean: TransactionReplay.disposition, Triggers.FireBudget.runtimeStatusAction
\* crates: gents-store, gents-documents, gents-observe, gents-automation, gents-schemas
\* models: Triggers.FireBudget.commitConcurrent, Triggers.FireBudget.commitActorBudgeted, Triggers.FireBudget.commitGlobalSequence, Triggers.FireBudget.admitOn, TransactionFence.conflicts
\* Concurrent fires of one Trigger contending on its rolling budget, `Trigger`
\* runtime fields, and `TriggerFire` sequence index under `children` ACP.
\*
\* Real atomic steps and store premises:
\* - Admission (`lifecycle.admit_trigger_delivery`): reads `Target(a)`'s own
\*   receipts (`stage_budget`), reads `Trigger` via `read_record_scoped`
\*   (`validate_event_admission`), and inserts a `TriggerFire` at
\*   `fire_sequence = seen[a]`. DefraDB's MVCC validation aborts commit if
\*   another transaction updated that `Trigger` row (`triggerVer`) or inserted
\*   the same unique `(owner_did, trigger_id, actor_did, fire_sequence)` entry.
\*   Retries follow Lean `TransactionReplay.disposition` (`Attempts` = 4).
\* - Budget stop (`stop_trigger_for_budget`): disables `Trigger` and writes
\*   `last_status = "budget_exhausted"`.
\* - Runtime update (`update_trigger_runtime_fields`): read-modify-writes
\*   `Trigger` (`fire_count`, `last_status`) in one transaction, deciding
\*   whether to preserve a disabled budget stop via Lean
\*   `Triggers.FireBudget.runtimeStatusAction`.
\*
\* Single-process-per-home premise: one runtime holds the home's store lock, so
\* `TriggerLock` (`gents_documents::lock_trigger_delivery` via
\* `gents_store::node_extension::keyed_gate`) serializes all embedded
\* Trigger-contended writes on the node; the unique `fire_sequence` index
\* remains the independent database-level budget fence.
EXTENDS Naturals, LeanDecision_TransactionReplay, LeanDecision_Triggers_FireBudget

CONSTANTS
  Admissions,            \* fires of the Trigger admitted
  Actors,                \* distinct admitting actors (1 single-agent, 2 retarget)
  Budget,                \* max_fires_per_hour per admitting actor
  Seeded,                \* receipts already in actor 1's window
  UniqueSequence,        \* whether fire_sequence has a unique index
  ActorScoped,           \* whether the unique index includes actor_did
  BoundedRetry,          \* TRUE: Lean TransactionReplay.disposition bounded by Attempts
  Attempts,              \* TRANSACT_CONFLICT_MAX_RETRIES + 1 (4)
  SequentialEngine,      \* TRUE: EventSource dispatches 1..Admissions in order
  RuntimeWrites,         \* TRUE: settled fires run update_trigger_runtime_fields
  TriggerLock,           \* Safeguard 1: gents_documents::lock_trigger_delivery
  MonotonicBudgetStatus  \* Safeguard 2: Lean runtimeStatusAction preserves budget_exhausted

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
       /\ MonotonicBudgetStatus \in BOOLEAN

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
  snapEnabled,     \* per admission: triggerEnabled read by the open attempt
  tries,           \* per admission: attempts spent on the current transaction
  rwPhase,         \* per admission: "none"|"pending"|"open"|"retry"|"done"|"lost"
  rwKind,          \* per admission: "none"|"fired"|"skipped"|"budget_exhausted"|"error"
  rwTries,         \* per admission: attempts spent on update_trigger_runtime_fields
  rwSnap,          \* per admission: triggerVer snapshot for runtime write
  rwReadCount,     \* per admission: fire_count read by runtime write
  rwReadEnabled,   \* per admission: triggerEnabled read by runtime write
  rwReadStatus     \* per admission: lastStatus read by runtime write

vars == <<receipts, triggerVer, fireCount, triggerEnabled, lastStatus, lock,
          phase, seen, snapTrig, snapEnabled, tries,
          rwPhase, rwKind, rwTries, rwSnap, rwReadCount, rwReadEnabled, rwReadStatus>>

RECURSIVE SumReceipts(_)
SumReceipts(S) ==
  IF S = {} THEN 0
  ELSE LET ac == CHOOSE x \in S : TRUE
       IN receipts[ac] + SumReceipts(S \ {ac})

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
    ELSE AdmitSettled(a - 1)

LockFreeFor(holder) ==
  ~TriggerLock \/ lock = FreeLock \/ lock = holder

TypeOK ==
  /\ receipts \in [AC -> Nat]
  /\ triggerVer \in Nat
  /\ fireCount \in Nat
  /\ triggerEnabled \in BOOLEAN
  /\ lastStatus \in {"none", "fired", "skipped", "budget_exhausted", "error"}
  /\ lock \in {FreeLock} \cup ({"admit", "stop", "rt"} \X A)
  /\ phase \in [A -> {"idle", "read", "retry", "stopping", "stop_open",
                      "stop_retry", "done", "conflict_lost"}]
  /\ seen \in [A -> Nat]
  /\ snapTrig \in [A -> Nat]
  /\ snapEnabled \in [A -> BOOLEAN]
  /\ tries \in [A -> 0..Attempts]
  /\ rwPhase \in [A -> {"none", "pending", "open", "retry", "done", "lost"}]
  /\ rwKind \in [A -> {"none", "fired", "skipped", "budget_exhausted", "error"}]
  /\ rwTries \in [A -> 0..Attempts]
  /\ rwSnap \in [A -> Nat]
  /\ rwReadCount \in [A -> Nat]
  /\ rwReadEnabled \in [A -> BOOLEAN]
  /\ rwReadStatus \in [A -> {"none", "fired", "skipped", "budget_exhausted", "error"}]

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
  /\ snapEnabled = [a \in A |-> TRUE]
  /\ tries = [a \in A |-> 0]
  /\ rwPhase = [a \in A |-> "none"]
  /\ rwKind = [a \in A |-> "none"]
  /\ rwTries = [a \in A |-> 0]
  /\ rwSnap = [a \in A |-> 0]
  /\ rwReadCount = [a \in A |-> 0]
  /\ rwReadEnabled = [a \in A |-> TRUE]
  /\ rwReadStatus = [a \in A |-> "none"]

Read(a) ==
  /\ phase[a] \in {"idle", "retry"}
  /\ phase[a] = "idle" => MayStartFire(a)
  /\ LockFreeFor(<<"admit", a>>)
  /\ lock' = IF TriggerLock THEN <<"admit", a>> ELSE lock
  /\ phase' = [phase EXCEPT ![a] = "read"]
  /\ seen' = [seen EXCEPT ![a] = receipts[Target(a)]]
  /\ snapTrig' = [snapTrig EXCEPT ![a] = triggerVer]
  /\ snapEnabled' = [snapEnabled EXCEPT ![a] = triggerEnabled]
  /\ tries' = [tries EXCEPT ![a] = IF BoundedRetry THEN @ + 1 ELSE 1]
  /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled, lastStatus,
                 rwPhase, rwKind, rwTries, rwSnap, rwReadCount, rwReadEnabled, rwReadStatus>>

SeqConflict(a) ==
  IF ActorScoped
    THEN seen[a] # receipts[Target(a)]
    ELSE \E ac \in AC : seen[a] < receipts[ac]

TrigConflict(a) == RuntimeWrites /\ snapTrig[a] # triggerVer

Commit(a) ==
  /\ phase[a] = "read"
  /\ IF RuntimeWrites /\ ~snapEnabled[a]
       THEN \* Queued/subsequent dispatch observes Trigger disabled -> skipped.
            /\ phase' = [phase EXCEPT ![a] = "done"]
            /\ lock' = IF lock = <<"admit", a>> THEN FreeLock ELSE lock
            /\ rwPhase' = [rwPhase EXCEPT ![a] = "pending"]
            /\ rwKind' = [rwKind EXCEPT ![a] = "skipped"]
            /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled, lastStatus,
                           seen, snapTrig, snapEnabled, tries,
                           rwTries, rwSnap, rwReadCount, rwReadEnabled, rwReadStatus>>
       ELSE IF seen[a] >= Budget
       THEN IF RuntimeWrites
              THEN /\ phase' = [phase EXCEPT ![a] = "stopping"]
                   /\ tries' = [tries EXCEPT ![a] = 0]
                   /\ lock' = IF lock = <<"admit", a>> THEN FreeLock ELSE lock
                   /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                                  lastStatus, seen, snapTrig, snapEnabled,
                                  rwPhase, rwKind, rwTries, rwSnap, rwReadCount,
                                  rwReadEnabled, rwReadStatus>>
              ELSE /\ phase' = [phase EXCEPT ![a] = "done"]
                   /\ lock' = IF lock = <<"admit", a>> THEN FreeLock ELSE lock
                   /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                                  lastStatus, seen, snapTrig, snapEnabled, tries,
                                  rwPhase, rwKind, rwTries, rwSnap, rwReadCount,
                                  rwReadEnabled, rwReadStatus>>
       ELSE IF (UniqueSequence /\ SeqConflict(a)) \/ TrigConflict(a)
         THEN IF Replays(tries[a])
                THEN /\ phase' = [phase EXCEPT ![a] = "retry"]
                     /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                                    lastStatus, lock, seen, snapTrig, snapEnabled, tries,
                                    rwPhase, rwKind, rwTries, rwSnap, rwReadCount,
                                    rwReadEnabled, rwReadStatus>>
                ELSE /\ phase' = [phase EXCEPT ![a] = "conflict_lost"]
                     /\ lock' = IF lock = <<"admit", a>> THEN FreeLock ELSE lock
                     /\ rwPhase' = IF RuntimeWrites
                                     THEN [rwPhase EXCEPT ![a] = "pending"]
                                     ELSE rwPhase
                     /\ rwKind' = IF RuntimeWrites
                                    THEN [rwKind EXCEPT ![a] = "error"]
                                    ELSE rwKind
                     /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                                    lastStatus, seen, snapTrig, snapEnabled, tries,
                                    rwTries, rwSnap, rwReadCount, rwReadEnabled, rwReadStatus>>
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
                             seen, snapTrig, snapEnabled, tries, rwTries, rwSnap,
                             rwReadCount, rwReadEnabled, rwReadStatus>>

BeginStop(a) ==
  /\ phase[a] \in {"stopping", "stop_retry"}
  /\ LockFreeFor(<<"stop", a>>)
  /\ lock' = IF TriggerLock THEN <<"stop", a>> ELSE lock
  /\ phase' = [phase EXCEPT ![a] = "stop_open"]
  /\ tries' = [tries EXCEPT ![a] = IF BoundedRetry THEN @ + 1 ELSE 1]
  /\ snapTrig' = [snapTrig EXCEPT ![a] = triggerVer]
  /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled, lastStatus,
                 seen, snapEnabled, rwPhase, rwKind, rwTries, rwSnap, rwReadCount,
                 rwReadEnabled, rwReadStatus>>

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
            /\ UNCHANGED <<receipts, fireCount, seen, snapTrig, snapEnabled, tries,
                           rwTries, rwSnap, rwReadCount, rwReadEnabled, rwReadStatus>>
       ELSE IF Replays(tries[a])
       THEN /\ phase' = [phase EXCEPT ![a] = "stop_retry"]
            /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                           lastStatus, lock, seen, snapTrig, snapEnabled, tries,
                           rwPhase, rwKind, rwTries, rwSnap, rwReadCount,
                           rwReadEnabled, rwReadStatus>>
       ELSE /\ phase' = [phase EXCEPT ![a] = "conflict_lost"]
            /\ lock' = IF lock = <<"stop", a>> THEN FreeLock ELSE lock
            /\ rwPhase' = [rwPhase EXCEPT ![a] = "pending"]
            /\ rwKind' = [rwKind EXCEPT ![a] = "error"]
            /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                           lastStatus, seen, snapTrig, snapEnabled, tries,
                           rwTries, rwSnap, rwReadCount, rwReadEnabled, rwReadStatus>>

BeginRuntimeWrite(a) ==
  /\ rwPhase[a] \in {"pending", "retry"}
  /\ LockFreeFor(<<"rt", a>>)
  /\ lock' = IF TriggerLock THEN <<"rt", a>> ELSE lock
  /\ rwPhase' = [rwPhase EXCEPT ![a] = "open"]
  /\ rwTries' = [rwTries EXCEPT ![a] = IF BoundedRetry THEN @ + 1 ELSE 1]
  /\ rwSnap' = [rwSnap EXCEPT ![a] = triggerVer]
  /\ rwReadCount' = [rwReadCount EXCEPT ![a] = fireCount]
  /\ rwReadEnabled' = [rwReadEnabled EXCEPT ![a] = triggerEnabled]
  /\ rwReadStatus' = [rwReadStatus EXCEPT ![a] = lastStatus]
  /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled, lastStatus,
                 phase, seen, snapTrig, snapEnabled, tries, rwKind>>

KeepBudgetStop(a) ==
  MonotonicBudgetStatus
    /\ runtimeStatusAction(rwReadEnabled[a], rwReadStatus[a], rwKind[a]) = "preserve_budget_stop"

CommitRuntimeWrite(a) ==
  /\ rwPhase[a] = "open"
  /\ IF rwSnap[a] = triggerVer
       THEN /\ triggerVer' = triggerVer + 1
            /\ fireCount' = IF rwKind[a] = "fired"
                              THEN rwReadCount[a] + 1
                              ELSE fireCount
            /\ lastStatus' = IF KeepBudgetStop(a) THEN rwReadStatus[a] ELSE rwKind[a]
            /\ rwPhase' = [rwPhase EXCEPT ![a] = "done"]
            /\ lock' = IF lock = <<"rt", a>> THEN FreeLock ELSE lock
            /\ UNCHANGED <<receipts, triggerEnabled, phase, seen, snapTrig, snapEnabled,
                           tries, rwKind, rwTries, rwSnap, rwReadCount, rwReadEnabled,
                           rwReadStatus>>
       ELSE IF Replays(rwTries[a])
       THEN /\ rwPhase' = [rwPhase EXCEPT ![a] = "retry"]
            /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                           lastStatus, lock, phase, seen, snapTrig, snapEnabled, tries,
                           rwKind, rwTries, rwSnap, rwReadCount, rwReadEnabled,
                           rwReadStatus>>
       ELSE /\ rwPhase' = [rwPhase EXCEPT ![a] = "lost"]
            /\ lock' = IF lock = <<"rt", a>> THEN FreeLock ELSE lock
            /\ UNCHANGED <<receipts, triggerVer, fireCount, triggerEnabled,
                           lastStatus, phase, seen, snapTrig, snapEnabled, tries,
                           rwKind, rwTries, rwSnap, rwReadCount, rwReadEnabled,
                           rwReadStatus>>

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

\* Forbids even transient clobbering of a disabled Trigger's budget stop.
StatusPreservedAfterBudgetStop ==
  ~triggerEnabled => lastStatus = "budget_exhausted"

FireCountAccurate ==
  (AllDone /\ RuntimeWrites) => fireCount = SumReceipts(AC) - Seeded

AllSettle == <>AllDone
====

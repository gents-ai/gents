---- MODULE ToolDispatchIdempotentStart ----
\* lean: ToolDispatch.dispatchStartDecision
\* crates: gents-toolcalls, gents-store
\* Interleaving of concurrent dispatchers starting the same physical
\* `AgentToolCall` row under `transact_idempotent(Standard)` when a commit can
\* either abort cleanly on an MVCC conflict (`confirmed_abort = TRUE`) or report
\* an ambiguous outcome after landing durably (`confirmed_abort = FALSE`).
\*
\* Each dispatcher attempts `pending -> running` under `dispatchStartDecision`
\* from `LeanDecision_ToolDispatch`:
\*   - `"start"` reserves one background slot (when `slotsUsed < SlotLimit`),
\*     writes `rowState = "running"` and its attempt marker, and records that
\*     this invocation attempted the pending-to-running write;
\*   - `"reuse"` reuses the durable `running` row without reserving a second
\*     background slot, permitted only after a prior attempt of this invocation
\*     ended in an unconfirmed commit (`priorCommitUnconfirmed`);
\*   - `"reject"` fails the dispatch without modifying the row.
\*
\* Broken configurations disable one safeguard at a time:
\*   - `ReuseAnyRunning = TRUE`: treats any running row as owned by the caller
\*     (violates `ExclusiveAuthorization`);
\*   - `ReserveSlotOnReuse = TRUE`: charges the background slot limit again on
\*     retry (violates `NoSelfRejectionAfterOwnStart`);
\*   - `FreshMarkerOnRetry = TRUE`: picks a fresh timestamp marker per retry,
\*     the pre-fix bug (violates `NoSelfRejectionAfterOwnStart`);
\*   - `RequirePriorAttempt = FALSE` with `SharedFixtureMarker = TRUE`: a fresh
\*     handle with the same fixture timestamp adopts another handle's running
\*     row (violates `ExclusiveAuthorization`);
\*   - `LatchOnConfirmedAbort = TRUE` with `SharedFixtureMarker = TRUE`:
\*     latching `priorStartAttempted` on a confirmed MVCC conflict abort lets a
\*     loser retry adopt a competing handle's same-timestamp commit (violates
\*     `ExclusiveAuthorization`).

EXTENDS Naturals, FiniteSets, TLC, LeanDecision_ToolDispatch

CONSTANTS
  Dispatchers,
  SlotLimit,
  MaxAttempts,
  ReuseAnyRunning,
  ReserveSlotOnReuse,
  FreshMarkerOnRetry,
  RequirePriorAttempt,
  SharedFixtureMarker,
  LatchOnConfirmedAbort

ASSUME SlotLimit >= 1 /\ MaxAttempts >= 2

VARIABLES
  rowState,
  rowMarker,
  slotsUsed,
  status,
  attemptsLeft,
  marker,
  priorUnconfirmedStart,
  ambiguousLeft,
  conflictLeft

vars ==
  <<rowState, rowMarker, slotsUsed, status, attemptsLeft, marker,
    priorUnconfirmedStart, ambiguousLeft, conflictLeft>>

MarkerFor(d) ==
  IF SharedFixtureMarker THEN <<"shared", 0>> ELSE <<d, 0>>

NextMarker(d, attempt) ==
  IF FreshMarkerOnRetry THEN <<d, attempt>> ELSE MarkerFor(d)

StartedBy(d) ==
  IF ReuseAnyRunning THEN
    TRUE
  ELSE
    (IF RequirePriorAttempt THEN priorUnconfirmedStart[d] ELSE TRUE)
      /\ rowMarker = marker[d]

Init ==
  /\ rowState = "pending"
  /\ rowMarker = <<"none", 0>>
  /\ slotsUsed = 0
  /\ status = [d \in Dispatchers |-> "idle"]
  /\ attemptsLeft = [d \in Dispatchers |-> MaxAttempts]
  /\ marker = [d \in Dispatchers |-> MarkerFor(d)]
  /\ priorUnconfirmedStart = [d \in Dispatchers |-> FALSE]
  /\ ambiguousLeft = 1
  /\ conflictLeft = 1

TryDispatchAck(d) ==
  /\ status[d] \in {"idle", "retry"}
  /\ attemptsLeft[d] > 0
  /\ LET dec == dispatchStartDecision(rowState, TRUE, StartedBy(d))
     IN
       \/ /\ dec = "start"
          /\ IF slotsUsed < SlotLimit THEN
               /\ rowState' = "running"
               /\ rowMarker' = marker[d]
               /\ slotsUsed' = slotsUsed + 1
               /\ priorUnconfirmedStart' = [priorUnconfirmedStart EXCEPT ![d] = TRUE]
               /\ status' = [status EXCEPT ![d] = "authorized"]
             ELSE
               /\ UNCHANGED <<rowState, rowMarker, slotsUsed, priorUnconfirmedStart>>
               /\ status' = [status EXCEPT ![d] = "rejected"]
          /\ attemptsLeft' = [attemptsLeft EXCEPT ![d] = @ - 1]
          /\ UNCHANGED <<marker, ambiguousLeft, conflictLeft>>
       \/ /\ dec = "reuse"
          /\ IF ReserveSlotOnReuse THEN
               IF slotsUsed < SlotLimit THEN
                 /\ slotsUsed' = slotsUsed + 1
                 /\ status' = [status EXCEPT ![d] = "authorized"]
               ELSE
                 /\ UNCHANGED slotsUsed
                 /\ status' = [status EXCEPT ![d] = "rejected"]
             ELSE
               /\ UNCHANGED slotsUsed
               /\ status' = [status EXCEPT ![d] = "authorized"]
          /\ UNCHANGED <<rowState, rowMarker, priorUnconfirmedStart, marker, ambiguousLeft, conflictLeft>>
          /\ attemptsLeft' = [attemptsLeft EXCEPT ![d] = @ - 1]
       \/ /\ dec = "reject"
          /\ status' = [status EXCEPT ![d] = "rejected"]
          /\ attemptsLeft' = [attemptsLeft EXCEPT ![d] = @ - 1]
          /\ UNCHANGED <<rowState, rowMarker, slotsUsed, priorUnconfirmedStart, marker, ambiguousLeft, conflictLeft>>

\* Confirmed MVCC conflict abort: the transaction rolled back cleanly without
\* changing the durable row. Only the broken configuration (`LatchOnConfirmedAbort`)
\* latches reuse permission across this confirmed abort.
TryDispatchAbortedConflict(d) ==
  /\ status[d] \in {"idle", "retry"}
  /\ attemptsLeft[d] > 1
  /\ conflictLeft > 0
  /\ dispatchStartDecision(rowState, TRUE, StartedBy(d)) \in {"start", "reuse"}
  /\ status' = [status EXCEPT ![d] = "retry"]
  /\ attemptsLeft' = [attemptsLeft EXCEPT ![d] = @ - 1]
  /\ priorUnconfirmedStart' =
       IF LatchOnConfirmedAbort /\ dispatchStartDecision(rowState, TRUE, StartedBy(d)) = "start"
       THEN [priorUnconfirmedStart EXCEPT ![d] = TRUE]
       ELSE priorUnconfirmedStart
  /\ conflictLeft' = conflictLeft - 1
  /\ UNCHANGED <<rowState, rowMarker, slotsUsed, marker, ambiguousLeft>>

TryDispatchAmbiguousCommit(d) ==
  /\ status[d] \in {"idle", "retry"}
  /\ attemptsLeft[d] > 1
  /\ ambiguousLeft > 0
  /\ dispatchStartDecision(rowState, TRUE, StartedBy(d)) = "start"
  /\ slotsUsed < SlotLimit
  /\ rowState' = "running"
  /\ rowMarker' = marker[d]
  /\ slotsUsed' = slotsUsed + 1
  /\ priorUnconfirmedStart' = [priorUnconfirmedStart EXCEPT ![d] = TRUE]
  /\ status' = [status EXCEPT ![d] = "retry"]
  /\ attemptsLeft' = [attemptsLeft EXCEPT ![d] = @ - 1]
  /\ marker' = [marker EXCEPT ![d] = NextMarker(d, attemptsLeft[d] - 1)]
  /\ ambiguousLeft' = ambiguousLeft - 1
  /\ UNCHANGED conflictLeft

Done ==
  /\ \A d \in Dispatchers : status[d] \in {"authorized", "rejected"}
  /\ UNCHANGED vars

Next ==
  \/ \E d \in Dispatchers : TryDispatchAck(d)
  \/ \E d \in Dispatchers : TryDispatchAbortedConflict(d)
  \/ \E d \in Dispatchers : TryDispatchAmbiguousCommit(d)
  \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ rowState \in {"pending", "running"}
  /\ slotsUsed \in 0..SlotLimit
  /\ \A d \in Dispatchers :
       /\ status[d] \in {"idle", "retry", "authorized", "rejected"}
       /\ attemptsLeft[d] \in 0..MaxAttempts
       /\ priorUnconfirmedStart[d] \in BOOLEAN
  /\ ambiguousLeft \in 0..1
  /\ conflictLeft \in 0..1

ExclusiveAuthorization ==
  Cardinality({d \in Dispatchers : status[d] = "authorized"}) <= 1

SlotBudgetBound ==
  /\ slotsUsed <= SlotLimit
  /\ (rowState = "running" => slotsUsed = 1)

NoSelfRejectionAfterOwnStart ==
  \A d \in Dispatchers :
    (priorUnconfirmedStart[d] /\ rowState = "running" /\ rowMarker = MarkerFor(d))
      => status[d] # "rejected"

====

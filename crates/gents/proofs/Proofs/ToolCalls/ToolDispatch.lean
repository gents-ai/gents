import Proofs.Session.ToolExecution.State

/-! Settling a provider tool call whose execution has become ready. The call
re-reads its wall deadline at the moment it is ready: a deadline that has passed
settles as timed out whatever the call produced, and otherwise the call settles
by its receipt failure, then its early failure, then completion. -/

namespace ToolDispatch

inductive Settlement where
  | timedOut
  | receiptFailure
  | earlyFailure
  | completed
  deriving DecidableEq, Repr

def settleReady (expired receiptFailed earlyFailure : Bool) : Settlement :=
  if expired then .timedOut
  else if receiptFailed then .receiptFailure
  else if earlyFailure then .earlyFailure
  else .completed

theorem a_ready_call_past_its_deadline_is_timed_out (receiptFailed earlyFailure : Bool) :
    settleReady true receiptFailed earlyFailure = .timedOut := rfl

theorem timed_out_exactly_when_the_deadline_has_passed (expired receiptFailed earlyFailure : Bool) :
    settleReady expired receiptFailed earlyFailure = .timedOut ↔ expired = true := by
  cases expired <;> cases receiptFailed <;> cases earlyFailure <;> decide

theorem completed_only_without_a_deadline_or_failure (expired receiptFailed earlyFailure : Bool)
    (h : settleReady expired receiptFailed earlyFailure = .completed) :
    expired = false ∧ receiptFailed = false ∧ earlyFailure = false := by
  cases expired <;> cases receiptFailed <;> cases earlyFailure <;>
    first | exact ⟨rfl, rfl, rfl⟩ | simp [settleReady] at h

/-- What a dispatch under a wall deadline shows: whether the tool was started
and how the call settled. A deadline already past at dispatch settles the call
without starting it; a started call settles by `settleReady` when it becomes
ready, so a call that becomes ready past the deadline is timed out. -/
structure DeadlineDispatch where
  called : Bool
  settlement : Settlement
  deriving DecidableEq, Repr

def dispatchUnderDeadline (expiredAtDispatch readyAfterDeadline fails : Bool) : DeadlineDispatch :=
  if expiredAtDispatch then { called := false, settlement := .timedOut }
  else { called := true, settlement := settleReady readyAfterDeadline false fails }

theorem ready_tool_after_wall_deadline_is_timed_out :
    dispatchUnderDeadline false true false = { called := true, settlement := .timedOut } := rfl

theorem a_call_past_its_deadline_at_dispatch_is_never_started (readyAfterDeadline fails : Bool) :
    dispatchUnderDeadline true readyAfterDeadline fails =
      { called := false, settlement := .timedOut } := rfl

/-- What a failed tool-call write ends. An aborted commit wrote nothing, so a
call whose effect has not committed is refused and may be repeated. Once the
effect committed, or when the store did not confirm that the write failed
uncommitted, the call may have taken effect and is never invited to repeat.

A slow or contended store is not the turn's failure. `AccessClassification.StoreTransientClass`
distinguishes transient store failures known to be uncommitted
(`transientUncommitted`, such as write-admission timeouts or operations refused
on an already poisoned transaction) from transient failures whose commit outcome
is unknown (`transientUnknownOutcome`, such as caller abandonment, phase
timeouts, and query timeouts). Only a non-transient storage failure (`storage`,
such as a full store or permission denial) ends the turn. -/
inductive PersistenceFailure where
  | abortedConflict
  | unconfirmedConflict
  | transientUncommitted
  | transientUnknownOutcome
  | storage
  deriving DecidableEq, Repr

/-- Whether the call's effect has committed when the write fails. -/
inductive PersistenceStage where
  | beforeEffect
  | afterEffect
  deriving DecidableEq, Repr

inductive PersistenceAction where
  | denyRetryable
  | reportNotRepeatable
  | terminate
  deriving DecidableEq, Repr

def persistenceFailureAction : PersistenceStage → PersistenceFailure → PersistenceAction
  | .beforeEffect, .abortedConflict => .denyRetryable
  | .beforeEffect, .transientUncommitted => .denyRetryable
  | .afterEffect, .abortedConflict => .reportNotRepeatable
  | .afterEffect, .transientUncommitted => .reportNotRepeatable
  | _, .unconfirmedConflict => .reportNotRepeatable
  | _, .transientUnknownOutcome => .reportNotRepeatable
  | _, .storage => .terminate

/-- Consecutive refused calls after which the turn ends, so a store that stays busy
cannot loop the model. -/
def refusalLimit : Nat := 3

def refusalsExhausted (streak : Nat) : Bool := decide (refusalLimit ≤ streak)

theorem a_transient_store_failure_never_ends_the_turn_by_itself (stage : PersistenceStage)
    (failure : PersistenceFailure) (h : failure ≠ .storage) :
    persistenceFailureAction stage failure ≠ .terminate := by
  cases stage <;> cases failure <;> simp_all [persistenceFailureAction]

theorem only_storage_ends_the_turn (stage : PersistenceStage) (failure : PersistenceFailure)
    (h : persistenceFailureAction stage failure = .terminate) : failure = .storage := by
  cases stage <;> cases failure <;> simp_all [persistenceFailureAction]

theorem only_an_uncommitted_failure_before_the_effect_invites_a_repeat (stage : PersistenceStage)
    (failure : PersistenceFailure) :
    persistenceFailureAction stage failure = .denyRetryable ↔
      stage = .beforeEffect ∧
        (failure = .abortedConflict ∨ failure = .transientUncommitted) := by
  cases stage <;> cases failure <;> simp [persistenceFailureAction]

theorem an_unknown_outcome_failure_never_invites_a_repeat (stage : PersistenceStage) :
    persistenceFailureAction stage .transientUnknownOutcome = .reportNotRepeatable := by
  cases stage <;> rfl

theorem refusals_end_at_the_limit (streak : Nat) :
    refusalsExhausted streak = true ↔ refusalLimit ≤ streak := by
  simp [refusalsExhausted]

inductive DispatchStartDecision where
  | start
  | reuse
  | reject
  deriving DecidableEq, Repr

/-- Decision for starting a physical tool-call row inside an idempotent
dispatch transaction (`start_running_in_txn` and
`start_running_spawned_with_time`). A `pending` row matching this dispatch's
binding transitions to `running` (`start`). A `running` row matching this
dispatch's binding and started by this exact attempt reuses its stored
`started_at` without rewriting the row or reserving a second background slot
(`reuse`), making retries after an ambiguous commit idempotent. Any other
state, altered binding, or competing start is rejected (`reject`). -/
def dispatchStartDecision (state : ToolExecution.ToolCallState)
    (bindingMatches startedByThisAttempt : Bool) : DispatchStartDecision :=
  if !bindingMatches then .reject
  else match state with
    | .pending => .start
    | .running => if startedByThisAttempt then .reuse else .reject
    | .completed | .failed | .timedOut | .cancelled => .reject

/-- Only a fresh `pending → running` start reserves a background slot; a
`reuse` retry already holds the slot its committed attempt reserved. -/
def reservesBackgroundSlot : DispatchStartDecision → Bool
  | .start => true
  | .reuse | .reject => false

/-- Observed physical `AgentToolCall` row fields relevant to idempotent
dispatch start: lifecycle state, immutable/call binding match, stored start
attempt marker, and whether the start-written `await_mode` and selected tool
identity match this dispatch. -/
structure DispatchRow where
  state : ToolExecution.ToolCallState
  bindingMatches : Bool
  marker : Option Nat
  awaitModeMatches : Bool
  selectedToolMatches : Bool
  deriving DecidableEq, Repr

/-- Whether `row` carries the exact durable start written by `attempt` after
this invocation already attempted the `pending → running` write. Requiring
`priorStartAttempted` prevents a fresh handle that happens to share a fixture
timestamp from adopting an already-running row on its first attempt. -/
def startedByAttempt (priorStartAttempted : Bool) (attempt : Nat) (row : DispatchRow) : Bool :=
  priorStartAttempted && row.marker == some attempt && row.awaitModeMatches &&
    row.selectedToolMatches

def decideDispatchRow (priorStartAttempted : Bool) (attempt : Nat)
    (row : DispatchRow) : DispatchStartDecision :=
  dispatchStartDecision row.state row.bindingMatches
    (startedByAttempt priorStartAttempted attempt row)

/-- Durable state of `row` after a committed `pending → running` write by
`attempt`. -/
def applyDispatchStart (attempt : Nat) (row : DispatchRow) : DispatchRow :=
  if dispatchStartDecision row.state row.bindingMatches false = .start then
    { row with
      state := .running
      marker := some attempt
      awaitModeMatches := true
      selectedToolMatches := true }
  else
    row

theorem dispatchStartDecision_pending_starts (startedByThisAttempt : Bool) :
    dispatchStartDecision .pending true startedByThisAttempt = .start := rfl

theorem dispatchStartDecision_running_same_attempt_reuses :
    dispatchStartDecision .running true true = .reuse := rfl

theorem dispatchStartDecision_running_other_attempt_rejects :
    dispatchStartDecision .running true false = .reject := rfl

theorem dispatchStartDecision_mismatched_binding_rejects
    (state : ToolExecution.ToolCallState) (startedByThisAttempt : Bool) :
    dispatchStartDecision state false startedByThisAttempt = .reject := rfl

theorem dispatchStartDecision_terminal_rejects
    (state : ToolExecution.ToolCallState) (bindingMatches startedByThisAttempt : Bool)
    (hterminal : HasTerminal.isTerminal state) :
    dispatchStartDecision state bindingMatches startedByThisAttempt = .reject := by
  cases state <;> cases bindingMatches <;> cases startedByThisAttempt <;>
    simp [HasTerminal.isTerminal, dispatchStartDecision] at hterminal ⊢

theorem dispatchStartDecision_start_iff
    (state : ToolExecution.ToolCallState) (bindingMatches startedByThisAttempt : Bool) :
    dispatchStartDecision state bindingMatches startedByThisAttempt = .start ↔
      state = .pending ∧ bindingMatches = true := by
  cases state <;> cases bindingMatches <;> cases startedByThisAttempt <;>
    simp [dispatchStartDecision]

theorem dispatchStartDecision_reuse_iff
    (state : ToolExecution.ToolCallState) (bindingMatches startedByThisAttempt : Bool) :
    dispatchStartDecision state bindingMatches startedByThisAttempt = .reuse ↔
      state = .running ∧ bindingMatches = true ∧ startedByThisAttempt = true := by
  cases state <;> cases bindingMatches <;> cases startedByThisAttempt <;>
    simp [dispatchStartDecision]

theorem reservesBackgroundSlot_iff_start (d : DispatchStartDecision) :
    reservesBackgroundSlot d = true ↔ d = .start := by
  cases d <;> decide

theorem retry_after_ambiguous_commit_reuses_without_second_slot
    (attempt : Nat) (row : DispatchRow)
    (hstart : dispatchStartDecision row.state row.bindingMatches false = .start) :
    decideDispatchRow true attempt (applyDispatchStart attempt row) = .reuse ∧
      reservesBackgroundSlot (decideDispatchRow true attempt (applyDispatchStart attempt row)) =
        false := by
  have ⟨hstate, hbind⟩ := (dispatchStartDecision_start_iff row.state row.bindingMatches false).mp hstart
  simp [applyDispatchStart, hstate, hbind, decideDispatchRow, startedByAttempt,
    dispatchStartDecision, reservesBackgroundSlot]

theorem competing_attempt_after_start_always_rejects
    (winner challenger : Nat) (priorStartAttempted : Bool) (row : DispatchRow)
    (hstart : dispatchStartDecision row.state row.bindingMatches false = .start)
    (hne : challenger ≠ winner) :
    decideDispatchRow priorStartAttempted challenger (applyDispatchStart winner row) = .reject := by
  have ⟨hstate, hbind⟩ := (dispatchStartDecision_start_iff row.state row.bindingMatches false).mp hstart
  have hbeq : (some winner == some challenger) = false := by
    simp [beq_iff_eq, Ne.symm hne]
  cases priorStartAttempted <;>
    simp [applyDispatchStart, hstate, hbind, decideDispatchRow, startedByAttempt,
      dispatchStartDecision, hbeq]

theorem fresh_attempt_without_prior_start_always_rejects
    (winner challenger : Nat) (row : DispatchRow)
    (hstart : dispatchStartDecision row.state row.bindingMatches false = .start) :
    decideDispatchRow false challenger (applyDispatchStart winner row) = .reject := by
  have ⟨hstate, hbind⟩ := (dispatchStartDecision_start_iff row.state row.bindingMatches false).mp hstart
  simp [applyDispatchStart, hstate, hbind, decideDispatchRow, startedByAttempt,
    dispatchStartDecision]

theorem altered_binding_or_dispatch_fields_after_start_reject
    (attempt : Nat) (row : DispatchRow)
    (hstart : dispatchStartDecision row.state row.bindingMatches false = .start) :
    let committed := applyDispatchStart attempt row
    decideDispatchRow true attempt { committed with bindingMatches := false } = .reject ∧
      decideDispatchRow true attempt { committed with awaitModeMatches := false } = .reject ∧
      decideDispatchRow true attempt { committed with selectedToolMatches := false } = .reject := by
  have ⟨hstate, hbind⟩ := (dispatchStartDecision_start_iff row.state row.bindingMatches false).mp hstart
  simp [applyDispatchStart, hstate, hbind, decideDispatchRow, startedByAttempt,
    dispatchStartDecision]

end ToolDispatch

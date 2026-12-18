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

end ToolDispatch

import Proofs.Shared.CompletionRetry.State

namespace CompletionRetry

inductive Action where
  | issue
  /-- Any provider-attempt failure, classified. Provider idle expiry (no
  transport activity within the configured window, including the header wait)
  is a `.transport` observation of this action, independent of the execution
  lease; it adds no transition or budget of its own. -/
  | observeFailure (failure : FailureClass) (error : String) (wake : Time)
  /-- Enabled only after CanonicalOutput.Execution.retractBeforeRetry has
  durably appended the Retracted closure. -/
  | confirmRetraction (durable : Bool)
  | schedule
  | wake (observedAt : Time)
  /-- CanonicalOutput.Execution.acceptAndPublish supplies this accepted header. -/
  | accept (header : Nat)
  | acceptedToolFailure
  /-- The one-shot repair attempt. Native repair also removes every reasoning
  block from the provider input: removing all reasoning is a leading run, so the
  retry is accepted under preserved thinking, and the accepted turn's capture
  (without the removed reasoning) becomes the replay frontier. -/
  | repairIssue
  /-- The one forced reduction after a context overflow: the provider input is
  rebuilt under the provider's limit and issued again. -/
  | compactIssue
  /-- Observe usage already accounted by the InferenceCall owner. The native
  accounting bridge supplies completeness and replay idempotency. -/
  | recordUsage (tokens : Nat)
  deriving DecidableEq, Repr

def step? (s : State) : Action → Option State
  | .issue =>
      if s.phase = .issuing ∨ s.phase = .guiding then some { s with phase := .streaming } else none
  | .observeFailure failure error wake =>
      if s.phase = .streaming then
        match failure with
        | .permanent => some { s with phase := .failedPermanent }
        | retryable => some { s with phase := .retractRequired retryable error wake }
      else none
  | .confirmRetraction durable =>
      match s.phase with
      | .retractRequired failure error wake =>
          if durable then some { s with phase := .retracted failure error wake } else none
      | _ => none
  | .schedule =>
      match s.phase with
      | .retracted .transport _ wake =>
          if ¬ withinMaxWait s.now wake s.budget.maxWait then
            some { s with phase := .failedPermanent }
          else if s.transportUsed < s.budget.transportRetries ∧
              fitsDeadline wake s.deadline ∧ s.now ≤ wake then
            some { s with phase := .backingOff wake,
                          transportUsed := s.transportUsed + 1,
                          attempt := s.attempt + 1 }
          else some { s with phase := .exhausted }
      | .retracted .emptySample _ wake =>
          if s.emptyUsed < s.budget.emptyRetries ∧
              fitsDeadline wake s.deadline ∧ s.now ≤ wake then
            some { s with phase := .backingOff wake,
                          emptyUsed := s.emptyUsed + 1,
                          attempt := s.attempt + 1 }
          else some { s with phase := .exhausted }
      | .retracted .emptyWithoutFinish _ wake =>
          if ¬ withinMaxWait s.now wake s.budget.maxWait then
            some { s with phase := .failedPermanent }
          else if emptyWithoutFinishAdmitted wake s.emptyWithoutFinishUsed
                s.budget.transportRetries s.deadline ∧
              s.now ≤ wake then
            some { s with phase := .backingOff wake,
                          emptyWithoutFinishUsed := s.emptyWithoutFinishUsed + 1,
                          attempt := s.attempt + 1 }
          else some { s with phase := .exhausted }
      | .retracted .outputLimit _ wake =>
          if s.emptyUsed < s.budget.emptyRetries ∧
              fitsDeadline wake s.deadline ∧ s.now ≤ wake then
            some { s with phase := .guiding,
                          emptyUsed := s.emptyUsed + 1,
                          attempt := s.attempt + 1 }
          else some { s with phase := .exhausted }
      | .retracted .parseBadRequest error wake =>
          if s.lastParseError ≠ some error ∧
              s.resampleUsed < s.budget.resampleRetries ∧
              fitsDeadline wake s.deadline ∧ s.now ≤ wake then
            some { s with phase := .backingOff wake,
                          resampleUsed := s.resampleUsed + 1,
                          lastParseError := some error,
                          attempt := s.attempt + 1 }
          else if (s.lastParseError = some error ∨
                    s.resampleUsed ≥ s.budget.resampleRetries) ∧
                  s.budget.allowRepair ∧ ¬ s.repairUsed then
            some { s with phase := .repairing, lastParseError := some error }
          else some { s with phase := .exhausted }
      | .retracted .reasoningRejected error _ =>
          if s.budget.allowRepair ∧ ¬ s.repairUsed then
            some { s with phase := .repairing, lastParseError := some error }
          else some { s with phase := .exhausted }
      | .retracted .contextOverflow _ _ =>
          if ¬ s.compactUsed then some { s with phase := .compacting }
          else some { s with phase := .exhausted }
      | .retracted .accountLimited _ _ =>
          if s.accountUsed < s.budget.accountHops then
            some { s with phase := .issuing, accountUsed := s.accountUsed + 1,
                          attempt := s.attempt + 1 }
          else some { s with phase := .exhausted }
      | .retracted .captureStoreTransient _ wake =>
          if s.storeTransientUsed < s.budget.storeTransientRetries ∧
              fitsDeadline wake s.deadline ∧ s.now ≤ wake then
            some { s with phase := .backingOff wake,
                          storeTransientUsed := s.storeTransientUsed + 1,
                          attempt := s.attempt + 1 }
          else some { s with phase := .exhausted }
      | .retracted .permanent _ _ => some { s with phase := .failedPermanent }
      | _ => none
  | .wake observedAt =>
      match s.phase with
      | .backingOff scheduled =>
          if scheduled ≤ observedAt ∧ s.now ≤ observedAt ∧ fitsDeadline observedAt s.deadline then
            some { s with phase := .issuing, now := observedAt }
          else none
      | _ => none
  | .accept header =>
      if s.phase = .streaming then some { s with phase := .accepted header } else none
  | .acceptedToolFailure =>
      match s.phase with
      | .accepted header => some { s with phase := .acceptedToolFailed header }
      | _ => none
  | .repairIssue =>
      if s.phase = .repairing ∧ ¬ s.repairUsed then
        some { s with phase := .issuing, repairUsed := true, attempt := s.attempt + 1 }
      else none
  | .compactIssue =>
      if s.phase = .compacting ∧ ¬ s.compactUsed then
        some { s with phase := .issuing, compactUsed := true, attempt := s.attempt + 1 }
      else none
  | .recordUsage tokens =>
      some { s with usageCharged := s.usageCharged + tokens }

def Transition (before after : State) : Prop :=
  ∃ action, step? before action = some after

inductive Trace : State → State → Prop
  | refl (state) : Trace state state
  | step {before middle after} : Transition before middle → Trace middle after →
      Trace before after

end CompletionRetry

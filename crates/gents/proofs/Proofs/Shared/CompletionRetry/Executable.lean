import Proofs.Shared.CompletionRetry.Properties

namespace CompletionRetry

def defaultBudget : Budget :=
  { transportRetries := 3, resampleRetries := 2, allowRepair := true }

def baseState
    (request : CanonicalOutput.DocId := 10)
    (scope : Nat := 0)
    (turn : Nat := 0)
    (phase : Phase := .streaming)
    (budget : Budget := defaultBudget)
    (transportUsed : Nat := 0)
    (resampleUsed : Nat := 0)
    (repairUsed : Bool := false)
    (accountUsed : Nat := 0)
    (lastParseError : Option String := none)
    (now : Time := 10)
    (deadline : Option Time := none)
    (attempt : Nat := 0)
    (usageCharged : Nat := 0) : State :=
  { request, scope, turn, phase, budget, transportUsed, resampleUsed, repairUsed, accountUsed,
    lastParseError, now, deadline, attempt, usageCharged }

structure RetryCase where
  name : String
  pre : State
  action : Action
  post : Option State
  origin : Option FailureOrigin := none
  deriving Repr

private def witness (name : String) (pre : State) (action : Action) : RetryCase :=
  { name, pre, action, post := step? pre action }

private def failureOriginWitness (name : String) (pre : State)
    (origin : FailureOrigin) (error : String) (wake : Time) : RetryCase :=
  let action := Action.observeFailure origin.class error wake
  { name, pre, action, post := step? pre action, origin := some origin }

def retryCases : List RetryCase :=
  let transportRequired := step? baseState (.observeFailure .transport "io" 12)
  let transportRetracted := transportRequired.bind fun state =>
    step? state (.confirmRetraction true)
  let accepted := step? baseState (.accept 200)
  let repairIssued := step? { baseState with phase := .repairing } .repairIssue
  [ witness "transport_failure_requires_retraction" baseState
      (.observeFailure .transport "io" 12)
  , witness "cannot_schedule_before_retraction"
      (transportRequired.getD baseState) .schedule
  , witness "uncommitted_retraction_is_rejected"
      (transportRequired.getD baseState) (.confirmRetraction false)
  , witness "durable_retraction_is_observed"
      (transportRequired.getD baseState) (.confirmRetraction true)
  , witness "transport_backoff_only_after_retraction"
      (transportRetracted.getD baseState) .schedule
  , witness "parse_resample_only_after_retraction"
      { baseState with phase := .retracted .parseBadRequest "json" 12 } .schedule
  , witness "deterministic_parse_moves_to_repair"
      { baseState with
          phase := .retracted .parseBadRequest "json" 12
          lastParseError := some "json"
          resampleUsed := 1 } .schedule
  , witness "accepted_publication_closes_retry" baseState (.accept 200)
  , witness "accepted_failure_cannot_retract"
      (accepted.getD baseState) (.observeFailure .transport "late" 12)
  , witness "accepted_tool_failure_is_terminal_observation"
      (accepted.getD baseState) .acceptedToolFailure
  , witness "accepted_publication_cannot_schedule"
      (accepted.getD baseState) .schedule
  , witness "usage_is_charged_before_retraction"
      { baseState with
        phase := .retractRequired .transport "io" 12
        usageCharged := 21 } (.confirmRetraction true)
  , witness "late_usage_is_still_charged"
      (accepted.getD baseState) (.recordUsage 9)
  , witness "transport_budget_exhaustion_is_terminal_for_policy"
      { baseState with
          phase := .retracted .transport "io" 12
          transportUsed := defaultBudget.transportRetries } .schedule
  , witness "parse_budget_without_repair_is_exhausted"
      { baseState with
          phase := .retracted .parseBadRequest "json" 12
          budget := { defaultBudget with allowRepair := false }
          resampleUsed := defaultBudget.resampleRetries } .schedule
  , witness "retry_wake_past_deadline_is_exhausted"
      { baseState with
          phase := .retracted .transport "io" 12
          deadline := some 11 } .schedule
  , witness "repair_issue_consumes_its_only_capability"
      { baseState with phase := .repairing } .repairIssue
  , witness "second_repair_issue_is_rejected"
      (repairIssued.getD baseState) .repairIssue
  , failureOriginWitness "local_request_build_fails_permanently_without_retry"
      baseState .localRequestBuild "malformed local request" 12
  , failureOriginWitness "retryable_transport_still_requires_retraction"
      baseState .retryableTransport "connection reset" 12
  , failureOriginWitness "provider_stream_malformed_requires_retraction"
      baseState .providerStreamMalformed "incomplete content block" 12
  , failureOriginWitness "provider_reasoning_rejection_requires_retraction"
      baseState .providerReasoningRejected "invalid thinking signature" 12
  , witness "reasoning_rejection_moves_directly_to_repair"
      { baseState with phase := .retracted .reasoningRejected "invalid thinking signature" 12 }
      .schedule
  , witness "reasoning_rejection_after_repair_is_exhausted"
      { baseState with
          phase := .retracted .reasoningRejected "invalid thinking signature" 12
          repairUsed := true } .schedule
  , witness "context_overflow_moves_directly_to_compaction"
      { baseState with phase := .retracted .contextOverflow "prompt is too long" 12 }
      .schedule
  , witness "compact_issue_consumes_its_only_capability"
      { baseState with phase := .compacting } .compactIssue
  , witness "context_overflow_after_compaction_is_exhausted"
      { baseState with
          phase := .retracted .contextOverflow "prompt is too long" 12
          compactUsed := true } .schedule
  , failureOriginWitness "provider_account_limit_requires_retraction"
      baseState .providerAccountLimited "account limit reached" 12
  , witness "account_limit_reissues_on_next_account_without_backoff"
      { baseState with
          phase := .retracted .accountLimited "account limit reached" 12
          budget := { defaultBudget with accountHops := 2 } } .schedule
  , witness "account_hops_exhausted_is_terminal_for_policy"
      { baseState with
          phase := .retracted .accountLimited "account limit reached" 12
          budget := { defaultBudget with accountHops := 1 }
          accountUsed := 1 } .schedule
  , witness "empty_sample_retry_independent_of_transport"
      { baseState with
          phase := .retracted .emptySample "empty" 12
          transportUsed := defaultBudget.transportRetries } .schedule
  , witness "empty_sample_retry_exhausted"
      { baseState with
          phase := .retracted .emptySample "empty" 12
          emptyUsed := 1 } .schedule
  , witness "empty_sample_retry_respects_deadline"
      { baseState with
          phase := .retracted .emptySample "empty" 12
          deadline := some 11 } .schedule
  , witness "transport_wait_beyond_max_wait_is_usage_limited"
      { baseState with
          phase := .retracted .transport "rate limited" 400
          budget := { defaultBudget with maxWait := some 300 } } .schedule
  , witness "transport_wait_within_max_wait_backs_off"
      { baseState with
          phase := .retracted .transport "rate limited" 300
          budget := { defaultBudget with maxWait := some 300 } } .schedule
  , witness "transport_wait_beyond_max_wait_without_budget_is_usage_limited"
      { baseState with
          phase := .retracted .transport "rate limited" 400
          budget := { defaultBudget with maxWait := some 300 }
          transportUsed := defaultBudget.transportRetries } .schedule
  , witness "transport_wait_at_zero_max_wait_backs_off_only_now"
      { baseState with
          phase := .retracted .transport "rate limited" 10
          budget := { defaultBudget with maxWait := some 0 } } .schedule
  , failureOriginWitness "capture_store_transient_requires_retraction"
      baseState .captureStoreTransient "embedded transaction commit timed out after 60s" 12
  , witness "store_transient_retry_independent_of_transport"
      { baseState with
          phase := .retracted .captureStoreTransient "commit timed out" 12
          transportUsed := defaultBudget.transportRetries } .schedule
  , witness "store_transient_retry_exhausted"
      { baseState with
          phase := .retracted .captureStoreTransient "commit timed out" 12
          storeTransientUsed := defaultBudget.storeTransientRetries } .schedule
  , witness "store_transient_retry_respects_deadline"
      { baseState with
          phase := .retracted .captureStoreTransient "commit timed out" 12
          deadline := some 11 } .schedule
  ]

theorem retryCases_count : retryCases.length = 41 := by decide

theorem retry_cases_pin_publication_boundary :
    retryCases.map (fun c => c.post.isSome) =
      [true, false, false, true, true, true, true, true, false, true, false, true, true,
       true, true, true, true, false, true, true, true, true, true, true, true, true,
       true, true, true, true, true, true, true, true, true, true, true, true, true,
       true, true] := by
  native_decide

theorem retry_cases_pin_exhaustion_and_single_repair :
    ((retryCases.take 18).drop 13).map (fun c => c.post.map (fun state => state.phase)) =
      [some .exhausted, some .exhausted, some .exhausted, some .issuing, none] ∧
    ((retryCases.take 18).drop 13).map (fun c => c.post.map (fun state => state.repairUsed)) =
      [some false, some false, some false, some true, none] := by
  native_decide

theorem local_request_build_case_retains_retry_budget :
    ((retryCases.drop 18).head?).bind (fun c => c.post.map (fun state =>
      (state.phase, state.transportUsed, state.resampleUsed, state.attempt))) =
      some (.failedPermanent, 0, 0, 0) := by
  native_decide

theorem retryable_transport_case_still_enters_retraction :
    ((retryCases.drop 19).head?).bind (fun c => c.post.map (·.phase)) =
      some (.retractRequired .transport "connection reset" 12) := by
  native_decide

theorem provider_stream_malformed_case_still_enters_retraction :
    ((retryCases.drop 20).head?).bind (fun c => c.post.map (·.phase)) =
      some (.retractRequired .transport "incomplete content block" 12) := by
  native_decide

theorem reasoning_rejection_cases_repair_once :
    ((retryCases.drop 21).take 3).map (fun c => c.post.map (·.phase)) =
      [some (.retractRequired .reasoningRejected "invalid thinking signature" 12),
       some .repairing, some .exhausted] := by
  native_decide

theorem context_overflow_cases_compact_once :
    ((retryCases.drop 24).take 3).map (fun c => c.post.map (fun state =>
      (state.phase, state.compactUsed, state.attempt))) =
      [some (.compacting, false, 0), some (.issuing, true, 1), some (.exhausted, true, 0)] := by
  native_decide

theorem reasoning_rejection_never_backs_off (s : State) (error : String) (wake : Time)
    (after : State) (hphase : s.phase = .retracted .reasoningRejected error wake)
    (h : step? s .schedule = some after) :
    after.phase = .repairing ∨ after.phase = .exhausted := by
  simp only [step?, hphase] at h
  split at h <;> cases h <;> simp

theorem account_limit_cases_rotate_without_budget :
    ((retryCases.drop 27).take 3).map (fun c => c.post.map (fun state =>
      (state.phase, state.transportUsed, state.accountUsed, state.attempt))) =
      [some (.retractRequired .accountLimited "account limit reached" 12, 0, 0, 0),
       some (.issuing, 0, 1, 1), some (.exhausted, 0, 1, 0)] := by
  native_decide

/-- A rotation reissues at once and spends neither transport nor resample
budget. -/
theorem account_limit_never_backs_off (s : State) (error : String) (wake : Time)
    (after : State) (hphase : s.phase = .retracted .accountLimited error wake)
    (h : step? s .schedule = some after) :
    (after.phase = .issuing ∧ after.accountUsed = s.accountUsed + 1 ∧
        s.accountUsed < s.budget.accountHops ∧ after.transportUsed = s.transportUsed ∧
        after.resampleUsed = s.resampleUsed) ∨
      after.phase = .exhausted := by
  simp only [step?, hphase] at h
  split at h <;> cases h
  · exact Or.inl ⟨rfl, rfl, by assumption, rfl, rfl⟩
  · exact Or.inr rfl

/-- The policy holds a transport wait up to its cap; the provider's
rate-limit wait beyond it fails as the provider's usage limit without spending
the budget, even when the budget is already spent. A wake at the cap's
boundary, including a zero cap with a wake now, still backs off. -/
theorem max_wait_cases_cap_the_held_wait :
    ((retryCases.drop 33).take 4).map (fun c => c.post.map (fun state =>
      (state.phase, state.transportUsed, state.attempt))) =
      [some (.failedPermanent, 0, 0), some (.backingOff 300, 1, 1),
       some (.failedPermanent, defaultBudget.transportRetries, 0),
       some (.backingOff 10, 1, 1)] := by
  native_decide

theorem store_transient_cases_are_independent_of_transport_and_bounded :
    ((retryCases.drop 37).take 4).map (fun c => c.post.map (fun state =>
      (state.phase, state.transportUsed, state.storeTransientUsed))) =
      [some (.retractRequired .captureStoreTransient "embedded transaction commit timed out after 60s" 12, 0, 0),
       some (.backingOff 12, defaultBudget.transportRetries, 1),
       some (.exhausted, 0, defaultBudget.storeTransientRetries),
       some (.exhausted, 0, 0)] := by
  native_decide

end CompletionRetry

namespace CompletionRetry

/-- A blank provider response cannot spend the transport retry budget; it can
only be retried after its unpublished attempt has been retracted. -/
theorem empty_sample_waits_for_retraction_and_has_independent_budget :
    let initial := { baseState with transportUsed := defaultBudget.transportRetries }
    let observed := step? initial (.observeFailure .emptySample "empty" 12)
    let retracted := observed.bind fun s => step? s (.confirmRetraction true)
    (observed.bind fun s => step? s .schedule) = none ∧
      (retracted.bind fun s => step? s .schedule).map (fun s =>
        (s.phase, s.transportUsed, s.emptyUsed)) =
        some (.backingOff 12, defaultBudget.transportRetries, 1) := by
  native_decide

theorem empty_sample_exhaustion_and_deadline :
    (step? { baseState with
        phase := .retracted .emptySample "empty" 12
        emptyUsed := 1 } .schedule).map (·.phase) = some .exhausted ∧
    (step? { baseState with
        phase := .retracted .emptySample "empty" 12
        deadline := some 11 } .schedule).map (·.phase) = some .exhausted := by
  native_decide

end CompletionRetry

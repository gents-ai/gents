import Proofs.Session.RequestExecutionLease.Transition

namespace RequestExecutionLease

variable {Generation : Type} [DecidableEq Generation]

theorem claim_installs_generation_duration_and_deadline
    (pre post : World Generation) (generation : Generation) (duration deadline : Time)
    (h : step? pre (.claim .mutationWriteGate generation duration deadline) = some post) :
    post.request = .claimed ∧ post.lease = .active generation duration deadline ∧
      generation ∈ post.usedGenerations := by
  cases hlease : pre.lease <;> simp [step?, hlease] at h
  rcases h with ⟨_, rfl⟩
  simp

theorem claim_generation_was_fresh
    (pre post : World Generation) (generation : Generation) (duration deadline : Time)
    (h : step? pre (.claim .mutationWriteGate generation duration deadline) = some post) :
    fresh pre generation := by
  cases hlease : pre.lease with
  | vacant =>
      simp only [step?, hlease] at h
      split at h
      · rename_i hguard
        exact hguard.2.2.2.1
      · contradiction
  | active owner duration deadline => simp [step?, hlease] at h
  | recoverable owner duration deadline => simp [step?, hlease] at h
  | terminal owner outcome => simp [step?, hlease] at h

theorem append_output_is_identity_and_never_renews
    (pre post : World Generation) (generation : Generation)
    (h : step? pre (.appendOutput .mutationWriteGate generation) = some post) :
    post = pre ∧ effectiveExpiry post = effectiveExpiry pre := by
  simp only [step?] at h
  split at h
  · cases h; exact ⟨rfl, rfl⟩
  · contradiction

theorem producer_decision_is_identity_and_never_renews
    (pre post : World Generation) (generation : Generation) (decision : ProducerDecision)
    (h : step? pre (.authorizeProducerDecision .mutationWriteGate generation decision) =
      some post) : post = pre ∧ effectiveExpiry post = effectiveExpiry pre := by
  cases hlease : pre.lease <;> simp [step?, hlease] at h
  exact ⟨h.2.symm, congrArg effectiveExpiry h.2.symm⟩

theorem socket_traffic_does_not_renew
    (pre post : World Generation) (generation : Generation)
    (h : step? pre (.socketTraffic generation) = some post) : post = pre := by
  cases hlease : pre.lease <;> simp [step?, hlease] at h
  exact h.2.symm

theorem no_op_does_not_renew
    (pre post : World Generation) (generation : Generation)
    (h : step? pre (.noOp generation) = some post) : post = pre := by
  cases hlease : pre.lease <;> simp [step?, hlease] at h
  exact h.2.symm

theorem stale_generation_cannot_append
    (pre : World Generation) (owner stale : Generation) (duration deadline : Time)
    (hlease : pre.lease = .active owner duration deadline) (hstale : stale ≠ owner) :
    step? pre (.appendOutput .mutationWriteGate stale) = none := by
  simp [step?, admitted, hlease, Ne.symm hstale]

theorem stale_generation_cannot_renew
    (pre : World Generation) (owner stale : Generation)
    (duration deadline expectedDeadline : Time)
    (hlease : pre.lease = .active owner duration deadline) (hstale : stale ≠ owner) :
    step? pre (.renew .mutationWriteGate stale expectedDeadline) = none := by
  simp [step?, admitted, hlease, Ne.symm hstale]

theorem stale_generation_cannot_report_progress
    (pre : World Generation) (owner stale : Generation)
    (duration deadline expectedDeadline : Time)
    (hlease : pre.lease = .active owner duration deadline) (hstale : stale ≠ owner) :
    step? pre (.progress .mutationWriteGate stale expectedDeadline) = none := by
  simp [step?, admitted, hlease, Ne.symm hstale]

theorem expired_rejects_all_producer_actions
    (pre : World Generation) (owner : Generation) (duration deadline : Time)
    (decision : ProducerDecision) (outcome : Outcome)
    (hlease : pre.lease = .active owner duration deadline) (hexpired : deadline ≤ pre.now) :
    step? pre (.begin .mutationWriteGate owner) = none ∧
      step? pre (.appendOutput .mutationWriteGate owner) = none ∧
      step? pre (.renew .mutationWriteGate owner deadline) = none ∧
      step? pre (.progress .mutationWriteGate owner deadline) = none ∧
      step? pre (.authorizeProducerDecision .mutationWriteGate owner decision) = none ∧
      step? pre (.finalize .mutationWriteGate owner outcome) = none := by
  have hnot : ¬ admitted pre .mutationWriteGate owner := by
    simp [admitted, hlease, Nat.not_lt_of_ge hexpired]
  simp [step?, hlease, hnot]

theorem renewal_success_is_due_exact_cas_and_advances
    (pre post : World Generation) (generation : Generation)
    (duration deadline expectedDeadline : Time)
    (hlease : pre.lease = .active generation duration deadline)
    (h : step? pre (.renew .mutationWriteGate generation expectedDeadline) = some post) :
    expectedDeadline = deadline ∧ renewalDue duration deadline ≤ pre.now ∧
      pre.now < deadline ∧ deadline < pre.now + duration ∧
      post.lease = .active generation duration (pre.now + duration) := by
  simp [step?, hlease, admitted, renewDeadline] at h
  rcases h with ⟨⟨hlive, hcas, hdue, hadvance, _⟩, rfl⟩
  exact ⟨hcas.symm, hdue, hlive, hadvance, rfl⟩

/-- Committing progress evidence extends the deadline exactly like an explicit
renewal does: the same deadline CAS, the same duration-derived deadline, and
the owner generation and duration untouched. -/
theorem progress_renews
    (pre post : World Generation) (generation : Generation)
    (duration deadline expectedDeadline : Time)
    (hlease : pre.lease = .active generation duration deadline)
    (h : step? pre (.progress .mutationWriteGate generation expectedDeadline) = some post) :
    expectedDeadline = deadline ∧ pre.now < deadline ∧ deadline < pre.now + duration ∧
      post.lease = .active generation duration (pre.now + duration) := by
  simp [step?, hlease, admitted, renewDeadline] at h
  rcases h with ⟨⟨hlive, hcas, hadvance, _⟩, rfl⟩
  exact ⟨hcas.symm, hlive, hadvance, rfl⟩

/-- Progress renewal keeps the deadline ahead of the clock at admission, so a
committed progress step is never a renewal of an already expired lease. -/
theorem progress_keeps_deadline_ahead
    (pre post : World Generation) (generation : Generation)
    (duration deadline expectedDeadline : Time)
    (hlease : pre.lease = .active generation duration deadline)
    (h : step? pre (.progress .mutationWriteGate generation expectedDeadline) = some post) :
    pre.now < effectiveExpiry post ∧ deadline < effectiveExpiry post := by
  have renewed := progress_renews pre post generation duration deadline expectedDeadline
    hlease h
  obtain ⟨_, hlive, hadvance, hlease'⟩ := renewed
  simp only [effectiveExpiry, hlease']
  exact ⟨Nat.lt_trans hlive hadvance, hadvance⟩

/-- Progress evidence is not a renewal timer: a live lease whose deadline is
still `duration` ahead cannot be extended by reporting progress. -/
theorem progress_on_a_full_deadline_is_rejected
    (pre : World Generation) (generation : Generation) (duration : Time)
    (hlease : pre.lease = .active generation duration pre.now) :
    step? pre (.progress .mutationWriteGate generation pre.now) = none := by
  simp [step?, hlease, admitted, renewDeadline]

theorem progress_before_due_is_admitted_unlike_renewal
    (pre : World Generation) (generation : Generation) (duration deadline : Time)
    (hlease : pre.lease = .active generation duration deadline)
    (hlive : pre.now < deadline) (hearly : pre.now < renewalDue duration deadline)
    (hadvance : deadline < pre.now + duration)
    (hrenewable : renewableLifecycle pre.request) :
    step? pre (.progress .validatedTransaction generation deadline) =
      some { pre with lease := .active generation duration (pre.now + duration) } ∧
    step? pre (.renew .validatedTransaction generation deadline) = none := by
  have hnotdue : ¬ renewalDue duration deadline ≤ pre.now := Nat.not_le_of_gt hearly
  simp [step?, hlease, admitted, hlive, hadvance, hrenewable, renewDeadline, hnotdue]

theorem renewal_before_due_is_rejected
    (pre : World Generation) (generation : Generation) (duration deadline : Time)
    (hlease : pre.lease = .active generation duration deadline)
    (hearly : pre.now < renewalDue duration deadline) :
    step? pre (.renew .mutationWriteGate generation deadline) = none := by
  simp [step?, hlease, admitted, Nat.not_le_of_gt hearly]

theorem renewal_stale_deadline_cas_is_rejected
    (pre : World Generation) (generation : Generation)
    (duration deadline staleDeadline : Time)
    (hlease : pre.lease = .active generation duration deadline)
    (hstale : staleDeadline ≠ deadline) :
    step? pre (.renew .mutationWriteGate generation staleDeadline) = none := by
  simp [step?, hlease, hstale.symm]

theorem duration_one_renewal_cannot_advance
    (pre : World Generation) (generation : Generation) (deadline : Time)
    (hlease : pre.lease = .active generation 1 deadline) :
    step? pre (.renew .mutationWriteGate generation deadline) = none := by
  by_cases hlive : pre.now < deadline
  · have hbound : pre.now + 1 ≤ deadline := hlive
    simp [step?, hlease, admitted, renewDeadline, hlive, Nat.not_lt_of_ge hbound]
  · simp [step?, hlease, admitted, hlive]

theorem incoherent_terminal_request_cannot_renew
    (pre : World Generation) (generation : Generation)
    (duration deadline : Time) (outcome : Outcome)
    (hlease : pre.lease = .active generation duration deadline)
    (hrequest : pre.request = outcome.requestState) :
    step? pre (.renew .mutationWriteGate generation deadline) = none := by
  cases outcome <;> simp_all [step?, hlease, Outcome.requestState, renewableLifecycle]

/-- Two successful renewals of one fixed-duration lease are cadence-separated;
the clock premise is not a scheduler-liveness claim. -/
theorem consecutive_renewals_obey_cadence
    (firstPre firstPost secondPre secondPost : World Generation)
    (generation : Generation) (duration firstDeadline secondTime : Time)
    (hfirstLease : firstPre.lease = .active generation duration firstDeadline)
    (hfirst : step? firstPre (.renew .mutationWriteGate generation firstDeadline) =
      some firstPost)
    (hsecondPre : secondPre = { firstPost with now := secondTime })
    (hsecond : step? secondPre
      (.renew .mutationWriteGate generation (firstPre.now + duration)) = some secondPost) :
    renewalDue duration (firstPre.now + duration) ≤ secondTime := by
  have hfirstResult := renewal_success_is_due_exact_cas_and_advances
    firstPre firstPost generation duration firstDeadline firstDeadline hfirstLease hfirst
  have hsecondLease : secondPre.lease =
      .active generation duration (firstPre.now + duration) := by
    simp [hsecondPre, hfirstResult.2.2.2.2]
  have hsecondResult := renewal_success_is_due_exact_cas_and_advances
    secondPre secondPost generation duration (firstPre.now + duration)
      (firstPre.now + duration) hsecondLease hsecond
  have hdue := hsecondResult.2.1
  rw [hsecondPre] at hdue
  simpa using hdue

theorem expired_recovery_is_atomic_generation_swap
    (pre post : World Generation) (expected generation : Generation)
    (oldDuration oldDeadline duration deadline : Time)
    (hlease : pre.lease = .active expected oldDuration oldDeadline)
    (h : step? pre
      (.recoverExpired .mutationWriteGate expected generation duration deadline) = some post) :
    oldDeadline ≤ pre.now ∧ fresh pre generation ∧
      post.lease = .active generation duration deadline ∧
      generation ∈ post.usedGenerations := by
  simp [step?, hlease, effectiveExpiry] at h
  rcases h with ⟨hguard, rfl⟩
  exact ⟨hguard.1, hguard.2.2.1, rfl, by simp [installFresh]⟩

theorem expired_recovery_enabled
    (pre : World Generation) (expected generation : Generation)
    (oldDuration oldDeadline duration deadline : Time)
    (hlease : pre.lease = .active expected oldDuration oldDeadline)
    (hexpired : oldDeadline ≤ pre.now) (hduration : duration > 0)
    (hfresh : fresh pre generation) (hdeadline : pre.now < deadline) :
    ∃ post, step? pre
      (.recoverExpired .mutationWriteGate expected generation duration deadline) = some post := by
  refine ⟨installFresh pre generation duration deadline, ?_⟩
  simp [step?, hlease, effectiveExpiry, hexpired, hduration, hfresh, hdeadline]

theorem observer_cannot_recover_expired
    (pre : World Generation) (expected generation : Generation) (duration deadline : Time) :
    step? pre (.recoverExpired .observingReplica expected generation duration deadline) = none := by
  cases hlease : pre.lease <;> simp [step?, hlease]

theorem terminalization_agrees_atomically
    (pre post : World Generation) (generation : Generation) (outcome : Outcome)
    (h : step? pre (.finalize .mutationWriteGate generation outcome) = some post) :
    post.lease = .terminal generation outcome ∧ post.request = outcome.requestState := by
  cases hlease : pre.lease with
  | vacant => simp [step?, hlease] at h
  | active owner duration deadline =>
      simp [step?, hlease] at h
      rcases h with ⟨hguard, rfl⟩
      have hadmit : owner = generation ∧ pre.now < deadline := by
        simpa [admitted, hlease] using hguard.1
      rw [hadmit.1]
      simp [terminalize, commitTerminalEffects]
  | recoverable owner duration deadline => simp [step?, hlease] at h
  | terminal owner oldOutcome => simp [step?, hlease] at h

theorem terminal_state_rejects_second_finalize
    (pre post : World Generation) (generation other : Generation)
    (outcome otherOutcome : Outcome)
    (h : step? pre (.finalize .mutationWriteGate generation outcome) = some post) :
    step? post (.finalize .mutationWriteGate other otherOutcome) = none := by
  have hagreement := terminalization_agrees_atomically pre post generation outcome h
  simp [step?, hagreement.1]

theorem terminal_effects_at_most_once
    (pre post : World Generation) (generation : Generation) (outcome : Outcome)
    (h : step? pre (.finalize .mutationWriteGate generation outcome) = some post) :
    terminalEffectsBounded post := by
  cases hlease : pre.lease with
  | vacant => simp [step?, hlease] at h
  | active owner duration deadline =>
      simp [step?, hlease] at h
      rcases h with ⟨_, rfl⟩
      simp [terminalEffectsBounded, terminalize, commitTerminalEffects]
      cases pre.continuationRequired <;> cases pre.tokenChargeRequired <;> simp_all
  | recoverable owner duration deadline => simp [step?, hlease] at h
  | terminal owner oldOutcome => simp [step?, hlease] at h

theorem drop_relinquishes_matching_owner
    (pre post : World Generation) (generation : Generation)
    (hlive : pre.now < effectiveExpiry pre)
    (h : step? pre (.drop .mutationWriteGate generation) = some post) :
    ∃ duration deadline, post.lease = .recoverable generation duration deadline := by
  cases hlease : pre.lease with
  | vacant => simp [step?, hlease] at h
  | active owner duration deadline =>
      have hnot : ¬ deadline ≤ pre.now := by
        exact Nat.not_le_of_gt (by simpa [effectiveExpiry, hlease] using hlive)
      simp [step?, hlease, hnot] at h
      rcases h with ⟨rfl, rfl⟩
      exact ⟨duration, deadline, rfl⟩
  | recoverable owner duration deadline => simp [step?, hlease] at h
  | terminal owner outcome => simp [step?, hlease] at h

theorem expired_drop_preserves_active_lease
    (pre : World Generation) (owner : Generation) (duration deadline : Time)
    (hlease : pre.lease = .active owner duration deadline)
    (hexpired : deadline ≤ pre.now) :
    step? pre (.drop .mutationWriteGate owner) = some pre := by
  simp [step?, hlease, hexpired]

theorem dropped_recovery_installs_fresh_generation
    (pre post : World Generation) (expected generation : Generation)
    (duration deadline : Time)
    (h : step? pre
      (.recoverDropped .mutationWriteGate expected generation duration deadline) = some post) :
    fresh pre generation ∧ post.lease = .active generation duration deadline ∧
      generation ∈ post.usedGenerations := by
  cases hlease : pre.lease with
  | vacant => simp [step?, hlease] at h
  | active owner oldDuration oldDeadline => simp [step?, hlease] at h
  | recoverable owner oldDuration oldDeadline =>
      simp [step?, hlease] at h
      rcases h with ⟨hguard, rfl⟩
      exact ⟨hguard.2.2.1, rfl, by simp [installFresh]⟩
  | terminal owner outcome => simp [step?, hlease] at h

theorem policy_revocation_is_fresh_atomic
    (pre post : World Generation) (expected generation : Generation) (outcome : Outcome)
    (h : step? pre
      (.policyRevoke .mutationWriteGate expected generation outcome) = some post) :
    fresh pre generation ∧ post.lease = .terminal generation outcome ∧
      post.request = outcome.requestState := by
  cases hlease : pre.lease with
  | vacant => simp [step?, hlease] at h
  | active owner duration deadline =>
      simp [step?, hlease] at h
      rcases h with ⟨hguard, rfl⟩
      exact ⟨hguard.2.1, rfl, rfl⟩
  | recoverable owner duration deadline => simp [step?, hlease] at h
  | terminal owner oldOutcome => simp [step?, hlease] at h

theorem provider_eof_requires_explicit_final (sawExplicitFinal : Bool) :
    providerEofIsFailure sawExplicitFinal = false ↔ sawExplicitFinal = true := by
  cases sawExplicitFinal <;> simp [providerEofIsFailure]

theorem provider_eof_without_final_fails : providerEofIsFailure false = true := rfl

/-- The generation which parked an attempt cannot publish after the park. -/
theorem parked_generation_is_fenced {Generation : Type} [DecidableEq Generation]
    (pre post : World Generation) (generation : Generation)
    (h : step? pre (.parkBackend .mutationWriteGate generation true) = some post) :
    ¬ admitted post .mutationWriteGate generation := by
  simp [step?] at h
  rcases h with ⟨_, rfl⟩
  simp [admitted]

theorem expired_resume_is_parked_and_fenced {Generation : Type} [DecidableEq Generation]
    (pre post : World Generation) (generation : Generation) (deadline : Time)
    (h : step? pre (.reparkExpiredResume .mutationWriteGate generation deadline) = some post) :
    post.request = .waitingForBackend ∧ ¬ admitted post .mutationWriteGate generation := by
  cases hlease : pre.lease with
  | vacant => simp [step?, hlease] at h
  | active owner duration expiry =>
      simp [step?, hlease] at h
      rcases h with ⟨_, rfl⟩
      simp [admitted]
  | recoverable owner duration expiry => simp [step?, hlease] at h
  | terminal owner outcome => simp [step?, hlease] at h

/-- Reclaim uses a generation that has never owned this request. -/
theorem resumed_generation_is_fresh {Generation : Type} [DecidableEq Generation]
    (pre post : World Generation) (generation : Generation) (duration deadline : Time)
    (h : step? pre (.resumeBackend .mutationWriteGate generation duration deadline true) = some post) :
    fresh pre generation := by
  cases hlease : pre.lease with
  | vacant =>
    simp [step?, hlease] at h
    exact h.1.2.2.1
  | active owner duration deadline => simp [step?, hlease] at h
  | recoverable owner duration deadline => simp [step?, hlease] at h
  | terminal owner outcome => simp [step?, hlease] at h

/-- Parked cancellation, expiry or supersession obtains one fresh terminal generation and
commits the same terminal effects as the ordinary completion owner. -/
theorem parked_terminalization_is_fenced_and_single {Generation : Type} [DecidableEq Generation]
    (pre post : World Generation) (generation : Generation) (outcome : Outcome)
    (h : step? pre (.finalizeParked .mutationWriteGate generation outcome) = some post) :
    fresh pre generation ∧ post.lease = .terminal generation outcome ∧
      post.request = outcome.requestState ∧
      (step? post (.finalizeParked .mutationWriteGate generation outcome)).isNone = true := by
  cases hlease : pre.lease with
  | vacant =>
    simp [step?, hlease] at h
    rcases h with ⟨hguard, rfl⟩
    refine ⟨hguard.2.2.1, rfl, rfl, ?_⟩
    simp [step?, recoveryTerminal, terminalize, commitTerminalEffects]
  | active owner duration deadline => simp [step?, hlease] at h
  | recoverable owner duration deadline => simp [step?, hlease] at h
  | terminal owner prior => simp [step?, hlease] at h

/-- A newer latest-only fire settles an earlier parked fire: the parked request
cannot later resume, because its terminal lease admits no `resumeBackend`. -/
theorem parked_request_is_superseded_and_cannot_resume {Generation : Type} [DecidableEq Generation]
    (pre : World Generation) (generation next : Generation) (duration deadline : Time) (wake : Bool)
    (h_request : pre.request = .waitingForBackend) (h_lease : pre.lease = .vacant)
    (h_fresh : fresh pre generation)
    (h_continuation : pre.continuationCount = 0) (h_charge : pre.tokenChargeCount = 0) :
    ∃ post, step? pre (.finalizeParked .mutationWriteGate generation .superseded) = some post ∧
      post.request = .superseded ∧
      step? post (.resumeBackend .mutationWriteGate next duration deadline wake) = none := by
  refine ⟨recoveryTerminal pre generation .superseded, ?_, rfl, ?_⟩
  · simp [step?, h_lease, h_request, h_fresh, h_continuation, h_charge]
  · simp [step?, recoveryTerminal, terminalize, commitTerminalEffects]

theorem retry_wake_is_dispatch_authorization
    (pre : World Generation) (owner generation : Generation) (duration deadline : Time)
    (hlease : pre.lease = .active owner duration deadline) :
    (step? pre (.authorizeProducerDecision .mutationWriteGate generation .dispatch)).isSome =
      retryWakeDispatches (decide (owner = generation)) (decide (pre.request = .processing))
        (decide (pre.now < deadline)) := by
  by_cases ho : owner = generation <;> by_cases hp : pre.request = .processing <;>
    by_cases hd : pre.now < deadline <;>
    simp [step?, hlease, admitted, retryWakeDispatches, ho, hp, hd]

theorem renewalAttemptDisposition_transient_live_retries :
    renewalAttemptDisposition .transientError true = .retrySoon := rfl

theorem renewalAttemptDisposition_expired_revokes (b : Bool) :
    renewalAttemptDisposition .transientError false = .revokeOwner ∧
      renewalAttemptDisposition .lost b = .revokeOwner := by
  cases b <;> exact ⟨rfl, rfl⟩

theorem renewalRetryBackoffMs_pos (duration remaining : Time) (attempt : Nat) :
    1 ≤ renewalRetryBackoffMs duration remaining attempt := by
  unfold renewalRetryBackoffMs
  exact Nat.le_max_left 1 _

theorem renewalRetryBackoffMs_le_cap (duration remaining : Time) (attempt : Nat) :
    renewalRetryBackoffMs duration remaining attempt ≤
      max 1 (min renewalRetryCapMs (max 1 (duration / 16))) := by
  unfold renewalRetryBackoffMs
  apply Nat.max_le.mpr
  refine ⟨Nat.le_max_left _ _, ?_⟩
  exact Nat.le_trans (Nat.min_le_left _ _) (Nat.le_trans (Nat.min_le_right _ _) (Nat.le_max_right _ _))

theorem renewalRetryBackoffMs_lt_remaining (duration remaining : Time) (attempt : Nat)
    (h : 2 ≤ remaining) :
    renewalRetryBackoffMs duration remaining attempt < remaining := by
  dsimp only [Time] at *
  unfold renewalRetryBackoffMs
  apply Nat.lt_of_le_of_lt (Nat.max_le.mpr ⟨Nat.le_max_left 1 (remaining / 2), Nat.min_le_right _ _⟩)
  rw [Nat.max_def]
  split <;> omega

theorem renewalRetryBackoffMs_lt_quarter_lease (duration remaining : Nat) (attempt : Nat)
    (hdur : 64 ≤ duration) :
    renewalRetryBackoffMs duration remaining attempt < duration / 4 := by
  have hle := renewalRetryBackoffMs_le_cap duration remaining attempt
  have hcap : max 1 (min renewalRetryCapMs (max 1 (duration / 16))) ≤ max 1 (duration / 16) := by
    apply Nat.max_le.mpr
    exact ⟨Nat.le_max_left _ _, Nat.min_le_right _ _⟩
  have hlt : max 1 (duration / 16) < duration / 4 := by
    rw [Nat.max_def]
    split <;> omega
  exact Nat.lt_of_le_of_lt (Nat.le_trans hle hcap) hlt

theorem renewalRetryDelayMs_pos (duration remaining : Nat) (attempt jitterSlot : Nat) :
    1 ≤ renewalRetryDelayMs duration remaining attempt jitterSlot := by
  unfold renewalRetryDelayMs
  dsimp only
  have hbase := renewalRetryBackoffMs_pos duration remaining attempt
  by_cases hrem : remaining ≤ 1
  · simp [hrem]
  · simp only [hrem, ↓reduceIte]
    apply Nat.le_min.mpr
    exact ⟨Nat.le_trans hbase (Nat.le_add_right _ _), by omega⟩

theorem renewalRetryDelayMs_lt_remaining (duration remaining : Nat) (attempt jitterSlot : Nat)
    (h : 2 ≤ remaining) :
    renewalRetryDelayMs duration remaining attempt jitterSlot < remaining := by
  unfold renewalRetryDelayMs
  dsimp only
  have hnot : ¬ remaining ≤ 1 := by omega
  simp only [hnot, ↓reduceIte]
  exact Nat.lt_of_le_of_lt (Nat.min_le_right _ _) (by omega)

/-- Expired-lease terminal recovery atomically transitions the request to its
terminal state (`failed` or `interrupted`) with a fresh terminal generation and
neither the expired nor the fresh generation remains admitted on the mutation
write gate. -/
theorem expired_recovery_terminal_releases_active_lease
    (pre post : World Generation) (expected freshGen : Generation) (outcome : Outcome)
    (h : step? pre (.recoverExpiredTerminal .mutationWriteGate expected freshGen outcome) = some post) :
    post.request = outcome.requestState ∧
      post.lease = .terminal freshGen outcome ∧
      (outcome = .failed ∨ outcome = .interrupted) ∧
      ¬ admitted post .mutationWriteGate expected ∧
      ¬ admitted post .mutationWriteGate freshGen := by
  cases hlease : pre.lease with
  | vacant => simp [step?, hlease] at h
  | active owner duration deadline =>
      simp [step?, hlease] at h
      rcases h with ⟨hguard, rfl⟩
      refine ⟨rfl, rfl, hguard.2.2.2.1, ?_, ?_⟩ <;>
        simp [admitted, recoveryTerminal, terminalize, commitTerminalEffects]
  | recoverable owner duration deadline => simp [step?, hlease] at h
  | terminal owner prevOutcome => simp [step?, hlease] at h

end RequestExecutionLease

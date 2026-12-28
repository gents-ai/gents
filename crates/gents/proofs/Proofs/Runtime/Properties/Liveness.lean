import Proofs.Runtime.CrossMachineComposed.State
import Proofs.Session.Request.Properties

open RequestState RequestContext ComposedState

/-- Parking and resuming leave the measure unchanged, so it does not bound
park/resume cycles: `phase_change_decreases_measure` excludes them by
hypothesis. Those cycles are bounded only by the request deadline, which
`park_backend`, `resume_backend` and `begin_resumed` require to be in the
future and which no transition extends. -/
def terminationMeasure (r : RequestContext) : Nat :=
  match r.state with
  | .completed => 0
  | .failed => 0
  | .superseded => 0
  | .dead => 0
  | .interrupted => 0
  | .workspaceBindingPending => r.maxRetries + 5
  | .pending => r.maxRetries + 4
  | .claimed => r.maxRetries + 3
  | .processing | .waitingForBackend | .resumingBackend => (r.maxRetries - r.retryCount) + 2

theorem phase_change_decreases_measure
    {pre post : RequestContext}
    (h_trans : RequestContext.Transition pre post)
    (h_phase_change : pre.state ≠ post.state)
    (h_no_backend_wait : pre.state ≠ .waitingForBackend ∧ pre.state ≠ .resumingBackend ∧
      post.state ≠ .waitingForBackend ∧ post.state ≠ .resumingBackend) :
    terminationMeasure post < terminationMeasure pre := by
  cases h_trans with
  | bind_workspace h_pre _ h_post =>
    rw [h_post]
    simp [terminationMeasure, h_pre]
  | claim h_pre _ _ h_post =>
    rw [h_post]
    simp [terminationMeasure, h_pre]
  | dedup_lose h_pre _ h_post =>
    rw [h_post]
    rcases h_pre with h_pre | h_pre <;>
      simp [terminationMeasure, h_pre]
  | admission_reject h_pre _ h_post =>
    rw [h_post]
    simp [terminationMeasure, h_pre]
  | begin_inference h_pre _ h_post =>
    rw [h_post]
    simp [terminationMeasure, h_pre]
    omega
  | continue_processing h_pre _ h_post =>
    rw [h_post] at h_phase_change
    exact (h_phase_change rfl).elim
  | park_backend _ _ _ _ _ h_post =>
    exact (h_no_backend_wait.2.2.1 (by simp [h_post])).elim
  | resume_backend h_pre _ _ _ _ _ =>
    exact (h_no_backend_wait.1 h_pre).elim
  | begin_resumed h_pre _ _ _ _ =>
    exact (h_no_backend_wait.2.1 h_pre).elim
  | interrupt_resuming h_pre _ _ _ =>
    exact (h_no_backend_wait.2.1 h_pre).elim
  | expire_resuming h_pre _ _ _ _ =>
    exact (h_no_backend_wait.2.1 h_pre).elim
  | interrupt_backend_wait h_pre _ _ _ =>
    exact (h_no_backend_wait.1 h_pre).elim
  | fail_backend_wait_agent_gone h_pre _ _ =>
    exact (h_no_backend_wait.1 h_pre).elim
  | expire_backend_wait h_pre _ _ _ _ =>
    exact (h_no_backend_wait.1 h_pre).elim
  | finish h_pre _ h_post =>
    rw [h_post]
    simp [terminationMeasure, h_pre]
  | fail h_pre _ h_post =>
    rw [h_post]
    simp [terminationMeasure, h_pre]
  | fail_before_stream h_pre _ h_post =>
    rw [h_post]
    simp [terminationMeasure, h_pre]
  | expire h_pre _ _ _ h_post =>
    rw [h_post]
    simp [terminationMeasure, h_pre]
  | interrupt_before_claim h_pre _ _ h_post =>
    rw [h_post]
    rcases h_pre with h_pre | h_pre <;>
      simp [terminationMeasure, h_pre]
  | interrupt_claimed h_pre _ _ h_post =>
    rw [h_post]
    simp [terminationMeasure, h_pre]
  | interrupt_processing h_pre _ _ h_post =>
    rw [h_post]
    simp [terminationMeasure, h_pre]

private theorem failed_is_terminal : isTerminal RequestState.failed :=
  Or.inr (Or.inl rfl)

theorem claimed_eventually_terminal
    {pre : ComposedState}
    (h_claimed : pre.request.state = .claimed)
    (h_coherent : pre.request.coherent) :
    ∃ post : ComposedState, ComposedState.Trace pre post ∧ isTerminal post.request.state := by
  let postRequest : RequestContext := { pre.request with state := .failed, admission := .released }
  let post : ComposedState := { pre with request := postRequest }
  have h_admission : pre.request.admission = .waiting ∨ pre.request.admission = .acquired := by
    exact RequestContext.claimed_coherent_cases h_claimed h_coherent
  have h_req : RequestContext.Transition pre.request postRequest := by
    exact RequestContext.Transition.fail_before_stream h_claimed h_admission rfl
  have h_step : ComposedState.Transition pre post := by
    refine ComposedState.Transition.request_step h_req rfl rfl rfl rfl ?_ ?_
    · intro h_pending
      rw [h_claimed] at h_pending
      simp at h_pending
    ·
      intro h_anti
      simp [post, postRequest] at h_anti
  refine ⟨post, ComposedState.Trace.step h_step ComposedState.Trace.refl, failed_is_terminal⟩

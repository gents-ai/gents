import Proofs.Runtime.CrossMachineComposed.State
import Proofs.Session.Request.Executable

open RequestState RequestContext ProcessState PersistenceState ComposedState

private theorem workspaceBindingPending_not_terminal :
    ¬ isTerminal RequestState.workspaceBindingPending := by
  intro h
  cases h with
  | inl h => cases h
  | inr h =>
    cases h with
    | inl h => cases h
    | inr h =>
      cases h with
      | inl h => cases h
      | inr h =>
        cases h with
        | inl h => cases h
        | inr h => cases h

private theorem pending_not_terminal : ¬ isTerminal RequestState.pending := by
  intro h
  cases h with
  | inl h => cases h
  | inr h =>
    cases h with
    | inl h => cases h
    | inr h =>
      cases h with
      | inl h => cases h
      | inr h =>
        cases h with
        | inl h => cases h
        | inr h => cases h

private theorem claimed_not_terminal : ¬ isTerminal RequestState.claimed := by
  intro h
  cases h with
  | inl h => cases h
  | inr h =>
    cases h with
    | inl h => cases h
    | inr h =>
      cases h with
      | inl h => cases h
      | inr h =>
        cases h with
        | inl h => cases h
        | inr h => cases h

private theorem processing_not_terminal : ¬ isTerminal RequestState.processing := by
  intro h
  cases h with
  | inl h => cases h
  | inr h =>
    cases h with
    | inl h => cases h
    | inr h =>
      cases h with
      | inl h => cases h
      | inr h =>
        cases h with
        | inl h => cases h
        | inr h => cases h

private theorem waiting_backend_not_terminal : ¬ isTerminal RequestState.waitingForBackend := by
  simp [HasTerminal.isTerminal, RequestState.instHasTerminal]

private theorem resuming_backend_not_terminal : ¬ isTerminal RequestState.resumingBackend := by
  simp [HasTerminal.isTerminal, RequestState.instHasTerminal]

theorem terminal_irreversibility
    {pre post : RequestContext}
    (h_terminal : isTerminal pre.state)
    (h_trans : RequestContext.Transition pre post) :
    isTerminal post.state := by
  cases h_trans with
  | bind_workspace h_pre _ _ =>
    rw [h_pre] at h_terminal
    exact (workspaceBindingPending_not_terminal h_terminal).elim
  | claim h_pre _ _ _ =>
    rw [h_pre] at h_terminal
    exact (pending_not_terminal h_terminal).elim
  | dedup_lose h_pre _ _ =>
    rcases h_pre with h_pending | h_workspace
    · rw [h_pending] at h_terminal
      exact (pending_not_terminal h_terminal).elim
    · rw [h_workspace] at h_terminal
      exact (workspaceBindingPending_not_terminal h_terminal).elim
  | admission_reject h_pre _ _ =>
    rw [h_pre] at h_terminal
    exact (pending_not_terminal h_terminal).elim
  | begin_inference h_pre _ _ =>
    rw [h_pre] at h_terminal
    exact (claimed_not_terminal h_terminal).elim
  | continue_processing h_pre _ _ =>
    rw [h_pre] at h_terminal
    exact (processing_not_terminal h_terminal).elim
  | finish h_pre _ _ =>
    rw [h_pre] at h_terminal
    exact (processing_not_terminal h_terminal).elim
  | fail h_pre _ _ =>
    rw [h_pre] at h_terminal
    exact (processing_not_terminal h_terminal).elim
  | fail_before_stream h_pre _ _ =>
    rw [h_pre] at h_terminal
    exact (claimed_not_terminal h_terminal).elim
  | expire h_pre _ _ _ h_post =>
    rw [h_pre] at h_terminal
    exact (pending_not_terminal h_terminal).elim
  | interrupt_before_claim h_pre _ _ _ =>
    rcases h_pre with h_pending | h_workspace
    · rw [h_pending] at h_terminal
      exact (pending_not_terminal h_terminal).elim
    · rw [h_workspace] at h_terminal
      exact (workspaceBindingPending_not_terminal h_terminal).elim
  | interrupt_claimed h_pre _ _ _ =>
    rw [h_pre] at h_terminal
    exact (claimed_not_terminal h_terminal).elim
  | interrupt_processing h_pre _ _ _ =>
    rw [h_pre] at h_terminal
    exact (processing_not_terminal h_terminal).elim
  | park_backend h_pre _ _ _ _ _ => rw [h_pre] at h_terminal; exact (processing_not_terminal h_terminal).elim
  | resume_backend h_pre _ _ _ _ _ => rw [h_pre] at h_terminal; exact (waiting_backend_not_terminal h_terminal).elim
  | begin_resumed h_pre _ _ _ _ => rw [h_pre] at h_terminal; exact (resuming_backend_not_terminal h_terminal).elim
  | interrupt_resuming h_pre _ _ _ => rw [h_pre] at h_terminal; exact (resuming_backend_not_terminal h_terminal).elim
  | expire_resuming h_pre _ _ _ _ => rw [h_pre] at h_terminal; exact (resuming_backend_not_terminal h_terminal).elim
  | interrupt_backend_wait h_pre _ _ _ => rw [h_pre] at h_terminal; exact (waiting_backend_not_terminal h_terminal).elim
  | fail_backend_wait_agent_gone h_pre _ _ => rw [h_pre] at h_terminal; exact (waiting_backend_not_terminal h_terminal).elim
  | expire_backend_wait h_pre _ _ _ _ => rw [h_pre] at h_terminal; exact (waiting_backend_not_terminal h_terminal).elim

theorem continue_processing_is_lifecycle_stutter
    {pre post : RequestContext}
    (h : RequestContext.step? pre .continueProcessing = some post) : post = pre := by
  simp [RequestContext.step?] at h
  exact h.2.symm

theorem completed_not_deadline_expired
    {pre post : RequestContext}
    (h_trans : RequestContext.Transition pre post)
    (h_completed : post.state = .completed) :
    pre.state = .processing := by
  cases h_trans with
  | bind_workspace _ _ h_post =>
    simp [h_post] at h_completed
  | finish h_pre _ h_post =>
    exact h_pre
  | claim _ _ _ h_post =>
    simp [h_post] at h_completed
  | dedup_lose _ _ h_post =>
    simp [h_post] at h_completed
  | admission_reject _ _ h_post =>
    simp [h_post] at h_completed
  | begin_inference _ _ h_post =>
    simp [h_post] at h_completed
  | continue_processing h_pre _ h_post =>
    exact h_pre
  | fail _ _ h_post =>
    simp [h_post] at h_completed
  | fail_before_stream _ _ h_post =>
    simp [h_post] at h_completed
  | expire _ _ _ _ h_post =>
    simp [h_post] at h_completed
  | interrupt_before_claim _ _ _ h_post =>
    simp [h_post] at h_completed
  | interrupt_claimed _ _ _ h_post =>
    simp [h_post] at h_completed
  | interrupt_processing _ _ _ h_post =>
    simp [h_post] at h_completed
  | park_backend _ _ _ _ _ h_post => simp [h_post] at h_completed
  | resume_backend _ _ _ _ _ h_post => simp [h_post] at h_completed
  | begin_resumed _ _ _ _ h_post => simp [h_post] at h_completed
  | interrupt_resuming _ _ _ h_post => simp [h_post] at h_completed
  | expire_resuming _ _ _ _ h_post => simp [h_post] at h_completed
  | interrupt_backend_wait _ _ _ h_post => simp [h_post] at h_completed
  | fail_backend_wait_agent_gone _ _ h_post => simp [h_post] at h_completed
  | expire_backend_wait _ _ _ _ h_post => simp [h_post] at h_completed

theorem recovery_blocks_claims
    {s s' : ComposedState}
    (h_recovering : s.process = .recovering)
    (h_pending : s.request.state = .pending)
    (h_trans : ComposedState.Transition s s') :
    s'.request.state = .pending ∨ isTerminal s'.request.state := by
  cases h_trans with
  | process_step _ h_req_eq _ _ _ =>
    left
    have : s'.request.state = s.request.state := congrArg RequestContext.state h_req_eq
    rw [this]
    exact h_pending
  | request_step _ _ _ _ _ h_guard _ =>
    have h_accepts := h_guard h_pending
    rw [h_recovering] at h_accepts
    exact absurd h_accepts (fun h => h)
  | slot_acquire h_claimed _ _ _ _ _ _ =>
    rw [h_pending] at h_claimed
    rcases h_claimed with h | h <;> cases h
  | clock_advance _ _ h_req_eq _ _ _ _ =>
    left
    have : s'.request.state = s.request.state := by
      simp [h_req_eq]
    rw [this]
    exact h_pending
  | request_interrupt _ h_req_eq _ _ _ _ =>
    left
    have : s'.request.state = s.request.state := by
      simp [h_req_eq]
    rw [this]
    exact h_pending
  | persistence_step _ nextPersistence _ h_req_eq _ _ _ _ =>
    left
    have : s'.request.state = ({ s.request with persistence := nextPersistence }).state := by
      exact congrArg RequestContext.state h_req_eq
    simp at this
    rw [this]
    exact h_pending
  | call_step _ h_req_eq _ _ _ =>
    left
    have : s'.request.state = s.request.state := congrArg RequestContext.state h_req_eq
    rw [this]
    exact h_pending
  | tool_spawn _ _ _ h_req_eq _ _ _ _ _ _ =>
    left
    have : s'.request.state = s.request.state := congrArg RequestContext.state h_req_eq
    rw [this]
    exact h_pending
  | tool_step _ _ _ h_req_eq _ _ _ _ _ =>
    left
    have : s'.request.state = s.request.state := congrArg RequestContext.state h_req_eq
    rw [this]
    exact h_pending

theorem persistence_before_completion
    {pre post : RequestContext}
    (h_trans : RequestContext.Transition pre post)
    (h_completed : post.state = .completed) :
    post.persistence = .committed := by
  cases h_trans with
  | bind_workspace _ _ h_post =>
    simp [h_post] at h_completed
  | finish _ _ h_post =>
    simp [h_post]
  | claim _ _ _ h_post =>
    simp [h_post] at h_completed
  | dedup_lose _ _ h_post =>
    simp [h_post] at h_completed
  | admission_reject _ _ h_post =>
    simp [h_post] at h_completed
  | begin_inference _ _ h_post =>
    simp [h_post] at h_completed
  | continue_processing h_pre _ h_post =>
    simp [h_post, h_pre] at h_completed
  | fail _ _ h_post =>
    simp [h_post] at h_completed
  | fail_before_stream _ _ h_post =>
    simp [h_post] at h_completed
  | expire _ _ _ _ h_post =>
    simp [h_post] at h_completed
  | interrupt_before_claim _ _ _ h_post =>
    simp [h_post] at h_completed
  | interrupt_claimed _ _ _ h_post =>
    simp [h_post] at h_completed
  | interrupt_processing _ _ _ h_post =>
    simp [h_post] at h_completed
  | park_backend _ _ _ _ _ h_post => simp [h_post] at h_completed
  | resume_backend _ _ _ _ _ h_post => simp [h_post] at h_completed
  | begin_resumed _ _ _ _ h_post => simp [h_post] at h_completed
  | interrupt_resuming _ _ _ h_post => simp [h_post] at h_completed
  | expire_resuming _ _ _ _ h_post => simp [h_post] at h_completed
  | interrupt_backend_wait _ _ _ h_post => simp [h_post] at h_completed
  | fail_backend_wait_agent_gone _ _ h_post => simp [h_post] at h_completed
  | expire_backend_wait _ _ _ _ h_post => simp [h_post] at h_completed

theorem deadline_structural_bound
    {pre post : RequestContext}
    (h_trans : RequestContext.Transition pre post)
    (h_completed : post.state = .completed) :
    ¬post.deadlineExceeded ∨ post.persistence = .committed := by
  exact Or.inr (persistence_before_completion h_trans h_completed)

theorem claim_deadline_structural_bound
    {pre post : RequestContext}
    (h_trans : RequestContext.Transition pre post)
    (h_claimed : post.state = .claimed) :
    post.deadline = pre.claimDeadline := by
  cases h_trans with
  | bind_workspace _ _ h_post =>
      simp [h_post] at h_claimed
  | claim _ _ _ h_post =>
      simp [h_post]
  | dedup_lose _ _ h_post =>
      simp [h_post] at h_claimed
  | admission_reject _ _ h_post =>
      simp [h_post] at h_claimed
  | begin_inference _ _ h_post =>
      simp [h_post] at h_claimed
  | continue_processing h_state _ h_post =>
      simp [h_post, h_state] at h_claimed
  | finish _ _ h_post =>
      simp [h_post] at h_claimed
  | fail _ _ h_post =>
      simp [h_post] at h_claimed
  | fail_before_stream _ _ h_post =>
      simp [h_post] at h_claimed
  | expire _ _ _ _ h_post =>
      simp [h_post] at h_claimed
  | interrupt_before_claim _ _ _ h_post =>
      simp [h_post] at h_claimed
  | interrupt_claimed _ _ _ h_post =>
      simp [h_post] at h_claimed
  | interrupt_processing _ _ _ h_post =>
      simp [h_post] at h_claimed
  | park_backend _ _ _ _ _ h_post => simp [h_post] at h_claimed
  | resume_backend _ _ _ _ _ h_post => simp [h_post] at h_claimed
  | begin_resumed _ _ _ _ h_post => simp [h_post] at h_claimed
  | interrupt_resuming _ _ _ h_post => simp [h_post] at h_claimed
  | expire_resuming _ _ _ _ h_post => simp [h_post] at h_claimed
  | interrupt_backend_wait _ _ _ h_post => simp [h_post] at h_claimed
  | fail_backend_wait_agent_gone _ _ h_post => simp [h_post] at h_claimed
  | expire_backend_wait _ _ _ _ h_post => simp [h_post] at h_claimed

theorem interrupt_monotonicity
    {pre post : RequestContext}
    (_h_set : pre.interruptRequestedAt.isSome)
    (h_trans : RequestContext.Transition pre post) :
    post.interruptRequestedAt = pre.interruptRequestedAt := by
  cases h_trans <;> simp_all

theorem valid_until_monotonicity
    {pre post : RequestContext}
    (h_trans : RequestContext.Transition pre post) :
    post.validUntil = pre.validUntil := by
  cases h_trans <;> simp_all

theorem request_deadline_monotonicity
    {pre post : RequestContext}
    (h_trans : RequestContext.Transition pre post) :
    post.requestDeadline = pre.requestDeadline := by
  cases h_trans <;> simp_all [RequestContext.claimDeadline]

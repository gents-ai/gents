import Proofs.Session.Request.Transition

namespace RequestContext

inductive Action where
  | bindWorkspace
  | claim
  | dedupLose
  | admissionReject
  | beginInference
  | continueProcessing
  | parkBackend (closed : Bool)
  | resumeBackend (wake : Bool)
  | beginResumed
  | interruptResuming
  | expireResuming
  | interruptBackendWait
  | expireBackendWait
  | failBackendWaitAgentGone
  | finish
  | fail
  | failBeforeStream
  | expire
  | interruptBeforeClaim
  | interruptClaimed
  | interruptProcessing
  deriving DecidableEq, Repr

def step? (pre : RequestContext) : Action → Option RequestContext
  | .bindWorkspace =>
      if pre.state = .workspaceBindingPending ∧ pre.admission = .released then
        some { pre with state := .pending }
      else
        none
  | .claim =>
      if pre.state = .pending ∧ pre.admission = .released ∧ pre.ttlOpen then
        some { pre with state := .claimed, admission := .waiting, claimTime := pre.currentTime, deadline := pre.claimDeadline }
      else
        none
  | .dedupLose =>
      if (pre.state = .pending ∨ pre.state = .workspaceBindingPending) ∧ pre.admission = .released then
        some { pre with state := .superseded }
      else
        none
  | .admissionReject =>
      if pre.state = .pending ∧ pre.admission = .released then
        some { pre with state := .failed, admission := .released }
      else
        none
  | .beginInference =>
      if pre.state = .claimed ∧ pre.admission = .acquired then
        some { pre with state := .processing, admission := .executing }
      else
        none
  | .continueProcessing =>
      if pre.state = .processing ∧ pre.admission = .executing then
        some pre
      else
        none
  | .parkBackend closed =>
      if pre.state = .processing ∧ pre.admission = .executing ∧ closed = true ∧
          pre.interruptRequestedAt = none ∧ pre.currentTime < pre.deadline then
        some { pre with state := .waitingForBackend, admission := .released,
                        backendAttempts := pre.backendAttempts + 1,
                        backendRetryAt := RequestBackendWake.fallback pre.currentTime pre.deadline pre.backendAttempts }
      else none
  | .resumeBackend wake =>
      if pre.state = .waitingForBackend ∧ pre.admission = .released ∧ (wake = true ∨ pre.backendDue) ∧
          pre.interruptRequestedAt = none ∧ pre.currentTime < pre.deadline then
        some { pre with state := .resumingBackend, admission := .waiting }
      else none
  | .beginResumed =>
      if pre.state = .resumingBackend ∧ pre.admission = .acquired ∧
          pre.interruptRequestedAt = none ∧ pre.currentTime < pre.deadline then
        some { pre with state := .processing, admission := .executing }
      else none
  | .interruptResuming =>
      if pre.state = .resumingBackend ∧ (pre.admission = .waiting ∨ pre.admission = .acquired) ∧
          pre.interruptRequestedAt.isSome then
        some { pre with state := .interrupted, admission := .released }
      else none
  | .expireResuming =>
      if pre.state = .resumingBackend ∧ (pre.admission = .waiting ∨ pre.admission = .acquired) ∧
          pre.interruptRequestedAt = none ∧ pre.deadline ≤ pre.currentTime then
        some { pre with state := .failed, admission := .released }
      else none
  | .interruptBackendWait =>
      if pre.state = .waitingForBackend ∧ pre.admission = .released ∧
          pre.interruptRequestedAt.isSome then
        some { pre with state := .interrupted }
      else none
  | .expireBackendWait =>
      if pre.state = .waitingForBackend ∧ pre.admission = .released ∧
          pre.interruptRequestedAt = none ∧ pre.deadline ≤ pre.currentTime then
        some { pre with state := .failed }
      else none
  | .failBackendWaitAgentGone =>
      if pre.state = .waitingForBackend ∧ pre.admission = .released then
        some { pre with state := .failed }
      else none
  | .finish =>
      if pre.state = .processing ∧ pre.admission = .executing then
        some { pre with state := .completed, admission := .released, persistence := .committed }
      else
        none
  | .fail =>
      if pre.state = .processing ∧ pre.admission = .executing then
        some { pre with state := .failed, admission := .released }
      else
        none
  | .failBeforeStream =>
      if pre.state = .claimed ∧ (pre.admission = .waiting ∨ pre.admission = .acquired) then
        some { pre with state := .failed, admission := .released }
      else
        none
  | .expire =>
      match pre.validUntil with
      | some t =>
          if pre.state = .pending ∧ pre.admission = .released ∧ pre.currentTime > t then
            some { pre with state := .dead, admission := .released }
          else
            none
      | none => none
  | .interruptBeforeClaim =>
      if (pre.state = .pending ∨ pre.state = .workspaceBindingPending) ∧ pre.admission = .released ∧ pre.interruptRequestedAt.isSome then
        some { pre with state := .interrupted, admission := .released }
      else
        none
  | .interruptClaimed =>
      if pre.state = .claimed ∧ (pre.admission = .waiting ∨ pre.admission = .acquired)
         ∧ pre.interruptRequestedAt.isSome then
        some { pre with state := .interrupted, admission := .released }
      else
        none
  | .interruptProcessing =>
      if pre.state = .processing ∧ pre.admission = .executing
         ∧ pre.interruptRequestedAt.isSome then
        some { pre with state := .interrupted, admission := .released }
      else
        none

inductive Trace : RequestContext → RequestContext → Prop where
  | refl {s : RequestContext} : Trace s s
  | step {s₁ s₂ s₃ : RequestContext} :
      Transition s₁ s₂ → Trace s₂ s₃ → Trace s₁ s₃

def replay? : RequestContext → List Action → Option RequestContext
  | s, [] => some s
  | s, action :: rest =>
      match step? s action with
      | some s' => replay? s' rest
      | none => none

theorem step_sound
    {pre post : RequestContext}
    {action : Action}
    (h_step : step? pre action = some post) :
    Transition pre post := by
  cases action with
  | bindWorkspace =>
      simp [step?] at h_step
      rcases h_step with ⟨⟨h_state, h_admission⟩, h_post⟩
      exact Transition.bind_workspace h_state h_admission h_post.symm
  | claim =>
      simp [step?] at h_step
      rcases h_step with ⟨h_claim, h_post⟩
      rcases h_claim with ⟨h_state, h_admission, h_ttl⟩
      exact Transition.claim h_state h_admission h_ttl h_post.symm
  | dedupLose =>
      simp [step?] at h_step
      rcases h_step with ⟨h_claim, h_post⟩
      rcases h_claim with ⟨h_state, h_admission⟩
      exact Transition.dedup_lose h_state h_admission h_post.symm
  | admissionReject =>
      simp [step?] at h_step
      rcases h_step with ⟨h_reject, h_post⟩
      rcases h_reject with ⟨h_state, h_admission⟩
      exact Transition.admission_reject h_state h_admission h_post.symm
  | beginInference =>
      simp [step?] at h_step
      rcases h_step with ⟨h_begin, h_post⟩
      rcases h_begin with ⟨h_state, h_admission⟩
      exact Transition.begin_inference h_state h_admission h_post.symm
  | continueProcessing =>
      simp [step?] at h_step
      rcases h_step with ⟨h_continue, h_post⟩
      rcases h_continue with ⟨h_state, h_admission⟩
      exact Transition.continue_processing h_state h_admission h_post.symm
  | parkBackend closed =>
      simp [step?] at h_step
      rcases h_step with ⟨⟨hs, ha, hc, hi, hd⟩, hp⟩
      exact Transition.park_backend hs ha hc hi hd hp.symm
  | resumeBackend wake =>
      simp [step?] at h_step
      rcases h_step with ⟨⟨hs, ha, hw, hi, hd⟩, hp⟩
      exact Transition.resume_backend hs ha hw hi hd hp.symm
  | beginResumed =>
      simp [step?] at h_step
      rcases h_step with ⟨⟨hs, ha, hi, hd⟩, hp⟩
      exact Transition.begin_resumed hs ha hi hd hp.symm
  | interruptResuming =>
      simp [step?] at h_step
      rcases h_step with ⟨⟨hs, ha, hi⟩, hp⟩
      exact Transition.interrupt_resuming hs ha hi hp.symm
  | expireResuming =>
      simp [step?] at h_step
      rcases h_step with ⟨⟨hs, ha, hi, hd⟩, hp⟩
      exact Transition.expire_resuming hs ha hi hd hp.symm
  | interruptBackendWait =>
      simp [step?] at h_step
      rcases h_step with ⟨⟨hs, ha, hi⟩, hp⟩
      exact Transition.interrupt_backend_wait hs ha hi hp.symm
  | expireBackendWait =>
      simp [step?] at h_step
      rcases h_step with ⟨⟨hs, ha, hi, hd⟩, hp⟩
      exact Transition.expire_backend_wait hs ha hi hd hp.symm
  | failBackendWaitAgentGone =>
      simp [step?] at h_step
      rcases h_step with ⟨⟨hs, ha⟩, hp⟩
      exact Transition.fail_backend_wait_agent_gone hs ha hp.symm
  | finish =>
      simp [step?] at h_step
      rcases h_step with ⟨h_finish, h_post⟩
      rcases h_finish with ⟨h_state, h_admission⟩
      exact Transition.finish h_state h_admission h_post.symm
  | fail =>
      simp [step?] at h_step
      rcases h_step with ⟨h_fail, h_post⟩
      rcases h_fail with ⟨h_state, h_admission⟩
      exact Transition.fail h_state h_admission h_post.symm
  | failBeforeStream =>
      simp [step?] at h_step
      rcases h_step with ⟨h_fail, h_post⟩
      rcases h_fail with ⟨h_state, h_admission⟩
      exact Transition.fail_before_stream h_state h_admission h_post.symm
  | expire =>
      simp only [step?] at h_step
      match h_valid : pre.validUntil with
      | none =>
          rw [h_valid] at h_step
          simp at h_step
      | some t =>
          rw [h_valid] at h_step
          simp at h_step
          rcases h_step with ⟨⟨h_state, h_admission, h_time⟩, h_post⟩
          rw [← h_valid] at h_post
          exact Transition.expire h_state h_admission h_valid h_time h_post.symm
  | interruptBeforeClaim =>
      simp [step?] at h_step
      rcases h_step with ⟨⟨h_state, h_admission, h_int⟩, h_post⟩
      exact Transition.interrupt_before_claim h_state h_admission h_int h_post.symm
  | interruptClaimed =>
      simp [step?] at h_step
      rcases h_step with ⟨⟨h_state, h_admission, h_int⟩, h_post⟩
      exact Transition.interrupt_claimed h_state h_admission h_int h_post.symm
  | interruptProcessing =>
      simp [step?] at h_step
      rcases h_step with ⟨⟨h_state, h_admission, h_int⟩, h_post⟩
      exact Transition.interrupt_processing h_state h_admission h_int h_post.symm

theorem transition_complete
    {pre post : RequestContext}
    (h_trans : Transition pre post) :
    ∃ action : Action, step? pre action = some post := by
  cases h_trans with
  | bind_workspace h_state h_admission h_post =>
      exact ⟨.bindWorkspace, by simp [step?, h_state, h_admission, h_post]⟩
  | claim h_state h_admission h_ttl h_post =>
      exact ⟨.claim, by simp [step?, h_state, h_admission, h_ttl, h_post]⟩
  | dedup_lose h_state h_admission h_post =>
      exact ⟨.dedupLose, by simp [step?, h_state, h_admission, h_post]⟩
  | admission_reject h_state h_admission h_post =>
      exact ⟨.admissionReject, by simp [step?, h_state, h_admission, h_post]⟩
  | begin_inference h_state h_admission h_post =>
      exact ⟨.beginInference, by simp [step?, h_state, h_admission, h_post]⟩
  | continue_processing h_state h_admission h_post =>
      exact ⟨.continueProcessing, by simp [step?, h_state, h_admission, h_post]⟩
  | park_backend hs ha hc hi hd hp =>
      exact ⟨.parkBackend true, by simp [step?, hs, ha, hi, hd, hp]⟩
  | resume_backend hs ha hw hi hd hp =>
      exact ⟨.resumeBackend true, by simp [step?, hs, ha, hi, hd, hp]⟩
  | begin_resumed hs ha hi hd hp =>
      exact ⟨.beginResumed, by simp [step?, hs, ha, hi, hd, hp]⟩
  | interrupt_resuming hs ha hi hp =>
      exact ⟨.interruptResuming, by simp [step?, hs, ha, hi, hp]⟩
  | expire_resuming hs ha hi hd hp =>
      exact ⟨.expireResuming, by simp [step?, hs, ha, hi, hd, hp]⟩
  | interrupt_backend_wait hs ha hi hp =>
      exact ⟨.interruptBackendWait, by simp [step?, hs, ha, hi, hp]⟩
  | expire_backend_wait hs ha hi hd hp =>
      exact ⟨.expireBackendWait, by simp [step?, hs, ha, hi, hd, hp]⟩
  | fail_backend_wait_agent_gone hs ha hp =>
      exact ⟨.failBackendWaitAgentGone, by simp [step?, hs, ha, hp]⟩
  | finish h_state h_admission h_post =>
      exact ⟨.finish, by simp [step?, h_state, h_admission, h_post]⟩
  | fail h_state h_admission h_post =>
      exact ⟨.fail, by simp [step?, h_state, h_admission, h_post]⟩
  | fail_before_stream h_state h_admission h_post =>
      exact ⟨.failBeforeStream, by simp [step?, h_state, h_admission, h_post]⟩
  | expire h_state h_admission h_valid h_time h_post =>
      refine ⟨.expire, ?_⟩
      simp only [step?]
      rw [h_valid]
      simp [h_state, h_admission, h_time, h_post, h_valid]
  | interrupt_before_claim h_state h_admission h_int h_post =>
      exact ⟨.interruptBeforeClaim, by simp [step?, h_state, h_admission, h_int, h_post]⟩
  | interrupt_claimed h_state h_admission h_int h_post =>
      exact ⟨.interruptClaimed, by simp [step?, h_state, h_admission, h_int, h_post]⟩
  | interrupt_processing h_state h_admission h_int h_post =>
      exact ⟨.interruptProcessing, by simp [step?, h_state, h_admission, h_int, h_post]⟩

theorem action_claim_deadline_explicit
    {pre post : RequestContext}
    {t : Time}
    (h_step : step? pre .claim = some post)
    (h_requestDeadline : pre.requestDeadline = some t) :
    post.deadline = t := by
  simp [step?] at h_step
  rcases h_step with ⟨_, h_post⟩
  rw [← h_post]
  simp [claimDeadline, h_requestDeadline]

theorem action_claim_deadline_default
    {pre post : RequestContext}
    (h_step : step? pre .claim = some post)
    (h_requestDeadline : pre.requestDeadline = none) :
    post.deadline = pre.currentTime + 1 := by
  simp [step?] at h_step
  rcases h_step with ⟨_, h_post⟩
  rw [← h_post]
  simp [claimDeadline, h_requestDeadline]

theorem replay_sound
    {pre post : RequestContext}
    {actions : List Action}
    (h_replay : replay? pre actions = some post) :
    Trace pre post := by
  induction actions generalizing pre with
  | nil =>
      simp [replay?] at h_replay
      subst h_replay
      exact Trace.refl
  | cons action rest ih =>
      simp [replay?] at h_replay
      rcases h_step : step? pre action with (_ | next)
      · simp [h_step] at h_replay
      · simp [h_step] at h_replay
        have h_trans : Transition pre next := step_sound h_step
        exact Trace.step h_trans (ih h_replay)

theorem trace_complete
    {pre post : RequestContext}
    (h_trace : Trace pre post) :
    ∃ actions : List Action, replay? pre actions = some post := by
  induction h_trace with
  | refl =>
      exact ⟨[], rfl⟩
  | step h_trans h_trace ih =>
      rcases transition_complete h_trans with ⟨action, h_action⟩
      rcases ih with ⟨actions, h_actions⟩
      refine ⟨action :: actions, ?_⟩
      simp [replay?, h_action, h_actions]

end RequestContext

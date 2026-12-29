import Proofs.Session.ToolExecution.CancelCause
import Proofs.Session.ToolExecution.State

namespace ToolExecution
namespace ToolCallContext

inductive Transition : ToolCallContext → ToolCallContext → Prop where

  | dispatch {pre post : ToolCallContext}
      (h_state : pre.state = .pending)
      (h_post  : post = { pre with state := .running
                                 , startedAt := some pre.currentTime })
      : Transition pre post

  | spawnFailed {pre post : ToolCallContext} (failure : FailureClass)
      (h_state : pre.state = .pending)
      (h_post  : post = { pre with state := .failed
                                 , failureClass := some failure })
      : Transition pre post

  | complete {pre post : ToolCallContext}
      (h_state   : pre.state = .running)
      (h_persist : pre.persistence = .committed)
      (h_post    : post = { pre with state := .completed })
      : Transition pre post

  | fail {pre post : ToolCallContext} (failure : FailureClass)
      (h_state : pre.state = .running)
      (h_post  : post = { pre with state := .failed
                                 , failureClass := some failure })
      : Transition pre post

  | timeout {pre post : ToolCallContext}
      (h_state    : pre.state = .running)
      (h_deadline : pre.deadlineExceeded)
      (h_post     : post = { pre with state := .timedOut })
      : Transition pre post

  /-- A native command (`bash`) whose per-command execution timeout
  (`commandDeadline`) expires before the outer call `deadline` still
  terminalizes as `.timedOut`, preserving any partial output captured before
  the command was terminated. -/
  | commandTimeout {pre post : ToolCallContext}
      (h_state    : pre.state = .running)
      (h_op       : pre.operation = .nativeCommand)
      (h_cmd      : pre.commandDeadlineExceeded)
      (h_post     : post = { pre with state := .timedOut })
      : Transition pre post

  | cancelBeforeDispatch {pre post : ToolCallContext} (cause : CancelCause)
      (h_state : pre.state = .pending)
      (h_post  : post = { pre with state := .cancelled })
      : Transition pre post

  | cancelDuringRun {pre post : ToolCallContext} (cause : CancelCause)
      (h_state : pre.state = .running)
      (h_post  : post = { pre with state := .cancelled })
      : Transition pre post

  | background {pre post : ToolCallContext}
      (h_state : pre.state = .running)
      (h_mode  : pre.awaitMode = .foreground)
      (h_post  : post = { pre with awaitMode := .background })
      : Transition pre post

  /-- A `agent_new`/`agent_message` row or plugin-job row never becomes
  foreground: its result arrives only as a completion notification; the
  foreground wait on another session is removed because it couples the
  caller's turn to another agent's lifetime. -/
  | foreground {pre post : ToolCallContext}
      (h_state : pre.state = .running)
      (h_mode  : pre.awaitMode = .background)
      (h_op    : pre.operation.isDetached = false)
      (h_post  : post = { pre with awaitMode := .foreground })
      : Transition pre post

  | timeAdvance {pre post : ToolCallContext} (t : Time)
      (h_le   : pre.currentTime ≤ t)
      (h_post : post = { pre with currentTime := t })
      : Transition pre post

  | persistenceStep {pre post : ToolCallContext}
      (policy : PersistenceState.FailurePolicy)
      (next : PersistenceState)
      (h_p_step : PersistenceState.Transition policy pre.persistence next)
      (h_post   : post = { pre with persistence := next })
      : Transition pre post

inductive Trace : ToolCallContext → ToolCallContext → Prop where
  | refl {c : ToolCallContext} : Trace c c
  | step {c₁ c₂ c₃ : ToolCallContext} :
      Transition c₁ c₂ → Trace c₂ c₃ → Trace c₁ c₃

theorem plugin_job_row_never_foregrounds {pre post : ToolCallContext}
    (h_op : pre.operation = .pluginJob)
    (h_mode : pre.awaitMode = .background)
    (h_step : Transition pre post) :
    post.awaitMode = .background := by
  cases h_step with
  | foreground h_state h_mode' h_det _ =>
      simp [h_op, ToolOperation.isDetached] at h_det
  | background h_state h_mode' _ =>
      rw [h_mode] at h_mode'
      cases h_mode'
  | _ =>
      simp_all

end ToolCallContext
end ToolExecution

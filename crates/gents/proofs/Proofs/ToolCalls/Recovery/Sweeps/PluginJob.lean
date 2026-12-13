import Proofs.Inference.Recovery.Contract

namespace Recovery

/-- One running plugin-job tool-call row as the periodic sweep sees it.
    `terminalChildren` counts the job's children with a durable terminal,
    `observed` those a step has already received, and `live` the children
    still running. `stepNew` counts the new spawns and messages
    of the step that receives the terminals up to `terminalChildren` (the
    stall rule reads them). `deadlineExpired` holds once `max_wall_secs` has passed;
    `available` fails when the tool, plugin, job block or install record is
    gone, or the engine was not installed by an operator. `stepped` holds
    once a step has committed since the row's adoption: a resumed row is
    adopted with its chain's children observed and none live, and adoption
    kicks its first step, so until that step commits the row has not stalled
    and the sweep re-drives the step instead. `stepInFlight` holds while a
    step of the row runs: its effects are not visible until it commits, so
    the row's other facts may read as stalled meanwhile. The sweep then leaves
    the row to that step, and acts only on the deadline and availability, which
    no step changes.

    Accepted premise: a peer that never replicates a child's terminal leaves
    the job waiting; `max_wall_secs` bounds that wait. -/
structure PluginJobRow where
  running : Bool
  sessionStopped : Bool
  terminalChildren : Nat
  observed : Nat
  live : Nat
  stepNew : Nat
  deadlineExpired : Bool
  available : Bool
  stepped : Bool
  stepInFlight : Bool
  deriving DecidableEq, Repr

/-- No live child, no unobserved terminal and nothing new from the step that
    received them, after a step since adoption (`plugin_job_stalled`). -/
def pluginJobStalled (r : PluginJobRow) : Prop :=
  r.stepped = true ∧ r.live = 0 ∧ r.observed = r.terminalChildren ∧ r.stepNew = 0

instance (r : PluginJobRow) : Decidable (pluginJobStalled r) := by
  unfold pluginJobStalled
  infer_instance

/-- A running job needs normal recovery when its deadline passed or it is no
    longer available, or, with no step in flight, when a child's terminal is
    unobserved, it stalled, or it rests without a live child before its first
    step since adoption. Session stop is joined by the registered sweep below
    and owns a distinct cancellation transition. -/
def pluginJobStale (r : PluginJobRow) : Prop :=
  r.running ∧ (r.deadlineExpired ∨ !r.available ∨ (r.stepInFlight = false ∧
    (r.observed < r.terminalChildren ∨
      (r.live = 0 ∧ r.observed = r.terminalChildren ∧ (r.stepped = false ∨ r.stepNew = 0)))))

instance (r : PluginJobRow) : Decidable (pluginJobStale r) := by
  unfold pluginJobStale
  infer_instance

/-- A job past its deadline, unavailable or stalled is killed and fails
    closed; otherwise one step receives its unobserved terminals, or is the
    first step since adoption. -/
def pluginJobRecover (r : PluginJobRow) : PluginJobRow :=
  if pluginJobStale r then
    if r.deadlineExpired ∨ !r.available ∨ pluginJobStalled r
    then { r with running := false }
    else { r with observed := r.terminalChildren, stepped := true }
  else r

theorem pluginJobRow_stale_recover_changes (row : PluginJobRow)
    (h : pluginJobStale row) : pluginJobRecover row ≠ row := by
  have h_stale := h
  obtain ⟨h_running, h_reason⟩ := h
  unfold pluginJobRecover
  rw [if_pos h_stale]
  split
  · intro h_eq
    have h_field := congrArg PluginJobRow.running h_eq
    simp [h_running] at h_field
  · rename_i h_continue
    intro h_eq
    have h_observed := congrArg PluginJobRow.observed h_eq
    have h_stepped := congrArg PluginJobRow.stepped h_eq
    simp at h_observed h_stepped
    rcases h_reason with h_deadline | h_unavailable | ⟨-, h_lt | ⟨h_live, h_obs, h_quiet⟩⟩
    · exact (h_continue (Or.inl h_deadline)).elim
    · exact (h_continue (Or.inr (Or.inl h_unavailable))).elim
    · omega
    · rcases h_quiet with h_unstepped | h_none
      · simp [h_unstepped] at h_stepped
      · exact (h_continue (Or.inr (Or.inr ⟨h_stepped, h_live, h_obs, h_none⟩))).elim

/-- A running job that stepped since adoption, with no step in flight, no
    live child, no unobserved terminal and nothing new from its last step,
    fails closed (`plugin_job_stalled`). -/
theorem pluginJobRow_stalled_recover_not_running (row : PluginJobRow)
    (h_running : row.running = true) (h_idle : row.stepInFlight = false)
    (h_stalled : pluginJobStalled row) :
    (pluginJobRecover row).running = false := by
  obtain ⟨h_stepped, h_live, h_obs, h_none⟩ := h_stalled
  have h_stale : pluginJobStale row :=
    ⟨h_running, Or.inr (Or.inr ⟨h_idle, Or.inr ⟨h_live, h_obs, Or.inr h_none⟩⟩)⟩
  unfold pluginJobRecover
  rw [if_pos h_stale, if_pos (Or.inr (Or.inr ⟨h_stepped, h_live, h_obs, h_none⟩))]

/-- A row with no live child and every terminal observed that has not
    stepped since adoption (a freshly resumed row) is not killed: the tick
    runs its first step, and only that step's output can stall it. -/
theorem pluginJobRow_unstepped_row_steps (row : PluginJobRow)
    (h_running : row.running = true) (h_deadline : row.deadlineExpired = false)
    (h_available : row.available = true) (h_idle : row.stepInFlight = false)
    (h_live : row.live = 0) (h_obs : row.observed = row.terminalChildren)
    (h_unstepped : row.stepped = false) :
    (pluginJobRecover row).running = true ∧ (pluginJobRecover row).stepped = true := by
  have h_stale : pluginJobStale row :=
    ⟨h_running, Or.inr (Or.inr ⟨h_idle, Or.inr ⟨h_live, h_obs, Or.inl h_unstepped⟩⟩)⟩
  unfold pluginJobRecover
  rw [if_pos h_stale, if_neg]
  · exact ⟨h_running, rfl⟩
  · intro h_kill
    rcases h_kill with h_dl | h_av | ⟨h_st, -⟩
    · simp [h_deadline] at h_dl
    · simp [h_available] at h_av
    · simp [h_unstepped] at h_st

/-- A row recover leaves running was neither past its deadline, unavailable
    nor stalled, and has now received its terminals in a step. It is stale
    again only when that step left it stalled. -/
theorem pluginJobRow_recover_not_stale_same_reason (row : PluginJobRow)
    (h : pluginJobStale row) (h_running : (pluginJobRecover row).running = true) :
    ¬ (pluginJobRecover row).observed < (pluginJobRecover row).terminalChildren ∧
      (pluginJobRecover row).deadlineExpired = false ∧
      (pluginJobRecover row).available = true ∧
      (pluginJobRecover row).stepped = true := by
  unfold pluginJobRecover at h_running ⊢
  rw [if_pos h] at h_running ⊢
  split at h_running
  · simp at h_running
  · rename_i h_continue
    rw [if_neg h_continue]
    refine ⟨Nat.lt_irrefl _, ?_, ?_, rfl⟩
    · show row.deadlineExpired = false
      cases h_deadline : row.deadlineExpired
      · rfl
      · exact (h_continue (Or.inl h_deadline)).elim
    · show row.available = true
      cases h_available : row.available
      · exact (h_continue (Or.inr (Or.inl (by rw [h_available]; rfl)))).elim
      · rfl

/-- A row that needs no recovery is left untouched. -/
theorem pluginJobRow_not_stale_unchanged (row : PluginJobRow)
    (h : ¬ pluginJobStale row) : pluginJobRecover row = row := by
  unfold pluginJobRecover
  rw [if_neg h]

/-- While a step of the row is in flight the sweep kills it only past its
    deadline or when it is no longer available; a row that merely reads as
    stalled is left to that step, which commits its effects or is re-driven. -/
theorem pluginJobRow_in_flight_left_to_its_step (row : PluginJobRow)
    (h_in_flight : row.stepInFlight = true) (h_deadline : row.deadlineExpired = false)
    (h_available : row.available = true) : pluginJobRecover row = row := by
  apply pluginJobRow_not_stale_unchanged
  rintro ⟨-, h_dl | h_av | ⟨h_idle, -⟩⟩
  · simp [h_deadline] at h_dl
  · simp [h_available] at h_av
  · simp [h_in_flight] at h_idle

/-- A sweep tick re-drives one step and then applies the stall rule to its
    output, so it leaves no row stale. -/
theorem pluginJobRow_tick_not_stale (row : PluginJobRow) (h : pluginJobStale row) :
    ¬ pluginJobStale (pluginJobRecover (pluginJobRecover row)) := by
  by_cases h_again : pluginJobStale (pluginJobRecover row)
  · have h_next := h_again
    obtain ⟨h_running, h_reason⟩ := h_next
    obtain ⟨h_observed, h_deadline, h_available, h_stepped⟩ :=
      pluginJobRow_recover_not_stale_same_reason row h h_running
    obtain ⟨h_idle, h_stalled⟩ : (pluginJobRecover row).stepInFlight = false ∧
        pluginJobStalled (pluginJobRecover row) := by
      rcases h_reason with h_dl | h_av | ⟨h_idle, h_lt | ⟨h_live, h_obs, h_quiet⟩⟩
      · simp [h_deadline] at h_dl
      · simp [h_available] at h_av
      · exact absurd h_lt h_observed
      · rcases h_quiet with h_unstepped | h_none
        · simp [h_stepped] at h_unstepped
        · exact ⟨h_idle, h_stepped, h_live, h_obs, h_none⟩
    intro h_stale
    obtain ⟨h_run, -⟩ := h_stale
    rw [pluginJobRow_stalled_recover_not_running _ h_running h_idle h_stalled] at h_run
    simp at h_run
  · rw [pluginJobRow_not_stale_unchanged _ h_again]
    exact h_again

/-- A tick whose re-driven step emits a new spawn or message
    leaves the job running, even when no child is live. -/
theorem pluginJobRow_tick_keeps_job_with_new_effects (row : PluginJobRow)
    (h_running : row.running = true) (h_unobserved : row.observed < row.terminalChildren)
    (h_deadline : row.deadlineExpired = false) (h_available : row.available = true)
    (h_idle : row.stepInFlight = false) (h_new : 0 < row.stepNew) :
    (pluginJobRecover (pluginJobRecover row)).running = true := by
  have h_stale : pluginJobStale row := ⟨h_running, Or.inr (Or.inr ⟨h_idle, Or.inl h_unobserved⟩)⟩
  have h_first : pluginJobRecover row =
      { row with observed := row.terminalChildren, stepped := true } := by
    unfold pluginJobRecover
    rw [if_pos h_stale, if_neg]
    intro h_kill
    rcases h_kill with h_dl | h_av | ⟨-, -, h_obs, -⟩
    · simp [h_deadline] at h_dl
    · simp [h_available] at h_av
    · omega
  have h_not_stale : ¬ pluginJobStale (pluginJobRecover row) := by
    rw [h_first]
    rintro ⟨-, h_reason⟩
    rcases h_reason with h_dl | h_av | ⟨-, h_lt | ⟨-, -, h_quiet⟩⟩
    · simp [h_deadline] at h_dl
    · simp [h_available] at h_av
    · exact Nat.lt_irrefl _ h_lt
    · rcases h_quiet with h_unstepped | h_none
      · simp at h_unstepped
      · simp at h_none; omega
  rw [pluginJobRow_not_stale_unchanged _ h_not_stale, h_first]
  exact h_running

/-- A stale observer may invoke the guest only while its physical job row is
    still running and its exact caller session is open. -/
def pluginJobStepInvocationAllowed (rowRunning sessionStopped : Bool) : Bool :=
  rowRunning && !sessionStopped

/-- At a fixed progress revision, the child terminals delivered in the step
    input must still be current. Admission acknowledges every terminal it
    reads, so a child finishing while the guest runs requires a fresh step. -/
def pluginJobStepCommitAllowed (sessionStopped : Bool) (delivered current : Nat) : Bool :=
  pluginJobStepInvocationAllowed true sessionStopped && decide (delivered = current)

theorem stopped_session_cannot_commit_step (delivered current : Nat) :
    pluginJobStepCommitAllowed true delivered current = false := rfl

theorem open_session_can_commit_step (n : Nat) :
    pluginJobStepCommitAllowed false n n = true := by
  simp [pluginJobStepCommitAllowed, pluginJobStepInvocationAllowed]

theorem unseen_terminal_prevents_step_commit (stopped : Bool) (delivered current : Nat)
    (h : delivered < current) : pluginJobStepCommitAllowed stopped delivered current = false := by
  simp [pluginJobStepCommitAllowed, Nat.ne_of_lt h]

theorem terminal_job_does_not_invoke_guest :
    pluginJobStepInvocationAllowed false false = false := rfl

theorem stopped_job_does_not_invoke_guest :
    pluginJobStepInvocationAllowed true true = false := rfl

/-- A tick re-drives one step, then
    the stall rule fails the job closed when that step left it stalled. -/
def pluginJobStoppedSessionStale (r : PluginJobRow) : Prop :=
  r.running = true ∧ r.sessionStopped = true

instance (r : PluginJobRow) : Decidable (pluginJobStoppedSessionStale r) := by
  unfold pluginJobStoppedSessionStale
  infer_instance

@[simp] theorem pluginJobRecover_sessionStopped (row : PluginJobRow) :
    (pluginJobRecover row).sessionStopped = row.sessionStopped := by
  unfold pluginJobRecover
  split
  · split <;> rfl
  · rfl

def pluginJobRecoveryTick (r : PluginJobRow) : PluginJobRow :=
  if pluginJobStoppedSessionStale r then { r with running := false }
  else pluginJobRecover (pluginJobRecover r)

theorem pluginJobRecoveryTick_not_stale (row : PluginJobRow)
    (h : pluginJobStale row ∨ pluginJobStoppedSessionStale row) :
    ¬ (pluginJobStale (pluginJobRecoveryTick row) ∨
      pluginJobStoppedSessionStale (pluginJobRecoveryTick row)) := by
  by_cases h_stopped : pluginJobStoppedSessionStale row
  · rw [pluginJobRecoveryTick, if_pos h_stopped]
    simp [pluginJobStoppedSessionStale, pluginJobStale]
  · have h_stale : pluginJobStale row := by
      rcases h with h_old | h_stopped_row
      · exact h_old
      · exact (h_stopped h_stopped_row).elim
    have h_session_open : row.sessionStopped = false := by
      cases h_session : row.sessionStopped
      · rfl
      · exact (h_stopped ⟨h_stale.1, h_session⟩).elim
    rw [pluginJobRecoveryTick, if_neg h_stopped, not_or]
    constructor
    · exact pluginJobRow_tick_not_stale row h_stale
    · simp [pluginJobStoppedSessionStale, h_session_open]

def pluginJobRecoverySweep : RecoverySweep :=
  { Row := PluginJobRow
  , collection := .agentToolCall
  , sweepId := "tool_call_lifecycle_recover_plugin_job_rows"
  , rustFunction := "plugin_job::recovery::redrive_running_jobs"
  , cadence := .periodic
  , implementationStatus := .implemented
  , stale := fun row => pluginJobStale row ∨ pluginJobStoppedSessionStale row
  , recover := pluginJobRecoveryTick
  , terminal := fun row => ¬ (pluginJobStale row ∨ pluginJobStoppedSessionStale row)
  , measure := fun row => if pluginJobStale row ∨ pluginJobStoppedSessionStale row then 1 else 0
  , h_stale_positive := by
      intro row h
      simp [h]
  , h_recover_terminal := pluginJobRecoveryTick_not_stale
  , h_recover_zero := by
      intro row h
      simp [pluginJobRecoveryTick_not_stale row h]
  }

end Recovery

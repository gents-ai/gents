import Proofs.Inference.InferenceCall.State
import Proofs.Inference.InferenceCall.ProviderLimit

/-!
Write guards at the persisted inference-call database boundary. Failure and
completion require running; cancellation also permits queued. Terminal outcome,
stamp and provider-limit verdict form one first-winner projection: the verdict
lands in the write that installs the failure, and only a failure carries one.
Usage is an independently observed provider ledger value; updating it does not
itself charge an aggregate budget.
-/
namespace InferenceCall.Persistence

/-- Wire-level HTTP/SSE diagnostics observed on a provider response and
persisted on terminalization so empty or truncated completions retain wire
evidence. -/
structure WireDiagnostics where
  httpStatus : Option Nat := none
  bytesReceived : Option Nat := none
  lastSseEvent : Option String := none
  finishReason : Option String := none
  deriving DecidableEq, Repr

structure Row (Usage : Type) where
  call : InferenceCall
  terminalStamp : Option Nat
  usage : Option Usage
  providerLimit : Option ProviderLimit.Recorded := none
  wire : WireDiagnostics := {}

variable {Usage : Type}

/-- The persisted state from which a call may start running. -/
def mayStart (current : InferenceCallState) : Bool :=
  current == .queued

def start (current : Row Usage) : Row Usage :=
  if mayStart current.call.state then
    { current with call := { current.call with state := .running } }
  else current

def terminalWriteAllowed (current target : InferenceCallState) : Prop :=
  (current = .queued ∨ current = .running) ∧
    isTerminal target ∧ ((target = .completed ∨ target = .failed) → current = .running)

instance (current target : InferenceCallState) :
    Decidable (terminalWriteAllowed current target) := by
  unfold terminalWriteAllowed
  infer_instance

/-- Whether a terminal write of `target` may replace the persisted `current`
state: the first-winner guard every terminal write applies. -/
def mayInstallTerminal (current target : InferenceCallState) : Bool :=
  decide (terminalWriteAllowed current target)

def terminalize (current : Row Usage) (target : InferenceCallState) (stamp : Nat)
    (limit : Option ProviderLimit.Recorded) (wire : WireDiagnostics := {}) : Row Usage :=
  if terminalWriteAllowed current.call.state target then
    { current with call := { current.call with state := target }, terminalStamp := some stamp,
                   providerLimit := if target = .failed then limit else none,
                   wire := wire }
  else current

def observeUsage (current : Row Usage) (observed : Usage) : Row Usage :=
  { current with usage := some observed }

theorem start_requires_current_queued (current : Row Usage)
    (h_not_queued : current.call.state ≠ .queued) : start current = current := by
  simp [start, mayStart, h_not_queued]

theorem terminal_write_requires_current_live (current : Row Usage)
    (h_terminal : isTerminal current.call.state) (target : InferenceCallState) :
    ¬ terminalWriteAllowed current.call.state target := by
  cases h_state : current.call.state <;>
    simp [h_state, HasTerminal.isTerminal, InferenceCallState.instHasTerminal,
      terminalWriteAllowed] at h_terminal ⊢

theorem terminal_winner_preserves_outcome_and_stamp (current : Row Usage)
    (h_terminal : isTerminal current.call.state) (target : InferenceCallState) (stamp : Nat)
    (limit : Option ProviderLimit.Recorded) :
    terminalize current target stamp limit = current := by
  simp [terminalize, terminal_write_requires_current_live current h_terminal target]

/-- The verdict is installed by the write that installs the failure, so a
reader never sees a failed row without the verdict its writer decided. -/
theorem failure_installs_its_verdict (current : Row Usage) (stamp : Nat)
    (limit : Option ProviderLimit.Recorded)
    (h_allowed : terminalWriteAllowed current.call.state .failed) :
    (terminalize current .failed stamp limit).call.state = .failed ∧
      (terminalize current .failed stamp limit).terminalStamp = some stamp ∧
      (terminalize current .failed stamp limit).providerLimit = limit := by
  simp [terminalize, h_allowed]

theorem only_a_failure_records_a_verdict (current : Row Usage) (target : InferenceCallState)
    (stamp : Nat) (limit : Option ProviderLimit.Recorded) (h_target : target ≠ .failed)
    (h_allowed : terminalWriteAllowed current.call.state target) :
    (terminalize current target stamp limit).providerLimit = none := by
  simp [terminalize, h_allowed, h_target]

theorem recovery_winner_cannot_be_reopened (current : Row Usage)
    (h_terminal : isTerminal current.call.state) : start current = current := by
  apply start_requires_current_queued
  intro h_queued
  simp [h_queued, HasTerminal.isTerminal, InferenceCallState.instHasTerminal] at h_terminal

theorem late_usage_preserves_terminal_projection (current : Row Usage) (observed : Usage) :
    (observeUsage current observed).call = current.call ∧
    (observeUsage current observed).terminalStamp = current.terminalStamp ∧
    (observeUsage current observed).providerLimit = current.providerLimit ∧
    (observeUsage current observed).wire = current.wire := by
  exact ⟨rfl, rfl, rfl, rfl⟩

theorem terminalize_installs_wire_diagnostics (current : Row Usage) (target : InferenceCallState)
    (stamp : Nat) (limit : Option ProviderLimit.Recorded) (wire : WireDiagnostics)
    (h_allowed : terminalWriteAllowed current.call.state target) :
    (terminalize current target stamp limit wire).wire = wire := by
  simp [terminalize, h_allowed]

theorem late_usage_is_recorded (current : Row Usage) (observed : Usage) :
    (observeUsage current observed).usage = some observed := rfl

end InferenceCall.Persistence

import Proofs.Shared.Basic
import Proofs.Session.Request.BackendWake
import Proofs.Store.Persistence
import Proofs.Inference.Scheduling
import Proofs.Session.ToolExecution.State

/-- Wire-boundary required signed purpose; an audit request never becomes ordinary session work by omission. -/
inductive RequestPurpose where
  | normal
  | titleAudit
  | accessReview
  /-- A short summary of where a session stands after a completed turn; audit-only like a title. -/
  | recap
  deriving DecidableEq, Repr

namespace RequestPurpose

def toWire : RequestPurpose → String
  | .normal => "normal"
  | .titleAudit => "title-audit"
  | .accessReview => "access-review"
  | .recap => "recap"

def fromWire? : String → Option RequestPurpose
  | "normal" => some .normal
  | "title-audit" => some .titleAudit
  | "access-review" => some .accessReview
  | "recap" => some .recap
  | _ => none

theorem fromWire_toWire (purpose : RequestPurpose) :
    fromWire? purpose.toWire = some purpose := by
  cases purpose <;> rfl

theorem missing_purpose_is_not_normal : fromWire? "" = none := by rfl

def isAuxiliary : RequestPurpose → Bool
  | .normal => false
  | .titleAudit | .accessReview | .recap => true

end RequestPurpose

inductive RequestState where
  | workspaceBindingPending
  | pending
  | claimed
  | processing
  /-- Work parked after an availability failure; the request retains its
  original deadline and does not hold an execution slot. -/
  | waitingForBackend
  /-- A previously started request reacquiring its execution slot. -/
  | resumingBackend
  | completed
  | failed
  | superseded
  | dead
  | interrupted
  deriving DecidableEq, Repr

namespace RequestState

def toDefraDB : RequestState → String
  | .workspaceBindingPending => "workspaceBindingPending"
  | .pending => "pending"
  | .claimed => "claimed"
  | .processing => "processing"
  | .waitingForBackend => "waitingForBackend"
  | .resumingBackend => "resumingBackend"
  | .completed => "completed"
  | .failed => "failed"
  | .superseded => "superseded"
  | .dead => "dead"
  | .interrupted => "interrupted"

def fromDefraDB? : String → Option RequestState
  | "workspaceBindingPending" => some .workspaceBindingPending
  | "pending" => some .pending
  | "claimed" => some .claimed
  | "processing" => some .processing
  | "waitingForBackend" => some .waitingForBackend
  | "resumingBackend" => some .resumingBackend
  | "completed" => some .completed
  | "failed" => some .failed
  | "superseded" => some .superseded
  | "dead" => some .dead
  | "interrupted" => some .interrupted
  | _ => none

theorem fromDefraDB_toDefraDB (s : RequestState) :
    fromDefraDB? s.toDefraDB = some s := by
  cases s <;> rfl

instance : HasTerminal RequestState where
  isTerminal s :=
    s = .completed ∨ s = .failed ∨ s = .superseded ∨ s = .dead ∨ s = .interrupted
  isTerminal_dec s :=
    match s with
    | .completed => isTrue (Or.inl rfl)
    | .failed => isTrue (Or.inr (Or.inl rfl))
    | .superseded => isTrue (Or.inr (Or.inr (Or.inl rfl)))
    | .dead => isTrue (Or.inr (Or.inr (Or.inr (Or.inl rfl))))
    | .interrupted => isTrue (Or.inr (Or.inr (Or.inr (Or.inr rfl))))
    | .workspaceBindingPending => isFalse (by intro h; cases h with
        | inl h => exact absurd h (by decide)
        | inr h => cases h with
          | inl h => exact absurd h (by decide)
          | inr h => cases h with
            | inl h => exact absurd h (by decide)
            | inr h => cases h with
              | inl h => exact absurd h (by decide)
              | inr h => exact absurd h (by decide))
    | .pending => isFalse (by intro h; cases h with
        | inl h => exact absurd h (by decide)
        | inr h => cases h with
          | inl h => exact absurd h (by decide)
          | inr h => cases h with
            | inl h => exact absurd h (by decide)
            | inr h => cases h with
              | inl h => exact absurd h (by decide)
              | inr h => exact absurd h (by decide))
    | .claimed => isFalse (by intro h; cases h with
        | inl h => exact absurd h (by decide)
        | inr h => cases h with
          | inl h => exact absurd h (by decide)
          | inr h => cases h with
            | inl h => exact absurd h (by decide)
            | inr h => cases h with
              | inl h => exact absurd h (by decide)
              | inr h => exact absurd h (by decide))
    | .processing => isFalse (by intro h; cases h with
        | inl h => exact absurd h (by decide)
        | inr h => cases h with
          | inl h => exact absurd h (by decide)
          | inr h => cases h with
            | inl h => exact absurd h (by decide)
            | inr h => cases h with
              | inl h => exact absurd h (by decide)
              | inr h => exact absurd h (by decide))
    | .waitingForBackend => isFalse (by intro h; cases h with
        | inl h => exact absurd h (by decide)
        | inr h => cases h with
          | inl h => exact absurd h (by decide)
          | inr h => cases h with
            | inl h => exact absurd h (by decide)
            | inr h => cases h with
              | inl h => exact absurd h (by decide)
              | inr h => exact absurd h (by decide))
    | .resumingBackend => isFalse (by intro h; cases h with
        | inl h => exact absurd h (by decide)
        | inr h => cases h with
          | inl h => exact absurd h (by decide)
          | inr h => cases h with
            | inl h => exact absurd h (by decide)
            | inr h => cases h with
              | inl h => exact absurd h (by decide)
              | inr h => exact absurd h (by decide))

end RequestState

structure RequestContext where
  state        : RequestState
  origin       : ExecutionOrigin
  backend      : BackendId
  admission    : AdmissionState
  deadline     : Time
  requestDeadline : Option Time := none
  claimTime    : Time
  currentTime  : Time
  retryCount   : Nat
  /-- The successor budget the first claim pins (`Request.PinnedRetryBudget.claimPin`). -/
  maxRetries   : Nat
  messageSeq   : Nat
  persistence  : PersistenceState
  interruptRequestedAt : Option Time := none
  validUntil           : Option Time := none
  requestHop                : Nat := 0
  causedByParentRequestId      : Option RequestId := none
  causedByParentToolCallId     : Option ToolExecution.ToolCallId := none
  /-- Availability attempts are independent of the goal and request retry budget. -/
  backendAttempts : Nat := 0
  backendRetryAt : Option Time := none
  deriving Repr

namespace RequestContext

def backendDue (r : RequestContext) : Prop :=
  match r.backendRetryAt with
  | none => False
  | some wake => wake ≤ r.currentTime

instance (r : RequestContext) : Decidable r.backendDue := by
  unfold backendDue
  cases r.backendRetryAt <;> infer_instance

def coherentStateAdmission : RequestState → AdmissionState → Prop
  | .workspaceBindingPending, a => a = .released
  | .pending, a => a = .released
  | .claimed, a => a = .waiting ∨ a = .acquired
  | .processing, a => a = .executing
  | .waitingForBackend, a => a = .released
  | .resumingBackend, a => a = .waiting ∨ a = .acquired
  | .completed, a => a = .released
  | .failed, a => a = .released
  | .superseded, a => a = .released
  | .dead, a => a = .released
  | .interrupted, a => a = .released

instance (s : RequestState) (a : AdmissionState) : Decidable (coherentStateAdmission s a) := by
  cases s <;> unfold coherentStateAdmission <;> infer_instance

def coherent (r : RequestContext) : Prop :=
  coherentStateAdmission r.state r.admission

instance (r : RequestContext) : Decidable r.coherent := by
  unfold coherent
  infer_instance

def deadlineExceeded (r : RequestContext) : Prop :=
  r.currentTime > r.deadline

instance (r : RequestContext) : Decidable r.deadlineExceeded :=
  Nat.decLt r.deadline r.currentTime

def claimDeadline (r : RequestContext) : Time :=
  r.requestDeadline.getD (r.currentTime + 1)

def ttlOpen (r : RequestContext) : Prop :=
  match r.validUntil with
  | none => True
  | some t => r.currentTime ≤ t

instance (r : RequestContext) : Decidable r.ttlOpen := by
  unfold ttlOpen
  cases r.validUntil <;> infer_instance

def retriesExhausted (r : RequestContext) : Prop :=
  r.retryCount ≥ r.maxRetries

instance (r : RequestContext) : Decidable r.retriesExhausted :=
  Nat.decLe r.maxRetries r.retryCount

def releaseToTerminal (r : RequestContext) (terminal : RequestState) : RequestContext :=
  match terminal with
  | .completed => { r with state := .completed, admission := .released, persistence := .committed }
  | .failed => { r with state := .failed, admission := .released }
  | .superseded => { r with state := .superseded, admission := .released }
  | .dead => { r with state := .dead, admission := .released }
  | .interrupted => { r with state := .interrupted, admission := .released }
  | .workspaceBindingPending => { r with admission := .released }
  | .pending => { r with admission := .released }
  | .claimed => { r with admission := .released }
  | .processing => { r with admission := .released }
  | .waitingForBackend => { r with admission := .released }
  | .resumingBackend => { r with admission := .released }

theorem releaseToTerminal_state
    {r : RequestContext} {terminal : RequestState}
    (h_terminal : isTerminal terminal) :
    (releaseToTerminal r terminal).state = terminal := by
  cases h_terminal with
  | inl h => simp [releaseToTerminal, h]
  | inr h =>
    cases h with
    | inl h => simp [releaseToTerminal, h]
    | inr h =>
      cases h with
      | inl h => simp [releaseToTerminal, h]
      | inr h =>
        cases h with
        | inl h => simp [releaseToTerminal, h]
        | inr h => simp [releaseToTerminal, h]

theorem releaseToTerminal_released
    (r : RequestContext) (terminal : RequestState) :
    (releaseToTerminal r terminal).admission = .released := by
  cases terminal <;> simp [releaseToTerminal]

theorem releaseToTerminal_backend
    (r : RequestContext) (terminal : RequestState) :
    (releaseToTerminal r terminal).backend = r.backend := by
  cases terminal <;> simp [releaseToTerminal]

end RequestContext

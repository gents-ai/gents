import Proofs.Inference.InferenceCall.SlotAccounting

namespace InferenceCall
namespace ControllerBookkeeping

inductive AdmissionPhase where
  | enteredAcquire
  | queuedUnpersisted
  | queuedWaiting
  | permitIssued
  | admitted
  | rejected
  | released
  deriving DecidableEq, Repr

namespace AdmissionPhase

def isTerminalPhase : AdmissionPhase → Prop
  | .rejected => True
  | .released => True
  | _ => False

instance : DecidablePred isTerminalPhase := by
  intro p
  cases p <;> simp [isTerminalPhase] <;> infer_instance

def waiterContribution : AdmissionPhase → Nat
  | .queuedUnpersisted => 1
  | .queuedWaiting => 1
  | _ => 0

def permitContribution : AdmissionPhase → Nat
  | .permitIssued => 1
  | .admitted => 1
  | _ => 0

end AdmissionPhase

open AdmissionPhase

inductive Action where
  | rejectClosed
  | tryAcquireIssued
  | enterQueue
  | rejectQueueFull
  | persistQueuedOk
  | persistQueuedErr
  | queueAcquireIssued
  | queueRejectClosed
  | admit
  | rejectRunningPersistErr
  | release
  deriving DecidableEq, Repr

def step? : AdmissionPhase → Action → Option AdmissionPhase
  | .enteredAcquire, .rejectClosed => some .rejected
  | .enteredAcquire, .tryAcquireIssued => some .permitIssued
  | .enteredAcquire, .enterQueue => some .queuedUnpersisted
  | .enteredAcquire, .rejectQueueFull => some .rejected
  | .queuedUnpersisted, .persistQueuedOk => some .queuedWaiting
  | .queuedUnpersisted, .persistQueuedErr => some .rejected
  | .queuedWaiting, .queueAcquireIssued => some .permitIssued
  | .queuedWaiting, .queueRejectClosed => some .rejected
  | .permitIssued, .admit => some .admitted
  | .permitIssued, .rejectRunningPersistErr => some .rejected
  | .admitted, .release => some .released
  | _, _ => none

def replay? : AdmissionPhase → List Action → Option AdmissionPhase
  | p, [] => some p
  | p, action :: rest =>
      match step? p action with
      | some p' => replay? p' rest
      | none => none

theorem terminal_phase_releases_bookkeeping
    {p : AdmissionPhase} (h_terminal : isTerminalPhase p) :
    waiterContribution p = 0 ∧ permitContribution p = 0 := by
  cases p <;>
    simp [isTerminalPhase] at h_terminal <;>
    simp [waiterContribution, permitContribution]

theorem persist_error_releases_waiter
    {p q : AdmissionPhase}
    (h_step : step? p .persistQueuedErr = some q) :
    isTerminalPhase q ∧ waiterContribution q = 0 ∧ permitContribution q = 0 := by
  cases p <;> simp [step?] at h_step
  simp [← h_step, isTerminalPhase, waiterContribution, permitContribution]

theorem terminal_phase_no_successor
    {p : AdmissionPhase} (h_terminal : isTerminalPhase p) (action : Action) :
    step? p action = none := by
  cases p <;> cases action <;>
    first
      | rfl
      | simp [isTerminalPhase] at h_terminal

theorem nonterminal_reaches_terminal
    (p : AdmissionPhase) (h_live : ¬ isTerminalPhase p) :
    ∃ (actions : List Action) (q : AdmissionPhase),
      replay? p actions = some q ∧ isTerminalPhase q := by
  cases p with
  | enteredAcquire =>
      exact ⟨[.rejectClosed], .rejected, by simp [replay?, step?], by simp [isTerminalPhase]⟩
  | queuedUnpersisted =>
      exact ⟨[.persistQueuedErr], .rejected, by simp [replay?, step?], by simp [isTerminalPhase]⟩
  | queuedWaiting =>
      exact ⟨[.queueRejectClosed], .rejected, by simp [replay?, step?], by simp [isTerminalPhase]⟩
  | permitIssued =>
      exact ⟨[.admit, .release], .released, by simp [replay?, step?], by simp [isTerminalPhase]⟩
  | admitted =>
      exact ⟨[.release], .released, by simp [replay?, step?], by simp [isTerminalPhase]⟩
  | rejected => exact absurd (by simp [isTerminalPhase]) h_live
  | released => exact absurd (by simp [isTerminalPhase]) h_live

structure ServedTarget where
  backendId : String
  modelName : String
  deriving DecidableEq, Repr, Lean.ToJson

structure TurnAttempt where
  target : Option ServedTarget
  reachedProvider : Bool
  usageLimited : Bool
  resetsAt : Option String
  deriving Repr, Lean.ToJson

namespace TurnAttempt

def serves (attempt : TurnAttempt) : Bool :=
  attempt.reachedProvider && attempt.target.isSome

end TurnAttempt

structure TurnAttempts where
  attempts : List TurnAttempt
  notifyOnSwitch : Bool
  deriving Repr, Lean.ToJson

inductive SwitchReasonKind where
  | usageLimit
  | targetChanged
  deriving DecidableEq, Repr, Lean.ToJson

structure SwitchReason where
  kind : SwitchReasonKind
  backendId : String
  resetsAt : Option String
  deriving Repr, Lean.ToJson

structure TurnTargetProjection where
  served : Option ServedTarget
  switchedFrom : Option ServedTarget
  reason : Option SwitchReason
  showNotice : Bool
  deriving Repr, Lean.ToJson

structure TurnTargetInput where
  turns : List TurnAttempts
  deriving Repr, Lean.ToJson

/-- The served target of a turn is the last attempt that reached the provider
and carries a backend/model pair. -/
def servedTarget (attempts : List TurnAttempt) : Option ServedTarget :=
  match attempts with
  | [] => none
  | attempt :: rest =>
      match servedTarget rest with
      | some target => some target
      | none => if attempt.serves then attempt.target else none

def lastOutcomeOn (served : ServedTarget) : List TurnAttempt → Option TurnAttempt
  | [] => none
  | attempt :: rest =>
      match lastOutcomeOn served rest with
      | some found => some found
      | none =>
          if (attempt.serves || attempt.usageLimited) && attempt.target = some served then
            some attempt
          else
            none

def switchReason (previous : ServedTarget) (history : List TurnAttempt) : SwitchReason :=
  match lastOutcomeOn previous history with
  | some attempt =>
      if attempt.usageLimited then
        { kind := .usageLimit, backendId := previous.backendId, resetsAt := attempt.resetsAt }
      else
        { kind := .targetChanged, backendId := previous.backendId, resetsAt := none }
  | none => { kind := .targetChanged, backendId := previous.backendId, resetsAt := none }

def projectTurns
    : Option ServedTarget → List TurnAttempt → List TurnAttempts → List TurnTargetProjection
  | _, _, [] => []
  | previous, history, turn :: rest =>
      let history := history ++ turn.attempts
      match servedTarget turn.attempts with
      | none =>
          { served := none, switchedFrom := none, reason := none, showNotice := false } ::
            projectTurns previous history rest
      | some current =>
          let switched :=
            match previous with
            | none => (none, none, false)
            | some before =>
                if before = current then
                  (none, none, false)
                else
                  (some before, some (switchReason before history),
                    turn.notifyOnSwitch)
          { served := some current,
            switchedFrom := switched.1,
            reason := switched.2.1,
            showNotice := switched.2.2 } ::
            projectTurns (some current) history rest

/-- A switch is exactly a change from the previous consecutive served target.
Unserved turns do not replace the previous target. -/
def projectTurnTargets (input : TurnTargetInput) : List TurnTargetProjection :=
  projectTurns none [] input.turns

theorem unserved_turn_has_no_target
    (attempts : List TurnAttempt)
    (h : ∀ attempt ∈ attempts, attempt.serves = false) :
    servedTarget attempts = none := by
  induction attempts with
  | nil => rfl
  | cons attempt rest ih =>
      have h_rest : ∀ member ∈ rest, member.serves = false := by
        intro member membership
        exact h member (List.mem_cons_of_mem attempt membership)
      have h_attempt : attempt.serves = false := h attempt (List.mem_cons_self _ _)
      simp [servedTarget, ih h_rest, h_attempt]

end ControllerBookkeeping
end InferenceCall

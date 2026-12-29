import Proofs.Shared.Basic
import Proofs.Store.Persistence
import Proofs.Session.ToolExecution.Policy

namespace ToolExecution

inductive ToolCallState where
  | pending
  | running
  | completed
  | failed
  | timedOut
  | cancelled
  deriving DecidableEq, Repr

namespace ToolCallState

def toDefraDB : ToolCallState → String
  | .pending => "pending"
  | .running => "running"
  | .completed => "completed"
  | .failed => "failed"
  | .timedOut => "timedOut"
  | .cancelled => "cancelled"

def fromDefraDB? : String → Option ToolCallState
  | "pending" => some .pending
  | "running" => some .running
  | "completed" => some .completed
  | "failed" => some .failed
  | "timedOut" => some .timedOut
  | "cancelled" => some .cancelled
  | _ => none

theorem fromDefraDB_toDefraDB (s : ToolCallState) :
    fromDefraDB? s.toDefraDB = some s := by
  cases s <;> rfl

def all : List ToolCallState :=
  [ .pending, .running, .completed, .failed, .timedOut, .cancelled ]

theorem all_complete (s : ToolCallState) : s ∈ all := by
  cases s <;> simp [all]

instance : HasTerminal ToolCallState where
  isTerminal s :=
    s = .completed ∨ s = .failed ∨ s = .timedOut ∨ s = .cancelled
  isTerminal_dec s :=
    match s with
    | .completed => isTrue (Or.inl rfl)
    | .failed => isTrue (Or.inr (Or.inl rfl))
    | .timedOut => isTrue (Or.inr (Or.inr (Or.inl rfl)))
    | .cancelled => isTrue (Or.inr (Or.inr (Or.inr rfl)))
    | .pending => isFalse (by intro h; rcases h with h | h | h | h <;> exact absurd h (by decide))
    | .running => isFalse (by intro h; rcases h with h | h | h | h <;> exact absurd h (by decide))

end ToolCallState

/-- Background rows outlive the turn that started them and their terminal is
delivered as a completion notification. -/
inductive AwaitMode where
  | foreground
  | background
  deriving DecidableEq, Repr

namespace AwaitMode

def toDefraDB : AwaitMode → String
  | .foreground => "foreground"
  | .background => "background"

def fromDefraDB? : String → Option AwaitMode
  | "foreground" => some .foreground
  | "background" => some .background
  | _ => none

theorem fromDefraDB_toDefraDB (m : AwaitMode) :
    fromDefraDB? m.toDefraDB = some m := by
  cases m <;> rfl

def all : List AwaitMode := [ .foreground, .background ]

theorem all_complete (m : AwaitMode) : m ∈ all := by
  cases m <;> simp [all]

end AwaitMode

end ToolExecution

namespace ToolExecution

abbrev ToolCallId := Nat

structure ToolCallContext where
  callId         : ToolCallId
  requestId      : RequestId
  state          : ToolCallState
  operation      : ToolOperation
  deadline       : Time
  /-- Optional per-command execution deadline (e.g. a foreground `bash` call's
  `timeout_secs` budget) that may expire before the outer call `deadline`. -/
  commandDeadline : Option Time := none
  startedAt      : Option Time := none
  currentTime    : Time
  failureClass   : Option FailureClass := none
  persistence    : PersistenceState
  awaitMode      : AwaitMode := .foreground
  deriving DecidableEq, Repr

namespace ToolCallContext

def deadlineExceeded (c : ToolCallContext) : Prop :=
  c.currentTime > c.deadline

instance (c : ToolCallContext) : Decidable c.deadlineExceeded :=
  Nat.decLt c.deadline c.currentTime

def commandDeadlineExceeded (c : ToolCallContext) : Prop :=
  match c.commandDeadline with
  | some cmd => c.currentTime > cmd
  | none => False

instance (c : ToolCallContext) : Decidable c.commandDeadlineExceeded := by
  unfold commandDeadlineExceeded
  cases c.commandDeadline with
  | none => exact isFalse (fun h => h)
  | some cmd => exact Nat.decLt cmd c.currentTime

def cancellable (c : ToolCallContext) : Prop :=
  c.state = .pending ∨ c.state = .running

instance (c : ToolCallContext) : Decidable c.cancellable := by
  unfold cancellable; infer_instance

def linkedTo (c : ToolCallContext) (rid : RequestId) : Prop :=
  c.requestId = rid

instance (c : ToolCallContext) (rid : RequestId) : Decidable (c.linkedTo rid) := by
  unfold linkedTo; infer_instance

end ToolCallContext

end ToolExecution

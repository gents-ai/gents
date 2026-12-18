/-! Signal handling for `gents -p`: a termination signal (`SIGINT` or `SIGTERM`)
interrupts the running request and waits for its terminal acknowledgement unless
`--detach` was requested, and a second signal exits immediately without trapping
the caller. -/

namespace PrintSignal

/-- The phase of a `gents -p` turn when a termination signal arrives. -/
inductive Phase where
  | beforeSend
  | sending
  | awaitingSend
  | waiting
  | interrupting
  | terminal
  deriving DecidableEq, Repr

/-- What `gents -p` does on receiving `SIGINT` or `SIGTERM`. -/
inductive SignalAction where
  | exitImmediately
  | detach
  | awaitSendThenInterrupt
  | awaitSendThenDetach
  | interruptAndAwaitAck
  deriving DecidableEq, Repr

/-- Decide how `gents -p` responds to `SIGINT` or `SIGTERM`.
- Before submission, after terminal, or on a second signal while already
  awaiting submission or interrupting: exit immediately.
- During `sending`: always let submission settle (while interruptible by a
  second signal) so neither mode races the commit-to-receipt window; then
  interrupt (`detach = false`) or detach (`detach = true`).
- During `waiting`: detach without interrupting when `detach = true`, or
  interrupt and wait for terminal acknowledgement when `detach = false`. -/
def signalAction (phase : Phase) (detach : Bool) : SignalAction :=
  match phase with
  | .beforeSend | .awaitingSend | .interrupting | .terminal => .exitImmediately
  | .sending => if detach then .awaitSendThenDetach else .awaitSendThenInterrupt
  | .waiting => if detach then .detach else .interruptAndAwaitAck

/-- What `send` returned when a signal arrived while submission was in flight. -/
inductive SendOutcome where
  | confirmed
  | receiptUnavailable
  | unconfirmed
  | rejected
  deriving DecidableEq, Repr

/-- What `gents -p` does once an in-flight `send` settles after a signal. -/
inductive PostSendAction where
  | interruptAndAwaitAck
  | detachConfirmed
  | reportSendError
  deriving DecidableEq, Repr

/-- After an in-flight `send` settles following a signal:
- When `detach = false`: any outcome that may have created a request on the
  server (`confirmed`, `receiptUnavailable`, `unconfirmed`) attempts to
  interrupt and await terminal acknowledgement; `NotFound` is never treated as
  proof of absence for an unconfirmed send. Only a `rejected` send (including
  `IdentityConflict` and `ReceiptMismatch`) reports the rejection without
  interrupting.
- When `detach = true`: only a confirmed send (`confirmed` or
  `receiptUnavailable`) detaches with the confirmed-send follow exit (exit 4);
  an `unconfirmed` or `rejected` send reports its send error. -/
def postSendAction (outcome : SendOutcome) (detach : Bool) : PostSendAction :=
  match detach, outcome with
  | false, .confirmed | false, .receiptUnavailable | false, .unconfirmed => .interruptAndAwaitAck
  | false, .rejected => .reportSendError
  | true, .confirmed | true, .receiptUnavailable => .detachConfirmed
  | true, .unconfirmed | true, .rejected => .reportSendError

/-- What reading the current target row during signal handling observed. -/
inductive TargetObservation where
  | active
  | supersededWithSuccessor
  | terminal
  | missing
  deriving DecidableEq, Repr

/-- What the interrupt controller does for the observed target row. -/
inductive TargetAction where
  | followSuccessor
  | interruptTarget
  | alreadyTerminal
  deriving DecidableEq, Repr

/-- A superseded request with a successor (`folded_into` or `replaced_by`, as
with `--steer` or queued folds) is not terminal work: follow the successor and
interrupt it instead of treating the superseded precursor as acknowledged. -/
def targetAction (observed : TargetObservation) : TargetAction :=
  match observed with
  | .supersededWithSuccessor => .followSuccessor
  | .active | .missing => .interruptTarget
  | .terminal => .alreadyTerminal

theorem detach_never_interrupts (phase : Phase) :
    signalAction phase true ≠ .interruptAndAwaitAck ∧
      signalAction phase true ≠ .awaitSendThenInterrupt := by
  cases phase <;> decide

theorem second_signal_always_exits_immediately (detach : Bool) :
    signalAction .awaitingSend detach = .exitImmediately ∧
      signalAction .interrupting detach = .exitImmediately := by
  cases detach <;> decide

theorem waiting_without_detach_interrupts_and_awaits_ack :
    signalAction .waiting false = .interruptAndAwaitAck := rfl

theorem sending_always_awaits_send (detach : Bool) :
    signalAction .sending detach =
      if detach then .awaitSendThenDetach else .awaitSendThenInterrupt := by
  cases detach <;> rfl

theorem detach_only_confirms_confirmed_sends (outcome : SendOutcome) :
    postSendAction outcome true = .detachConfirmed ↔
      outcome = .confirmed ∨ outcome = .receiptUnavailable := by
  cases outcome <;> decide

theorem rejected_send_never_interrupts (detach : Bool) :
    postSendAction .rejected detach = .reportSendError := by
  cases detach <;> rfl

theorem unconfirmed_send_without_detach_attempts_interrupt :
    postSendAction .unconfirmed false = .interruptAndAwaitAck := rfl

theorem superseded_never_acknowledges :
    targetAction .supersededWithSuccessor ≠ .alreadyTerminal := by
  decide

theorem only_terminal_acknowledges (observed : TargetObservation) :
    targetAction observed = .alreadyTerminal ↔ observed = .terminal := by
  cases observed <;> decide

end PrintSignal

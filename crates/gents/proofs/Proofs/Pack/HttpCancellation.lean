namespace Pack.HttpCancellation

inductive Event where
  | register
  | close
  | abandon
  deriving DecidableEq, Repr

inductive Action where
  | arm
  | reject
  | disarm
  | retain
  | send
  deriving DecidableEq, Repr

/-- An HTTP invocation reserves one cancellation request on the same
granted origin before submitting its work. Only a successful guest result
that acknowledges the worker's terminal reply disarms it. Dropping an armed
invocation hands one request to the owning runtime for bounded cleanup. -/
def cancellationAction (event : Event) (armed originAllowed room confirmed : Bool) : Action :=
  match event with
  | .register => if !armed && originAllowed && room then .arm else .reject
  | .close => if armed && confirmed then .disarm else .retain
  | .abandon => if armed then .send else .retain

theorem forbidden_origin_rejected (armed room confirmed : Bool) :
    cancellationAction .register armed false room confirmed = .reject := by
  simp [cancellationAction]

theorem unconfirmed_exit_keeps_cancellation (armed allowed room : Bool) :
    cancellationAction .close armed allowed room false = .retain := by
  simp [cancellationAction]

theorem abandoning_an_armed_call_sends (allowed room confirmed : Bool) :
    cancellationAction .abandon true allowed room confirmed = .send := rfl

end Pack.HttpCancellation

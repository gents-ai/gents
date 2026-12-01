namespace Pack.BrowserWorker

inductive Event where
  | cancel
  | launch
  | finish
  deriving DecidableEq, Repr

inductive Action where
  | retain
  | signal
  | skip
  | launch
  | publish
  | cancelledBeforeCode
  | cancelledAfterCode
  deriving DecidableEq, Repr

/-- The job latch fences interpreter launch and publication. Once the worker
publishes a terminal result, cancellation retains it. A cancelled result reports
whether the interpreter crossed the marker immediately before model code. -/
def jobAction (event : Event) (finished requested codeStarted : Bool) : Action :=
  match event with
  | .cancel => if finished then .retain else .signal
  | .launch => if requested then .skip else .launch
  | .finish =>
      if requested then
        if codeStarted then .cancelledAfterCode else .cancelledBeforeCode
      else .publish

theorem terminal_cancel_retains (requested codeStarted : Bool) :
    jobAction .cancel true requested codeStarted = .retain := rfl

theorem cancelled_launch_skips (finished codeStarted : Bool) :
    jobAction .launch finished true codeStarted = .skip := rfl

theorem cancelled_finish_records_marker (finished codeStarted : Bool) :
    jobAction .finish finished true codeStarted =
      (if codeStarted then .cancelledAfterCode else .cancelledBeforeCode) := rfl

end Pack.BrowserWorker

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

inductive PreparedEvent where
  | start
  | cancel
  | expire
  deriving DecidableEq, Repr

inductive PreparedAction where
  | claim
  | observe
  | cancelPrepared
  | signal
  | expire
  | retain
  deriving DecidableEq, Repr

/-- Preparing a handle allocates a job record only. Claiming the handle
permits session admission. A cancellation that consumes a prepared handle
prevents a later start and records that no model code ran. -/
def preparedAction (event : PreparedEvent) (prepared : Bool) : PreparedAction :=
  match event with
  | .start => if prepared then .claim else .observe
  | .cancel => if prepared then .cancelPrepared else .signal
  | .expire => if prepared then .expire else .retain

theorem only_prepared_can_start : preparedAction .start false = .observe := rfl

theorem prepared_cancellation_is_terminal :
    preparedAction .cancel true = .cancelPrepared := rfl

theorem started_jobs_do_not_follow_preparation_expiry :
    preparedAction .expire false = .retain := rfl

end Pack.BrowserWorker

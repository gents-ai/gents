namespace StatusProgress

/-- A completed activity read covers both tool and inference observations in the request's
own scope. An absent scope or interrupted read can leave a usable claim timestamp without
establishing whether newer activity exists. -/
def activityObserved (requestScoped : Bool) (readCompleted : Bool) : Bool :=
  requestScoped && readCompleted

theorem incomplete_read_is_not_observed (requestScoped : Bool) :
    activityObserved requestScoped false = false := by cases requestScoped <;> rfl

theorem unscoped_read_is_not_observed (completed : Bool) :
    activityObserved false completed = false := by rfl

theorem scoped_completed_read_is_observed : activityObserved true true = true := by rfl

end StatusProgress

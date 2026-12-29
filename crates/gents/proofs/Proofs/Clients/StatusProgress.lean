namespace StatusProgress

/-- A completed activity read covers both tool and inference observations in the request's
own scope. An absent scope or interrupted read fails to establish whether newer activity
exists, so progress cannot be reported as observed. -/
def activityObserved (requestScoped : Bool) (readCompleted : Bool) : Bool :=
  requestScoped && readCompleted

/-- Source of a processing request's reported progress timestamp. -/
inductive ProgressSource where
  | none
  | claim
  | activity
  deriving DecidableEq, Repr

/-- Decides which timestamp stands for a processing request's `last_progress_at` and
`last_progress_age_ms`. When activity was not observed, neither `claimed_at` nor an
incomplete read may stand in: both progress fields are omitted (`none`), while
`claimed_at` stays its own field. When activity was observed, recorded activity takes
precedence over `claimed_at`; if none exists yet, `claimed_at` stands for the start
when present. -/
def reportedProgress
    (requestScoped : Bool)
    (readCompleted : Bool)
    (hasActivity : Bool)
    (hasClaim : Bool) : ProgressSource :=
  if activityObserved requestScoped readCompleted then
    if hasActivity then .activity
    else if hasClaim then .claim
    else .none
  else
    .none

theorem incomplete_read_is_not_observed (requestScoped : Bool) :
    activityObserved requestScoped false = false := by cases requestScoped <;> rfl

theorem unscoped_read_is_not_observed (completed : Bool) :
    activityObserved false completed = false := by rfl

theorem scoped_completed_read_is_observed : activityObserved true true = true := by rfl

theorem unobserved_reports_no_progress
    (requestScoped readCompleted hasActivity hasClaim : Bool)
    (h : activityObserved requestScoped readCompleted = false) :
    reportedProgress requestScoped readCompleted hasActivity hasClaim = .none := by
  simp [reportedProgress, h]

theorem observed_with_activity_reports_activity (hasClaim : Bool) :
    reportedProgress true true true hasClaim = .activity := by rfl

theorem observed_without_activity_uses_claim :
    reportedProgress true true false true = .claim := by rfl

theorem observed_without_activity_or_claim_is_none :
    reportedProgress true true false false = .none := by rfl

end StatusProgress

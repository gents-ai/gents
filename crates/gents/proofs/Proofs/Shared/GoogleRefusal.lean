/-! How a 429 from Google's per-user quota endpoint is classified: a per-minute
limit worth retrying, a model the plan does not include, or the plan's
allowance spent until it resets. The wire adapter reads the facts from the
body and headers; this owner decides from them alone. -/
namespace GoogleRefusal

inductive Window where
  | monthly | weekly | daily
  deriving DecidableEq, Repr

def Window.wireName : Window → String
  | .monthly => "monthly"
  | .weekly => "weekly"
  | .daily => "daily"

/-- What one 429 states. `allowanceWindow`: the message says the monthly or
today's allowance was reached. `statedWindow`: the window of the message's
`rate limit exceeded (... per month|day)`. `statedZeroLimit`: the message's
`rate limit exceeded (limit: 0 ...)`, whatever its window.
`upgradeAsked`: it asks to upgrade the tier without asking to retry.
`quotaLimitZero` and `quotaWindow`: its `QuotaFailure` violation. `retryAfter`
and `retryDelay`: the `Retry-After` header and `RetryInfo` delay, in seconds. -/
structure Facts where
  allowanceWindow : Option Window
  statedWindow : Option Window
  statedZeroLimit : Bool
  upgradeAsked : Bool
  quotaLimitZero : Bool
  quotaWindow : Option Window
  retryAfter : Option Nat
  retryDelay : Option Nat
  deriving DecidableEq, Repr

inductive Kind where
  | perMinute
  | notOnPlan
  | allowance (explained : Bool) (resetSecs : Option Nat) (window : Window)
  deriving DecidableEq, Repr

/-- External premise: Google sends a short default `Retry-After` (such as 30 s)
when it knows no reset time, so only a wait of five minutes or more is an
allowance reset. -/
def minResetSeconds : Nat := 300

def isReset (secs : Nat) : Bool := minResetSeconds ≤ secs

/-- The reset a refusal reports: `Retry-After`, else `RetryInfo`, each only
when long enough to be a reset. -/
def resetWait (facts : Facts) : Option Nat :=
  match facts.retryAfter.filter isReset with
  | some secs => some secs
  | none => facts.retryDelay.filter isReset

/-- External premise: Google rejects a model outside the plan with a 429 whose
limit is 0, or one asking only to upgrade the tier; a message naming the
allowance outranks a 0 quota value. A stated limit of 0 rejects the model
whatever its window: the free tier states `limit: 0 input tokens per minute`
with a `Retry-After` until the daily reset, after which the limit is still 0. -/
def classify (facts : Facts) : Kind :=
  let zeroStated := facts.statedZeroLimit
  let upgradeOnly := facts.upgradeAsked && facts.retryAfter.isNone
  if zeroStated || (facts.allowanceWindow.isNone && (facts.quotaLimitZero || upgradeOnly)) then
    .notOnPlan
  else if facts.allowanceWindow.isSome || facts.statedWindow.isSome || facts.quotaWindow.isSome
      || (resetWait facts).isSome then
    .allowance facts.allowanceWindow.isSome (resetWait facts)
      (((facts.quotaWindow.orElse fun _ => facts.allowanceWindow).orElse
        fun _ => facts.statedWindow).getD .monthly)
  else
    .perMinute

def Kind.retryable : Kind → Bool
  | .perMinute => true
  | _ => false

theorem only_a_per_minute_limit_is_retried (facts : Facts) :
    (classify facts).retryable = true ↔ classify facts = .perMinute := by
  cases h : classify facts <;> simp [Kind.retryable]

theorem a_filtered_wait_is_a_reset (wait : Option Nat) :
    (wait.filter isReset).all isReset = true := by
  cases wait with
  | none => rfl
  | some secs => by_cases h : isReset secs = true <;> simp [Option.filter, h]

theorem a_reset_is_at_least_five_minutes (facts : Facts) :
    (resetWait facts).all isReset = true := by
  unfold resetWait
  split
  · next secs h =>
    have := a_filtered_wait_is_a_reset facts.retryAfter
    rw [h] at this
    exact this
  · exact a_filtered_wait_is_a_reset facts.retryDelay

theorem a_long_retry_after_is_the_reset (facts : Facts) (secs : Nat)
    (after : facts.retryAfter = some secs) (long : isReset secs = true) :
    resetWait facts = some secs := by
  simp [resetWait, after, Option.filter, long]

theorem a_zero_stated_limit_is_not_on_plan (facts : Facts)
    (zero : facts.statedZeroLimit = true) :
    classify facts = .notOnPlan := by
  simp [classify, zero]

/-- With nothing naming an allowance or a plan limit, short waits leave a
per-minute limit. -/
theorem short_waits_alone_are_a_per_minute_limit (facts : Facts)
    (noAllowance : facts.allowanceWindow = none) (noStated : facts.statedWindow = none)
    (noZero : facts.statedZeroLimit = false)
    (noQuota : facts.quotaWindow = none) (nonZero : facts.quotaLimitZero = false)
    (noUpgrade : facts.upgradeAsked = false) (short : resetWait facts = none) :
    classify facts = .perMinute := by
  simp [classify, noAllowance, noStated, noZero, noQuota, nonZero, noUpgrade, short]

end GoogleRefusal

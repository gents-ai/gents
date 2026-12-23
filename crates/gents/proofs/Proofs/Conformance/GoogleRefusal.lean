import Proofs.Shared.GoogleRefusal
import Proofs.Conformance.Family

namespace GoogleRefusal

/-- One 429's facts; windows by wire name. -/
structure Input where
  allowanceWindow : Option String
  statedWindow : Option String
  statedZeroLimit : Bool
  upgradeAsked : Bool
  quotaLimitZero : Bool
  quotaWindow : Option String
  retryAfter : Option Nat
  retryDelay : Option Nat
  deriving Lean.ToJson

/-- The classification: `kind` is `per_minute`, `not_on_plan` or `allowance`;
an allowance also says whether the message explained it, its reset and window. -/
structure Outcome where
  kind : String
  explained : Bool
  resetSecs : Option Nat
  window : Option String
  deriving Lean.ToJson

def Facts.input (facts : Facts) : Input :=
  { allowanceWindow := facts.allowanceWindow.map Window.wireName
    statedWindow := facts.statedWindow.map Window.wireName
    statedZeroLimit := facts.statedZeroLimit
    upgradeAsked := facts.upgradeAsked
    quotaLimitZero := facts.quotaLimitZero
    quotaWindow := facts.quotaWindow.map Window.wireName
    retryAfter := facts.retryAfter
    retryDelay := facts.retryDelay }

def Window.ofWireName? : String → Option Window
  | "monthly" => some .monthly
  | "weekly" => some .weekly
  | "daily" => some .daily
  | _ => none

def Input.facts (input : Input) : Facts :=
  { allowanceWindow := input.allowanceWindow.bind Window.ofWireName?
    statedWindow := input.statedWindow.bind Window.ofWireName?
    statedZeroLimit := input.statedZeroLimit
    upgradeAsked := input.upgradeAsked
    quotaLimitZero := input.quotaLimitZero
    quotaWindow := input.quotaWindow.bind Window.ofWireName?
    retryAfter := input.retryAfter
    retryDelay := input.retryDelay }

def Kind.outcome : Kind → Outcome
  | .perMinute => { kind := "per_minute", explained := false, resetSecs := none, window := none }
  | .notOnPlan => { kind := "not_on_plan", explained := false, resetSecs := none, window := none }
  | .allowance explained resetSecs window =>
      { kind := "allowance", explained, resetSecs, window := some window.wireName }

/-- Every combination of the facts the wire adapter reads, with waits on either
side of the five-minute reset line. -/
def cases : List Facts :=
  [none, some .monthly, some .daily].flatMap fun allowanceWindow =>
    [(none, false), (none, true), (some .monthly, false), (some .monthly, true),
      (some .daily, false)].flatMap
      fun (statedWindow, statedZeroLimit) =>
        [false, true].flatMap fun upgradeAsked =>
          [false, true].flatMap fun quotaLimitZero =>
            [none, some .monthly, some .weekly].flatMap fun quotaWindow =>
              [none, some 30, some 300].flatMap fun retryAfter =>
                [none, some 299, some 3600].map fun retryDelay =>
                  { allowanceWindow, statedWindow, statedZeroLimit, upgradeAsked,
                    quotaLimitZero, quotaWindow, retryAfter, retryDelay }

@[conformance_family]
def classification : Conformance.Family Input Outcome where
  inputs := cases.map Facts.input
  model := fun input => (classify input.facts).outcome

end GoogleRefusal

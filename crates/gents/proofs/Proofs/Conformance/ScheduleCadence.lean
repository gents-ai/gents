import Proofs.Documents.ScheduleCadence
import Proofs.Conformance.Family

namespace Conformance.ScheduleCadence

open Lean _root_.ScheduleCadence

inductive CadenceKind where
  | interval
  | everyMinute
  | once
  deriving ToJson

/-- `everyMinute` is the cron expression `* * * * *` in UTC with the
latest-only missed-run policy. External premise: its occurrences are the minute
boundaries, so the first strictly after `t` is `(t / 60 + 1) * 60`.
`once` fires at its configured `at` timestamp and returns `none` on advance so
it never re-arms. -/
def CadenceKind.step (period : Nat) : CadenceKind → CadenceStep
  | .interval => .recurring (· + period) .catchUp
  | .everyMinute => .recurring (fun t => (t / 60 + 1) * 60) .latestOnly
  | .once => .once

structure AdvanceInput where
  cadence : CadenceKind
  intervalSecs : Nat
  due : Nat
  now : Nat
  deriving ToJson

@[conformance_family]
def advanceCursor : Family AdvanceInput (Option Nat) where
  inputs := [CadenceKind.interval, .everyMinute, .once].flatMap fun cadence =>
    [(600, 600), (600, 659), (600, 905), (600, 3600)].map fun (due, now) =>
      { cadence, intervalSecs := 60, due, now }
  model := fun i => advanceOption (i.cadence.step i.intervalSecs) i.due i.now

end Conformance.ScheduleCadence

namespace ScheduleCadence

deriving instance Lean.ToJson for TriggerRuntimeStatus

attribute [conformance_function] oneShotDisarmApplies

end ScheduleCadence

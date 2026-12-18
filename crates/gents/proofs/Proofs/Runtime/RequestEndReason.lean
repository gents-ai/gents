import Lean

namespace RequestEndReason
open Lean

/-- How a run that produced its reply ended: on its own, or because the turn it
spent was the budget's wrap-up (`CompletionLoop.StopReason.turnBudget`). A run
the loop stopped for a failure never reaches this owner; its failure reason is
already the request's own account of the end. -/
inductive Stop where
  /-- The budget's last turn was the wrap-up, whose reply is the run's text. -/
  | turnBudget
  deriving BEq, Repr, DecidableEq, ToJson

structure Input where
  /-- The loop's stop reason on its final turn; absence is a run that finished
  on its own. -/
  stop : Option Stop := none
  deriving ToJson

structure Observation where
  /-- What the request records as its end reason. Absent for a run that ended on
  its own, whose ending the terminal lifecycle state already names. -/
  reason : Option String := none
  deriving ToJson

/-- The loop's stop reason as the request's end reason. Recording a stop is what
tells a request that spent its whole budget apart from one that answered, which
a reader of the terminal state alone cannot see: both end `completed`. -/
def resolve (input : Input) : Observation :=
  ⟨input.stop.map fun _ => "turn_budget"⟩

theorem a_finished_run_records_no_reason :
    resolve ⟨none⟩ = ⟨none⟩ := rfl

theorem a_budgeted_run_records_its_reason :
    resolve ⟨some .turnBudget⟩ = ⟨some "turn_budget"⟩ := rfl

/-- The two endings stay distinguishable, so recording the stop cannot make a
request that answered look like one the budget cut short. -/
theorem recording_a_stop_is_not_an_absent_reason :
    (resolve ⟨none⟩).reason ≠ (resolve ⟨some .turnBudget⟩).reason := by decide

end RequestEndReason

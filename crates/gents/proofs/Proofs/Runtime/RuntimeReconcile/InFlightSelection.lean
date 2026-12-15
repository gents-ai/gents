import Proofs.Runtime.RuntimeReconcile.ToolRebinding

/-! The configuration a running request's next provider input is assembled
under once the agent's selection has changed. A request resolves its provider
values once, from the generation that claimed it, and each fresh assembly
checks that its selected documents are still visible to the agent
(`Identity.Configuration.revoked_inference_selection_blocks_next_assembly`).
Switching the agent to another profile revokes the old profile's
`selected_by` grant in the same commit, so that check alone fails every
request the switch did not cause. -/

namespace RuntimeReconcile.InFlightSelection

open RuntimeReconcile.ToolRebinding (Publication)

inductive Answer where
  /-- Assemble with the admitted values. -/
  | proceed
  /-- Observe the next generation the control watcher activates. -/
  | wait
  /-- The selection is unavailable; the assembly fails. -/
  | unavailable
  deriving DecidableEq, Repr

/-- The assembly's answer from the admitted selection's visibility, what the
active generation holds for the agent and whether that generation's selection
is visible to the agent. An admitted selection still visible proceeds. Once
it is not, the request follows the agent: a newer generation that runs the
agent from a selection the agent can read authorizes the running request to
finish with the values it was admitted with, which a configuration change
never invalidates; later assemblies check the followed selection. A newer
generation without the agent means the agent no longer runs, and the
assembly fails. The commit that revokes the old grant precedes the
generation that publishes the new selection, so an older generation is
waited out, up to the assembly's bound.

External premise: the control watcher resolves every committed control
change into a newer generation (`ControlDebounce.due`). -/
def answer (admittedVisible : Bool) (publication : Publication)
    (currentVisible expired : Bool) : Answer :=
  if admittedVisible then .proceed
  else
    match publication with
    | .unavailable => .unavailable
    | .runs => if currentVisible then .proceed else if expired then .unavailable else .wait
    | .older => if expired then .unavailable else .wait

theorem proceeds_only_under_a_visible_selection
    (admittedVisible : Bool) (publication : Publication) (currentVisible expired : Bool)
    (h : answer admittedVisible publication currentVisible expired = .proceed) :
    admittedVisible = true ∨ (publication = .runs ∧ currentVisible = true) := by
  cases admittedVisible <;> cases publication <;> cases currentVisible <;> cases expired <;>
    simp_all [answer]

theorem a_visible_switch_never_fails (expired : Bool) :
    answer false .runs true expired = .proceed := rfl

theorem the_wait_ends_at_its_bound
    (admittedVisible : Bool) (publication : Publication) (currentVisible : Bool) :
    answer admittedVisible publication currentVisible true ≠ .wait := by
  cases admittedVisible <;> cases publication <;> cases currentVisible <;> simp [answer]

theorem an_agent_no_generation_runs_fails (currentVisible expired : Bool) :
    answer false .unavailable currentVisible expired = .unavailable := rfl

end RuntimeReconcile.InFlightSelection

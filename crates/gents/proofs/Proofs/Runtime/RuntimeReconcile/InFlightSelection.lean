import Proofs.Runtime.RuntimeReconcile.ToolRebinding

/-! Selection of an in-flight request after the agent's inference profile or
configuration changes.

An admitted request is bound to the runtime generation that claimed it and
checks native Agent read visibility of its selected configuration before each
fresh provider-input assembly (`Identity.Configuration.providerConfigurationVisible`).
When a configuration apply points the Agent at a new `InferenceProfile` or
`InferenceExecution`, `apply_selection_changes` revokes `selected_by` on the
old documents and grants `selected_by` on the new documents in the same
transaction, while the control watcher reconciles the replacement generation
asynchronously.

Rather than failing the running request when its superseded selection stops
being visible, the request observes the runtime's active generation:

- If the admitted selection is still natively visible, keep it unchanged.
- If a newer generation runs the Agent and its replacement selection is
  natively visible:
  - when the replacement keeps the same provider execution identity (same
    backend, model, provider kind, wire, and endpoint), adopt the replacement
    selection and turn settings at the turn boundary;
  - otherwise, keep draining the admitted provider execution to completion
    while tracking the replacement generation and selection for subsequent
    visibility checks.
- If the control watcher has not yet activated a newer generation (or the
  newer generation is waiting on its new backend's first health probe, or
  was itself already superseded), wait up to the bounded reconcile wait.
- If the newer generation cannot run the Agent or the wait bound expires
  without a visible replacement, pause the request in a resumable state
  instead of failing the work or sending with an unverified selection. -/

namespace RuntimeReconcile.InFlightSelection

/-- What the runtime's active generation holds for the Agent, relative to the
generation the in-flight request is currently bound to. -/
inductive Publication where
  /-- No newer generation has been activated yet (`active.generation <= bound`),
  or no active-generation feed is attached. -/
  | older
  /-- A newer generation is active and the Agent is waiting on its new
  backend's first health probe (`awaiting_first_probe`). -/
  | awaitingProbe
  /-- A newer generation is active and does not run the Agent (disabled,
  invalid or removed profile/backend, or unbuildable). -/
  | unavailable
  /-- A newer generation is active and runs the Agent. -/
  | runs
  deriving DecidableEq, Repr

/-- What the in-flight request does before assembling its next provider input. -/
inductive Action where
  /-- Keep the admitted selection and settings unchanged. -/
  | keep
  /-- Move to the newer generation's selection and compatible turn settings at
  the turn boundary. -/
  | adopt
  /-- Keep draining the admitted provider execution to completion while
  advancing the visibility witness to the newer generation's selection. -/
  | drainAdmitted
  /-- Observe the next active generation until the reconcile wait bound
  expires. -/
  | wait
  /-- No visible runnable selection is available; pause the request in a
  resumable state rather than failing the work or dispatching unauthorized. -/
  | pause
  deriving DecidableEq, Repr

/-- Decision owner for an in-flight request's configuration selection before a
fresh provider-input assembly.

External premises:
- `admittedVisible` and `replacementVisible` are native DefraDB reads under the
  executing Agent DID (`Identity.Configuration.providerConfigurationVisible`).
- The control watcher resolves every committed desired-state change into a
  newer active generation (`ControlDebounce.due`).
- A paused request parks in `WaitingForBackend` and resumes when the Agent's
  configuration is runnable again, bounded by the request's execution deadline
  (`RequestBackendWake.fallback`). -/
def decide
    (admittedVisible : Bool)
    (publication : Publication)
    (replacementVisible : Bool)
    (compatible : Bool)
    (expired : Bool) : Action :=
  if admittedVisible then
    .keep
  else
    match publication with
    | .unavailable => .pause
    | .older | .awaitingProbe => if expired then .pause else .wait
    | .runs =>
        if replacementVisible then
          if compatible then .adopt else .drainAdmitted
        else if expired then
          .pause
        else
          .wait

/-- A still-visible admitted selection is kept immediately without waiting. -/
theorem admitted_visible_keeps_configuration
    (publication : Publication) (replacementVisible compatible expired : Bool) :
    decide true publication replacementVisible compatible expired = .keep := rfl

/-- The request proceeds to provider assembly (`keep`, `adopt`, or
`drainAdmitted`) only when either its admitted selection or a newer runnable
generation's replacement selection is natively visible to the Agent. -/
theorem proceeds_only_with_visible_selection
    (admittedVisible : Bool) (publication : Publication)
    (replacementVisible compatible expired : Bool)
    (h : decide admittedVisible publication replacementVisible compatible expired ∈
      [.keep, .adopt, .drainAdmitted]) :
    admittedVisible = true ∨ (publication = .runs ∧ replacementVisible = true) := by
  cases admittedVisible <;> cases publication <;> cases replacementVisible <;>
    cases compatible <;> cases expired <;> simp_all [decide]

/-- Turn settings are adopted only from a newer runnable generation whose
selection is natively visible and whose provider execution is compatible. -/
theorem adopts_only_compatible_visible_runnable_replacement
    (admittedVisible : Bool) (publication : Publication)
    (replacementVisible compatible expired : Bool) :
    decide admittedVisible publication replacementVisible compatible expired = .adopt ↔
      admittedVisible = false ∧ publication = .runs ∧
        replacementVisible = true ∧ compatible = true := by
  cases admittedVisible <;> cases publication <;> cases replacementVisible <;>
    cases compatible <;> cases expired <;> simp [decide]

/-- A visible runnable replacement targeting a different provider execution
keeps draining the admitted execution rather than swapping incompatible wires
mid-request. -/
theorem incompatible_visible_replacement_drains_admitted
    (admittedVisible : Bool) (publication : Publication)
    (replacementVisible compatible expired : Bool) :
    decide admittedVisible publication replacementVisible compatible expired = .drainAdmitted ↔
      admittedVisible = false ∧ publication = .runs ∧
        replacementVisible = true ∧ compatible = false := by
  cases admittedVisible <;> cases publication <;> cases replacementVisible <;>
    cases compatible <;> cases expired <;> simp [decide]

/-- An active generation that cannot run the Agent pauses immediately rather
than waiting out the reconcile bound or proceeding without authorization. -/
theorem unavailable_agent_pauses_immediately
    (replacementVisible compatible expired : Bool) :
    decide false .unavailable replacementVisible compatible expired = .pause := rfl

/-- Waiting always ends once the reconcile wait bound expires. -/
theorem wait_ends_at_bound
    (admittedVisible : Bool) (publication : Publication)
    (replacementVisible compatible : Bool) :
    decide admittedVisible publication replacementVisible compatible true ≠ .wait := by
  cases admittedVisible <;> cases publication <;> cases replacementVisible <;>
    cases compatible <;> simp [decide]

/-- A clean switch to a visible runnable generation never pauses or waits. -/
theorem visible_runnable_switch_proceeds
    (compatible expired : Bool) :
    decide false .runs true compatible expired ≠ .pause ∧
    decide false .runs true compatible expired ≠ .wait := by
  cases compatible <;> cases expired <;> simp [decide]

end RuntimeReconcile.InFlightSelection

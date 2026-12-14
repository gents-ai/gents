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

Non-inference documents whose contents the running loop still retains
(`Agent`, `AgentContext`, `Tools`, `Compaction`, `Skill`, and any separate
summary-provider documents) must remain natively visible (`retainedVisible`);
revoking one of them never triggers inference profile refresh while the loop
continues using the old preamble or toolset.

When retained documents remain visible and only the main inference selection
lost visibility, the request observes the runtime's active generation:

- If the admitted inference selection is still natively visible, keep it.
- If a newer generation runs the Agent and its replacement inference selection
  is natively visible:
  - when the replacement keeps the same provider execution identity (same
    backend, model, provider kind, wire, and endpoint), adopt the replacement
    inference selection and compatible turn settings at the turn boundary;
  - otherwise, keep draining the admitted provider execution to completion
    while advancing the inference visibility witness to the replacement
    generation.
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
  /-- Move to the newer generation's inference selection and compatible turn
  settings at the turn boundary while keeping retained non-inference checks. -/
  | adopt
  /-- Keep draining the admitted provider execution to completion while
  advancing the inference visibility witness to the newer generation. -/
  | drainAdmitted
  /-- Observe the next active generation until the reconcile wait bound
  expires. -/
  | wait
  /-- No visible runnable selection is available; pause the request in a
  resumable state rather than failing the work or dispatching unauthorized. -/
  | pause
  deriving DecidableEq, Repr

/-- Why an execution parked in `WaitingForBackend`. An ordinary backend outage
stays bound to the claimed backend (`RequestResumeAdmission.claimValid`); a
configuration pause allows resuming on the Agent's current reconciled backend
once a valid configuration is restored. -/
inductive WaitKind where
  | backend
  | configuration
  deriving DecidableEq, Repr

/-- Decision owner for an in-flight request's configuration selection before a
fresh provider-input assembly.

External premises:
- `retainedVisible`, `admittedInferenceVisible`, and
  `replacementInferenceVisible` are native DefraDB reads under the executing
  Agent DID (`Identity.Configuration.providerConfigurationVisible`).
- The control watcher resolves every committed desired-state change into a
  newer active generation (`ControlDebounce.due`).
- A paused request parks in `WaitingForBackend` with `WaitKind.configuration`
  and resumes when the Agent's configuration is runnable again, bounded by the
  request's execution deadline (`RequestBackendWake.fallback`). -/
def decide
    (retainedVisible : Bool)
    (admittedInferenceVisible : Bool)
    (publication : Publication)
    (replacementInferenceVisible : Bool)
    (compatible : Bool)
    (expired : Bool) : Action :=
  if !retainedVisible then
    .pause
  else if admittedInferenceVisible then
    .keep
  else
    match publication with
    | .unavailable => .pause
    | .older | .awaitingProbe => if expired then .pause else .wait
    | .runs =>
        if replacementInferenceVisible then
          if compatible then .adopt else .drainAdmitted
        else if expired then
          .pause
        else
          .wait

/-- Whether a parked request with `kind` may wake on a slot whose backend
equality with the previously bound backend is `sameBackend`. -/
def wakeBackendAllowed (kind : WaitKind) (sameBackend : Bool) : Bool :=
  match kind with
  | .backend => sameBackend
  | .configuration => true

/-- Revoking any retained non-inference document always pauses rather than
refreshing the inference selection underneath an unchanged preamble or toolset. -/
theorem revoked_retained_configuration_always_pauses
    (admittedInferenceVisible : Bool) (publication : Publication)
    (replacementInferenceVisible compatible expired : Bool) :
    decide false admittedInferenceVisible publication
      replacementInferenceVisible compatible expired = .pause := rfl

/-- When retained and admitted inference documents are visible, keep them. -/
theorem admitted_visible_keeps_configuration
    (publication : Publication) (replacementInferenceVisible compatible expired : Bool) :
    decide true true publication replacementInferenceVisible compatible expired = .keep := rfl

/-- The request proceeds to provider assembly (`keep`, `adopt`, or
`drainAdmitted`) only when retained non-inference documents are natively
visible AND either the admitted inference selection or a newer runnable
generation's replacement inference selection is natively visible. -/
theorem proceeds_only_with_visible_selection
    (retainedVisible admittedInferenceVisible : Bool) (publication : Publication)
    (replacementInferenceVisible compatible expired : Bool)
    (h : decide retainedVisible admittedInferenceVisible publication
      replacementInferenceVisible compatible expired ∈ [.keep, .adopt, .drainAdmitted]) :
    retainedVisible = true ∧
      (admittedInferenceVisible = true ∨
        (publication = .runs ∧ replacementInferenceVisible = true)) := by
  cases retainedVisible <;> cases admittedInferenceVisible <;> cases publication <;>
    cases replacementInferenceVisible <;> cases compatible <;> cases expired <;>
    simp_all [decide]

/-- Turn settings are adopted only when retained documents remain visible and a
newer runnable generation has a natively visible compatible inference selection. -/
theorem adopts_only_compatible_visible_runnable_replacement
    (retainedVisible admittedInferenceVisible : Bool) (publication : Publication)
    (replacementInferenceVisible compatible expired : Bool) :
    decide retainedVisible admittedInferenceVisible publication
      replacementInferenceVisible compatible expired = .adopt ↔
      retainedVisible = true ∧ admittedInferenceVisible = false ∧
        publication = .runs ∧ replacementInferenceVisible = true ∧ compatible = true := by
  cases retainedVisible <;> cases admittedInferenceVisible <;> cases publication <;>
    cases replacementInferenceVisible <;> cases compatible <;> cases expired <;>
    simp [decide]

/-- A visible runnable replacement targeting a different provider execution
keeps draining the admitted execution rather than swapping incompatible wires
mid-request. -/
theorem incompatible_visible_replacement_drains_admitted
    (retainedVisible admittedInferenceVisible : Bool) (publication : Publication)
    (replacementInferenceVisible compatible expired : Bool) :
    decide retainedVisible admittedInferenceVisible publication
      replacementInferenceVisible compatible expired = .drainAdmitted ↔
      retainedVisible = true ∧ admittedInferenceVisible = false ∧
        publication = .runs ∧ replacementInferenceVisible = true ∧ compatible = false := by
  cases retainedVisible <;> cases admittedInferenceVisible <;> cases publication <;>
    cases replacementInferenceVisible <;> cases compatible <;> cases expired <;>
    simp [decide]

/-- An active generation that cannot run the Agent pauses immediately rather
than waiting out the reconcile bound or proceeding without authorization. -/
theorem unavailable_agent_pauses_immediately
    (retainedVisible replacementInferenceVisible compatible expired : Bool) :
    decide retainedVisible false .unavailable
      replacementInferenceVisible compatible expired = .pause := by
  cases retainedVisible <;> rfl

/-- Waiting always ends once the reconcile wait bound expires. -/
theorem wait_ends_at_bound
    (retainedVisible admittedInferenceVisible : Bool) (publication : Publication)
    (replacementInferenceVisible compatible : Bool) :
    decide retainedVisible admittedInferenceVisible publication
      replacementInferenceVisible compatible true ≠ .wait := by
  cases retainedVisible <;> cases admittedInferenceVisible <;> cases publication <;>
    cases replacementInferenceVisible <;> cases compatible <;> simp [decide]

/-- A clean switch to a visible runnable generation never pauses or waits when
retained documents stay visible. -/
theorem visible_runnable_switch_proceeds
    (compatible expired : Bool) :
    decide true false .runs true compatible expired ≠ .pause ∧
    decide true false .runs true compatible expired ≠ .wait := by
  cases compatible <;> cases expired <;> simp [decide]

/-- Ordinary backend outages remain fenced to their claimed backend. -/
theorem backend_wait_requires_same_backend (sameBackend : Bool) :
    wakeBackendAllowed .backend sameBackend = sameBackend := rfl

/-- Configuration pauses may resume on the Agent's current reconciled backend. -/
theorem configuration_wait_allows_reconciled_backend (sameBackend : Bool) :
    wakeBackendAllowed .configuration sameBackend = true := rfl

end RuntimeReconcile.InFlightSelection

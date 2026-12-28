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
continues using the old preamble, toolset, or compactor.

When retained documents remain visible:

- If the admitted inference selection is still natively visible, keep it (and
  drain the admitted execution to completion).
- If the admitted inference selection lost visibility, observe the runtime's
  active generation:
  - if a newer generation runs the Agent and its replacement selection is
    natively visible AND its documents are at their current store versions:
    - when the replacement keeps the same provider execution identity (same
      backend, model, provider kind, wire, and endpoint), adopt the replacement
      inference selection and compatible turn settings at the turn boundary;
    - otherwise, do NOT substitute the replacement's visibility for permission
      to send fresh input to the revoked admitted execution; pause the request
      in `WaitingForBackend` (`WaitKind.configuration`) so it resumes cleanly
      on the reconciled generation.
  - if the control watcher has not yet activated a newer generation, or the
    newer generation is waiting on its new backend's first health probe, or
    its cached documents are stale or superseded, wait up to the bounded
    reconcile wait.
  - if the newer generation cannot run the Agent or the wait bound expires
    without a visible current replacement, pause the request in a resumable
    state instead of failing the work or sending with an unverified selection. -/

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
  /-- Observe the next active generation until the reconcile wait bound
  expires. -/
  | wait
  /-- No visible current compatible selection is available for the admitted
  execution; pause the request in a resumable state rather than failing the
  work or dispatching unauthorized. -/
  | pause
  deriving DecidableEq, Repr

/-- Why an execution parked in `WaitingForBackend`. An ordinary backend outage
stays bound to the claimed backend (`RequestResumeAdmission.claimValid`); a
configuration pause allows resuming on the Agent's current reconciled backend
once a valid configuration is restored; a transient store failure (timeout,
caller abandonment, or contention) stays bound to the claimed backend and wakes
only when its exponential backoff is due so an unrelated provider health probe
cannot bypass store backoff; a graceful shutdown parks an owned execution whose
provider sources are durably closed and whose foreground tools are idle, allows
resuming on the Agent's current reconciled backend after restart so a config
change across restart never strands the session, and wakes as soon as a
restarted runtime observes a healthy backend or the fallback deadline arrives. -/
inductive WaitKind where
  | backend
  | configuration
  | store
  | shutdown
  deriving DecidableEq, Repr

/-- Why a non-completing, non-interrupted owned request execution stopped. -/
inductive OwnedWorkFailure where
  | backendUnavailable
  | configurationUnavailable
  | transientStore
  | gracefulShutdown
  | permanent
  deriving DecidableEq, Repr

/-- How the agent daemon settles a non-completing, non-interrupted owned request
execution. -/
inductive OwnedWorkAction where
  | ownershipLost
  | drainFailed
  | parkBackend
  | parkConfiguration
  | parkStore
  | parkShutdown
  | fail
  deriving DecidableEq, Repr

/-- What the daemon observes on a terminal `LoopStreamError` when finishing an
inference stream: a loop availability verdict, a steering publication failure
(preserving whether its typed source is a transient store error), a post-turn
natural-finish failure (after the final assistant reply is already durable), a
capture refusal that parks on the store, any other transient store failure on
the stream error chain, or a permanent stream failure. -/
inductive StreamErrorKind where
  | backendUnavailable
  | configurationUnavailable
  | steeringPublicationTransientStore
  | steeringPublicationPermanent
  | naturalFinishTransientStore
  | captureTransientStore
  | genericTransientStore
  | other
  deriving DecidableEq, Repr

/-- Decision owner for an in-flight request's configuration selection before a
fresh provider-input assembly.

External premises:
- `retainedVisible`, `admittedInferenceVisible`, and
  `replacementInferenceVisible` are native DefraDB reads under the executing
  Agent DID (`Identity.Configuration.providerConfigurationVisible`).
- `replacementCurrent` is the native composite-version check on the replacement
  generation's selected documents (`SelectedConfiguration::check_current`).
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
    (replacementCurrent : Bool)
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
        if replacementInferenceVisible && replacementCurrent then
          if compatible then .adopt else .pause
        else if expired then
          .pause
        else
          .wait

/-- Whether a parked request with `kind` may wake on a slot whose backend
equality with the previously bound backend is `sameBackend`. -/
def wakeBackendAllowed (kind : WaitKind) (sameBackend : Bool) : Bool :=
  match kind with
  | .backend | .store => sameBackend
  | .configuration | .shutdown => true

/-- Whether a parked request of `kind` is ready to wake, given whether this
check runs at claim time (`atClaim = true`, against the reconciled target
backend) or during the watcher scan (`atClaim = false`, against the previously
bound backend), whether its exponential backoff (`retry_at`) is due, whether a
backend health observation newer than `wait_started_at` arrived
(`freshHealthy`), and whether any healthy observation for the backend exists
(`healthyPresent`). A `store` wait wakes only when its backoff is due so an
unrelated provider health probe cannot bypass store backoff. A `configuration`
wait wakes on a stale `healthyPresent` only at claim time so a configuration
pause on an already-healthy backend cannot spin in a tight watcher wake/re-park
loop. A `shutdown` wait wakes immediately on any healthy backend observation
(or when `due`) because the stopping runtime stops dispatching on shutdown and
the restarted runtime should resume parked work without waiting out backoff. -/
def wakeReady (kind : WaitKind) (atClaim due freshHealthy healthyPresent : Bool) : Bool :=
  match kind with
  | .backend => due || freshHealthy
  | .configuration => due || freshHealthy || (atClaim && healthyPresent)
  | .store => due
  | .shutdown => due || freshHealthy || healthyPresent

/-- When an already-parked request parks again, an earlier wait that permitted
reconciliation onto a new backend (`configuration` or `shutdown`) remains
sticky whenever the next wait kind would otherwise re-fence to the original
claim's backend, so resume admission (`RequestResumeAdmission.claimValid`)
still permits the reconciled backend. Otherwise the new park reason governs
wake timing. -/
def mergeWaitKind (previousWasConfiguration : Bool) (next : WaitKind) : WaitKind :=
  if previousWasConfiguration && !wakeBackendAllowed next false then .configuration else next

/-- Decides how the agent daemon settles a non-completing, non-interrupted
owned request execution. A shutdown drain failure leaves durable recovery to the
lease; lost execution ownership never overwrites the revoking owner's terminal;
transient backend, configuration, store failures, and graceful shutdown park
the request in `WaitingForBackend` so it resumes from durable state rather than
failing (while `Runtime.ParkOutcome.parkDisposition` fails honestly if parking
is refused, such as when a foreground tool is active); only a permanent failure
ends the request. -/
def ownedWorkFailureAction
    (shutdownDrainFailed : Bool)
    (ownershipLost : Bool)
    (failure : OwnedWorkFailure) : OwnedWorkAction :=
  if shutdownDrainFailed then
    .drainFailed
  else if ownershipLost then
    .ownershipLost
  else
    match failure with
    | .backendUnavailable => .parkBackend
    | .configurationUnavailable => .parkConfiguration
    | .transientStore => .parkStore
    | .gracefulShutdown => .parkShutdown
    | .permanent => .fail

/-- Classifies a terminal `LoopStreamError` into the `OwnedWorkFailure` settled
by `ownedWorkFailureAction`. A steering publication failure or generic pre-finish
stream error whose typed source is a transient store error classifies as
`transientStore` (`parkStore`). A transient store error after the final assistant
turn has already committed (`naturalFinishTransientStore`) must not park and
re-dispatch `RETRY_CONTINUATION` (which would emit a duplicate assistant reply);
permanent failures always classify as `permanent` (`fail`). -/
def classifyStreamError (kind : StreamErrorKind) : OwnedWorkFailure :=
  match kind with
  | .backendUnavailable => .backendUnavailable
  | .configurationUnavailable => .configurationUnavailable
  | .steeringPublicationTransientStore => .transientStore
  | .steeringPublicationPermanent => .permanent
  | .naturalFinishTransientStore => .permanent
  | .captureTransientStore => .transientStore
  | .genericTransientStore => .transientStore
  | .other => .permanent

theorem steering_publication_transient_store_parks :
    ownedWorkFailureAction false false (classifyStreamError .steeringPublicationTransientStore) =
      .parkStore := rfl

theorem steering_publication_permanent_fails :
    ownedWorkFailureAction false false (classifyStreamError .steeringPublicationPermanent) =
      .fail := rfl

theorem natural_finish_transient_store_does_not_park :
    ownedWorkFailureAction false false (classifyStreamError .naturalFinishTransientStore) =
      .fail := rfl

theorem generic_transient_store_parks :
    ownedWorkFailureAction false false (classifyStreamError .genericTransientStore) =
      .parkStore := rfl

/-- Revoking any retained non-inference document always pauses rather than
refreshing the inference selection underneath an unchanged preamble, toolset,
or compactor. -/
theorem revoked_retained_configuration_always_pauses
    (admittedInferenceVisible : Bool) (publication : Publication)
    (replacementInferenceVisible replacementCurrent compatible expired : Bool) :
    decide false admittedInferenceVisible publication
      replacementInferenceVisible replacementCurrent compatible expired = .pause := rfl

/-- When retained and admitted inference documents are visible, keep them. -/
theorem admitted_visible_keeps_configuration
    (publication : Publication)
    (replacementInferenceVisible replacementCurrent compatible expired : Bool) :
    decide true true publication
      replacementInferenceVisible replacementCurrent compatible expired = .keep := rfl

/-- The request proceeds to provider assembly (`keep` or `adopt`) only when
retained non-inference documents are natively visible AND the exact execution
being dispatched is authorized: either the admitted inference selection is
still natively visible (`keep`), or a newer runnable generation has a natively
visible, version-current, compatible replacement (`adopt`). -/
theorem proceeds_only_with_visible_selection
    (retainedVisible admittedInferenceVisible : Bool) (publication : Publication)
    (replacementInferenceVisible replacementCurrent compatible expired : Bool)
    (h : decide retainedVisible admittedInferenceVisible publication
      replacementInferenceVisible replacementCurrent compatible expired ∈ [.keep, .adopt]) :
    retainedVisible = true ∧
      ((decide retainedVisible admittedInferenceVisible publication
          replacementInferenceVisible replacementCurrent compatible expired = .keep ∧
        admittedInferenceVisible = true) ∨
       (decide retainedVisible admittedInferenceVisible publication
          replacementInferenceVisible replacementCurrent compatible expired = .adopt ∧
        publication = .runs ∧ replacementInferenceVisible = true ∧
        replacementCurrent = true ∧ compatible = true)) := by
  cases retainedVisible <;> cases admittedInferenceVisible <;> cases publication <;>
    cases replacementInferenceVisible <;> cases replacementCurrent <;>
    cases compatible <;> cases expired <;>
    simp_all [decide]

/-- Turn settings are adopted only when retained documents remain visible and a
newer runnable generation has a natively visible, version-current, compatible
inference selection. -/
theorem adopts_only_compatible_current_visible_replacement
    (retainedVisible admittedInferenceVisible : Bool) (publication : Publication)
    (replacementInferenceVisible replacementCurrent compatible expired : Bool) :
    decide retainedVisible admittedInferenceVisible publication
      replacementInferenceVisible replacementCurrent compatible expired = .adopt ↔
      retainedVisible = true ∧ admittedInferenceVisible = false ∧
        publication = .runs ∧ replacementInferenceVisible = true ∧
        replacementCurrent = true ∧ compatible = true := by
  cases retainedVisible <;> cases admittedInferenceVisible <;> cases publication <;>
    cases replacementInferenceVisible <;> cases replacementCurrent <;>
    cases compatible <;> cases expired <;>
    simp [decide]

/-- An incompatible replacement never authorizes continuing to send fresh input
to a revoked admitted execution; it pauses so the request can resume cleanly on
the reconciled generation. -/
theorem incompatible_revoked_replacement_pauses
    (retainedVisible replacementInferenceVisible replacementCurrent expired : Bool) :
    decide retainedVisible false .runs
      replacementInferenceVisible replacementCurrent false expired ≠ .adopt ∧
    decide retainedVisible false .runs
      replacementInferenceVisible replacementCurrent false expired ≠ .keep := by
  cases retainedVisible <;> cases replacementInferenceVisible <;>
    cases replacementCurrent <;> cases expired <;> simp [decide]

/-- A stale replacement generation (where a document was edited in place after
the snapshot was built) is never adopted; the executor waits for a fresh
generation or pauses at the bound. -/
theorem stale_replacement_never_adopted
    (retainedVisible admittedInferenceVisible : Bool) (publication : Publication)
    (replacementInferenceVisible compatible expired : Bool) :
    decide retainedVisible admittedInferenceVisible publication
      replacementInferenceVisible false compatible expired ≠ .adopt := by
  cases retainedVisible <;> cases admittedInferenceVisible <;> cases publication <;>
    cases replacementInferenceVisible <;> cases compatible <;> cases expired <;>
    simp [decide]

/-- An active generation that cannot run the Agent pauses immediately rather
than waiting out the reconcile bound or proceeding without authorization. -/
theorem unavailable_agent_pauses_immediately
    (retainedVisible replacementInferenceVisible replacementCurrent compatible expired : Bool) :
    decide retainedVisible false .unavailable
      replacementInferenceVisible replacementCurrent compatible expired = .pause := by
  cases retainedVisible <;> rfl

/-- Waiting always ends once the reconcile wait bound expires. -/
theorem wait_ends_at_bound
    (retainedVisible admittedInferenceVisible : Bool) (publication : Publication)
    (replacementInferenceVisible replacementCurrent compatible : Bool) :
    decide retainedVisible admittedInferenceVisible publication
      replacementInferenceVisible replacementCurrent compatible true ≠ .wait := by
  cases retainedVisible <;> cases admittedInferenceVisible <;> cases publication <;>
    cases replacementInferenceVisible <;> cases replacementCurrent <;>
    cases compatible <;> simp [decide]

/-- Ordinary backend outages remain fenced to their claimed backend. -/
theorem backend_wait_requires_same_backend (sameBackend : Bool) :
    wakeBackendAllowed .backend sameBackend = sameBackend := rfl

/-- Configuration pauses may resume on the Agent's current reconciled backend. -/
theorem configuration_wait_allows_reconciled_backend (sameBackend : Bool) :
    wakeBackendAllowed .configuration sameBackend = true := rfl

/-- Store-pressure pauses remain fenced to their claimed backend. -/
theorem store_wait_requires_same_backend (sameBackend : Bool) :
    wakeBackendAllowed .store sameBackend = sameBackend := rfl

/-- Graceful-shutdown pauses may resume on the Agent's current reconciled backend. -/
theorem shutdown_wait_allows_reconciled_backend (sameBackend : Bool) :
    wakeBackendAllowed .shutdown sameBackend = true := rfl

/-- Store-pressure pauses wake only when their exponential backoff is due. -/
theorem store_wait_wakes_only_when_due (atClaim due freshHealthy healthyPresent : Bool) :
    wakeReady .store atClaim due freshHealthy healthyPresent = due := rfl

/-- Graceful-shutdown pauses wake immediately once the restarted runtime observes
a healthy backend, without waiting for fallback backoff. -/
theorem shutdown_wait_wakes_on_healthy_backend (atClaim due freshHealthy : Bool) :
    wakeReady .shutdown atClaim due freshHealthy true = true := by
  cases due <;> cases freshHealthy <;> rfl

/-- Every wait kind wakes once its exponential backoff is due. -/
theorem due_always_wakes (kind : WaitKind) (atClaim freshHealthy healthyPresent : Bool) :
    wakeReady kind atClaim true freshHealthy healthyPresent = true := by
  cases kind <;> rfl

/-- The watcher scan does not wake a configuration pause on a stale healthy
observation of the already-bound backend. -/
theorem configuration_watcher_ignores_stale_health :
    wakeReady .configuration false false false true = false := rfl

/-- At claim time, a configuration pause may wake on a healthy reconciled backend. -/
theorem configuration_claim_wakes_on_healthy_target :
    wakeReady .configuration true false false true = true := rfl

/-- An earlier rebindable wait remains rebindable across re-parking. -/
theorem configuration_wait_is_sticky (next : WaitKind) :
    wakeBackendAllowed (mergeWaitKind true next) false = true := by
  cases next <;> rfl

/-- Without an earlier configuration wait, re-parking adopts the new wait kind. -/
theorem non_configuration_wait_keeps_next_kind (next : WaitKind) :
    mergeWaitKind false next = next := rfl

/-- A transient store failure never marks an owned request failed. -/
theorem transient_store_failure_never_fails_owned_work
    (shutdownDrainFailed ownershipLost : Bool) :
    ownedWorkFailureAction shutdownDrainFailed ownershipLost .transientStore ≠ .fail := by
  cases shutdownDrainFailed <;> cases ownershipLost <;> decide

/-- A live owned execution meeting a transient store failure parks in a store wait. -/
theorem transient_store_failure_parks_owned_work_for_store :
    ownedWorkFailureAction false false .transientStore = .parkStore := rfl

/-- A graceful shutdown never marks an owned request permanently failed at settlement. -/
theorem graceful_shutdown_never_fails_owned_work
    (shutdownDrainFailed ownershipLost : Bool) :
    ownedWorkFailureAction shutdownDrainFailed ownershipLost .gracefulShutdown ≠ .fail := by
  cases shutdownDrainFailed <;> cases ownershipLost <;> decide

/-- A live owned execution caught by graceful shutdown after a confirmed drain
parks in a shutdown wait so the next process resumes it. -/
theorem graceful_shutdown_parks_owned_work :
    ownedWorkFailureAction false false .gracefulShutdown = .parkShutdown := rfl

/-- Only a permanent failure while the execution still owns its lease ends the request. -/
theorem only_permanent_failure_ends_owned_work
    (shutdownDrainFailed ownershipLost : Bool) (failure : OwnedWorkFailure) :
    ownedWorkFailureAction shutdownDrainFailed ownershipLost failure = .fail ↔
      shutdownDrainFailed = false ∧ ownershipLost = false ∧ failure = .permanent := by
  cases shutdownDrainFailed <;> cases ownershipLost <;> cases failure <;>
    simp [ownedWorkFailureAction]

end RuntimeReconcile.InFlightSelection

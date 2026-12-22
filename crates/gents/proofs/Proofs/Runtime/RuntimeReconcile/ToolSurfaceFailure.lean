import Proofs.Store.AccessClassification
import Proofs.Runtime.RuntimeReconcile.SurfacePublication

/-! How the runtime handles a failure while resolving or building an agent's
tool surface (resolving its tier, resolving MCP/plugin bindings, building its
tools, or building a slot worker).

A transient store failure (timeout, contention, rollback, abandoned operation)
is never turned into a reduced/clamped tool surface and never consumes the
startup build-failure budget or permanently demotes the agent: startup retries
while waiting on the store, slot workers retry without demoting, and the
control watcher keeps the previous active generation and retries even after its
settle window has elapsed. A plugin store held by an installer follows the
bounded publication-busy path. A permanent failure makes the agent unavailable
so its requests fail visibly with that reason rather than running with a
silently reduced tool set. -/

namespace RuntimeReconcile.ToolSurfaceFailure

/-- Classification of an error raised while resolving or building an agent's
tool surface, from the store's own transient classifier
(`AccessClassification.StoreTransientClass`) and the plugin store's busy
classifier. -/
inductive SurfaceErrorKind where
  | transientStore
  | publicationBusy
  | permanent
  deriving DecidableEq, Repr

/-- Derive the tool-surface error kind from the store transient class and
whether the plugin store is held by an installer. A transient store failure
always stays transient; a non-transient error that is not publication-busy is
permanent. -/
def classifyError (storeClass : AccessClassification.StoreTransientClass)
    (publicationBusy : Bool) : SurfaceErrorKind :=
  if storeClass.isTransient then .transientStore
  else if publicationBusy then .publicationBusy
  else .permanent

/-- What the runtime does when resolving or building an agent's tool surface
fails:
- `retryWaiting`: abort the snapshot build without demoting or clamping the
  agent, keep any previous active generation, and retry.
- `demoteTransientPublication`: demote with the transient publication-busy
  marker so the publication epoch bounds the wait and recovery wakes on release.
- `refusePermanent`: demote the agent as unavailable so its requests fail
  visibly with that reason; never run the agent with a reduced tool set. -/
inductive SurfaceFailureAction where
  | retryWaiting
  | demoteTransientPublication
  | refusePermanent
  deriving DecidableEq, Repr

def surfaceFailureAction : SurfaceErrorKind → SurfaceFailureAction
  | .transientStore => .retryWaiting
  | .publicationBusy => .demoteTransientPublication
  | .permanent => .refusePermanent

/-- Observation from resolving an agent's tier (`resolve_agent_tier`) combined
with its document's tenant scope: either the store answered (node-admin or
tenant-bounded) or the lookup failed with a classified `SurfaceErrorKind`. -/
inductive TierLookupObservation where
  | resolvedNodeAdmin
  | resolvedTenantBounded
  | failedTransientStore
  | failedPublicationBusy
  | failedPermanent
  deriving DecidableEq, Repr

/-- The effective surface admission decision produced from a tier lookup:
- `admitFull`: node-admin agent admitted with its configured tool surface.
- `admitTenantClamped`: tenant-bounded agent admitted under `TenantToolsCeiling`.
- `retryWaiting`: transient store error; abort snapshot build and retry without
  clamping or demoting.
- `demoteTransientPublication`: publication-busy demotion.
- `refusePermanent`: permanent error; demote agent as unavailable so requests
  fail visibly rather than running with a clamped/reduced surface. -/
inductive EffectiveSurfaceDecision where
  | admitFull
  | admitTenantClamped
  | retryWaiting
  | demoteTransientPublication
  | refusePermanent
  deriving DecidableEq, Repr

def observationOfError : SurfaceErrorKind → TierLookupObservation
  | .transientStore => .failedTransientStore
  | .publicationBusy => .failedPublicationBusy
  | .permanent => .failedPermanent

def decideTierLookup : TierLookupObservation → EffectiveSurfaceDecision
  | .resolvedNodeAdmin => .admitFull
  | .resolvedTenantBounded => .admitTenantClamped
  | .failedTransientStore => .retryWaiting
  | .failedPublicationBusy => .demoteTransientPublication
  | .failedPermanent => .refusePermanent

/-- Whether the control watcher retries a failed reconcile resolve: reuses
`SurfacePublication.retryAfterFailure` and additionally retries when the
resolve failed on a transient store error (even after the settle window elapsed
during a slow store timeout). -/
def retryReconcileResolve (settling recoveryPending transientStore : Bool) : Bool :=
  RuntimeReconcile.SurfacePublication.retryAfterFailure settling recoveryPending || transientStore

/-- Whether a slot build failure consumes the startup build-failure budget
(and can demote/park the slot). Transient store failures retry without
consuming the budget or rejecting requests. -/
def slotFailureConsumesBudget (transientStore : Bool) : Bool :=
  !transientStore

theorem transient_store_failure_always_retries_waiting
    (storeClass : AccessClassification.StoreTransientClass)
    (publicationBusy : Bool)
    (h : storeClass.isTransient = true) :
    surfaceFailureAction (classifyError storeClass publicationBusy) = .retryWaiting := by
  cases storeClass <;> cases publicationBusy <;>
    simp_all [classifyError, surfaceFailureAction,
      AccessClassification.StoreTransientClass.isTransient]

theorem permanent_failure_always_refuses_visibly :
    surfaceFailureAction (classifyError .notTransient false) = .refusePermanent := rfl

theorem publication_busy_demotes_transiently_when_not_store_transient :
    surfaceFailureAction (classifyError .notTransient true) = .demoteTransientPublication := rfl

theorem transient_store_error_never_demotes_or_refuses
    (storeClass : AccessClassification.StoreTransientClass)
    (publicationBusy : Bool)
    (h : storeClass.isTransient = true) :
    surfaceFailureAction (classifyError storeClass publicationBusy) ≠ .refusePermanent ∧
      surfaceFailureAction (classifyError storeClass publicationBusy) ≠ .demoteTransientPublication := by
  rw [transient_store_failure_always_retries_waiting storeClass publicationBusy h]
  decide

theorem failed_tier_lookup_never_admits_clamped_or_full (kind : SurfaceErrorKind) :
    decideTierLookup (observationOfError kind) ≠ .admitTenantClamped ∧
      decideTierLookup (observationOfError kind) ≠ .admitFull := by
  cases kind <;> decide

theorem resolved_tenant_always_clamps :
    decideTierLookup .resolvedTenantBounded = .admitTenantClamped := rfl

theorem resolved_node_admin_admits_full :
    decideTierLookup .resolvedNodeAdmin = .admitFull := rfl

theorem transient_tier_failure_retries_waiting
    (storeClass : AccessClassification.StoreTransientClass)
    (publicationBusy : Bool)
    (h : storeClass.isTransient = true) :
    decideTierLookup (observationOfError (classifyError storeClass publicationBusy)) = .retryWaiting := by
  cases storeClass <;> cases publicationBusy <;>
    simp_all [classifyError, observationOfError, decideTierLookup,
      AccessClassification.StoreTransientClass.isTransient]

theorem permanent_tier_failure_refuses_visibly :
    decideTierLookup (observationOfError (classifyError .notTransient false)) = .refusePermanent := rfl

theorem transient_store_resolve_failure_always_retries_even_after_settle
    (settling recoveryPending : Bool) :
    retryReconcileResolve settling recoveryPending true = true := by
  cases settling <;> cases recoveryPending <;> rfl

theorem retry_reconcile_resolve_extends_surface_publication
    (settling recoveryPending : Bool) :
    retryReconcileResolve settling recoveryPending false =
      RuntimeReconcile.SurfacePublication.retryAfterFailure settling recoveryPending := by
  cases settling <;> cases recoveryPending <;> rfl

theorem transient_slot_failure_never_consumes_budget :
    slotFailureConsumesBudget true = false := rfl

theorem permanent_slot_failure_consumes_budget :
    slotFailureConsumesBudget false = true := rfl

end RuntimeReconcile.ToolSurfaceFailure

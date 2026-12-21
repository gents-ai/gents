import Proofs.Store.AccessClassification

/-! How the runtime handles a failure while resolving or building an agent's
tool surface (resolving its tier, resolving MCP/plugin bindings, or building
its tools).

A transient store failure (timeout, contention, rollback, abandoned operation)
is never turned into a reduced/clamped tool surface and never permanently
demotes the agent: startup retries while waiting on the store, and the control
watcher keeps the previous active generation and retries even after its settle
window has elapsed. A plugin store held by an installer follows the bounded
publication-busy path. A permanent failure makes the agent unavailable so its
requests fail visibly with that reason rather than running with a silently
reduced tool set. -/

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

/-- Whether the runtime may run an agent with a silently reduced/clamped tool
surface after a failure while resolving or building its tool surface: never. -/
def runsReducedSurface (_kind : SurfaceErrorKind) : Bool := false

/-- Whether the control watcher retries a failed reconcile resolve: while the
change is still settling, while a recovery is pending, or when the resolve
failed on a transient store error (even after the settle window elapsed during
a slow store timeout). -/
def retryReconcileResolve (settling recoveryPending transientStore : Bool) : Bool :=
  settling || recoveryPending || transientStore

/-- Whether a parked slot asks the control watcher for automatic recovery: when
its last build failed on a held plugin store or a transient store failure. -/
def slotParksForRecovery (publicationBusy transientStore : Bool) : Bool :=
  publicationBusy || transientStore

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

theorem no_surface_failure_ever_runs_reduced_surface (kind : SurfaceErrorKind) :
    runsReducedSurface kind = false := rfl

theorem transient_store_error_never_demotes_or_refuses
    (storeClass : AccessClassification.StoreTransientClass)
    (publicationBusy : Bool)
    (h : storeClass.isTransient = true) :
    surfaceFailureAction (classifyError storeClass publicationBusy) ≠ .refusePermanent ∧
      surfaceFailureAction (classifyError storeClass publicationBusy) ≠ .demoteTransientPublication := by
  rw [transient_store_failure_always_retries_waiting storeClass publicationBusy h]
  decide

theorem transient_store_resolve_failure_always_retries_even_after_settle
    (settling recoveryPending : Bool) :
    retryReconcileResolve settling recoveryPending true = true := by
  cases settling <;> cases recoveryPending <;> rfl

theorem transient_store_slot_park_requests_recovery (publicationBusy : Bool) :
    slotParksForRecovery publicationBusy true = true := by
  cases publicationBusy <;> rfl

end RuntimeReconcile.ToolSurfaceFailure

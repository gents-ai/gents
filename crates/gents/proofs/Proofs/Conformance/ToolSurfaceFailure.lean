import Proofs.Runtime.RuntimeReconcile.ToolSurfaceFailure
import Proofs.Conformance.Family
import Proofs.Conformance.Functions.Store

namespace Conformance.ToolSurfaceFailure

open Lean RuntimeReconcile.ToolSurfaceFailure

deriving instance ToJson for
  SurfaceErrorKind,
  SurfaceFailureAction,
  TierLookupObservation,
  EffectiveSurfaceDecision

attribute [conformance_function]
  classifyError
  surfaceFailureAction
  decideTierLookup
  retryReconcileResolve
  slotFailureConsumesBudget

end Conformance.ToolSurfaceFailure

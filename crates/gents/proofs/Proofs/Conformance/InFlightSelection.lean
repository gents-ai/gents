import Proofs.Runtime.RuntimeReconcile.InFlightSelection
import Proofs.Conformance.Family

namespace Conformance.InFlightSelection

open Lean RuntimeReconcile.InFlightSelection

deriving instance ToJson for Publication, Action, WaitKind, OwnedWorkFailure, OwnedWorkAction,
  StreamErrorKind

attribute [conformance_function]
  RuntimeReconcile.InFlightSelection.decide
  RuntimeReconcile.InFlightSelection.wakeBackendAllowed
  RuntimeReconcile.InFlightSelection.wakeReady
  RuntimeReconcile.InFlightSelection.mergeWaitKind
  RuntimeReconcile.InFlightSelection.ownedWorkFailureAction
  RuntimeReconcile.InFlightSelection.classifyStreamError

end Conformance.InFlightSelection

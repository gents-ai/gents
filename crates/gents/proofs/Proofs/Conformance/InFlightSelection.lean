import Proofs.Runtime.RuntimeReconcile.InFlightSelection
import Proofs.Conformance.Family

namespace Conformance.InFlightSelection

open Lean RuntimeReconcile.InFlightSelection

deriving instance ToJson for Publication, Action, WaitKind

attribute [conformance_function]
  RuntimeReconcile.InFlightSelection.decide
  RuntimeReconcile.InFlightSelection.wakeBackendAllowed

end Conformance.InFlightSelection

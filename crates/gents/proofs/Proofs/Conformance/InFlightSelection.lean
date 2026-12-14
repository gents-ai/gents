import Proofs.Runtime.RuntimeReconcile.InFlightSelection
import Proofs.Conformance.Family

namespace Conformance.InFlightSelection

open Lean RuntimeReconcile.InFlightSelection

deriving instance ToJson for Publication, Action

attribute [conformance_function] RuntimeReconcile.InFlightSelection.decide

end Conformance.InFlightSelection

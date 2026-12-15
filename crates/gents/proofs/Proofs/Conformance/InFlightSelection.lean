import Proofs.Runtime.RuntimeReconcile.InFlightSelection
import Proofs.Conformance.ToolRebinding

namespace Conformance.InFlightSelection

open Lean RuntimeReconcile.InFlightSelection

deriving instance ToJson for Answer

attribute [conformance_function] answer

end Conformance.InFlightSelection

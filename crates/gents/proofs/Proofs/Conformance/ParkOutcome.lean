import Proofs.Runtime.ParkOutcome
import Proofs.Conformance.Family

namespace Conformance.ParkOutcome

open Lean

attribute [conformance_function]
  Runtime.ParkOutcome.parkDisposition
  Runtime.ParkOutcome.shutdownParkErrorAction

end Conformance.ParkOutcome

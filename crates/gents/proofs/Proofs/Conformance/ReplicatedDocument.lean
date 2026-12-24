import Proofs.Store.Identity.ReplicatedDocument
import Proofs.Conformance.Family

namespace Identity.ReplicatedDocument

deriving instance Lean.ToJson for Collection

attribute [conformance_function] keeps

end Identity.ReplicatedDocument

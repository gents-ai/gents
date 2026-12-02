import Proofs.Store.Identity.KeyedProjection
import Proofs.Conformance.Family

namespace Identity.KeyedProjection

deriving instance Lean.ToJson for MutationCollection, ProjectionMode

attribute [conformance_function] projectionMode

end Identity.KeyedProjection

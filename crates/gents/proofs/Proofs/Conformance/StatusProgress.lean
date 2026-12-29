import Proofs.Clients.StatusProgress
import Proofs.Conformance.Family

namespace StatusProgress

deriving instance Lean.ToJson for ProgressSource

attribute [conformance_function] activityObserved
attribute [conformance_function] reportedProgress

end StatusProgress

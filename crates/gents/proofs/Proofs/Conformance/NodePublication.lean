import Proofs.Store.Identity.NodePublication
import Proofs.Conformance.Family
import Proofs.Conformance.UserDelegation

namespace Identity.NodePublication

deriving instance Lean.ToJson for Publication, Root, EnrollmentRequest, Answer

attribute [conformance_function] publication enrollmentRoot enrollment

end Identity.NodePublication

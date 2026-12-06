import Proofs.Store.TermApproval
import Proofs.Conformance.Family

namespace TermApproval

deriving instance Lean.ToJson for Approvers, Refusal, Next

attribute [conformance_function] approvers afterRefusal

end TermApproval

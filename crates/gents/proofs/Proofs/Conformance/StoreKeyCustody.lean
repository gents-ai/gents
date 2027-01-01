import Proofs.Store.StoreKeyCustody
import Proofs.Conformance.Family

namespace StoreKeyCustody

deriving instance Lean.ToJson for Outcome, KeyFile, Step, PrincipalAction, Publication

attribute [conformance_function] prepare resume load principal publication

end StoreKeyCustody

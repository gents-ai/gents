import Proofs.P2P.Operations
import Proofs.P2P.PeerAdmission
import Proofs.Conformance.Family

namespace PeerOperations

attribute [conformance_function] pairingReplicating

end PeerOperations

namespace PeerAdmission

deriving instance Lean.ToJson for Standing, Admission, Predecessor, Session, Action

attribute [conformance_function] decide recordsReceipt continuesGeneration

end PeerAdmission

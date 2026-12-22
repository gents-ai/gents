import Proofs.P2P.BroadcastGating
import Proofs.Conformance.Family
import Proofs.Conformance.NodePublication

namespace P2pBroadcastGating

deriving instance Lean.ToJson for TransportMode, BroadcastActivity

attribute [conformance_function] activity writesPeerRecord

end P2pBroadcastGating

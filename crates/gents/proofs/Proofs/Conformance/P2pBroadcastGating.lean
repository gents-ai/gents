import Proofs.P2P.BroadcastGating
import Proofs.Conformance.Family

namespace P2pBroadcastGating

deriving instance Lean.ToJson for TransportMode, BroadcastActivity

attribute [conformance_function] decide

end P2pBroadcastGating

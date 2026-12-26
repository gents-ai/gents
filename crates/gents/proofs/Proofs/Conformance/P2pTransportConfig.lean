import Proofs.Clients.P2pTransportConfig
import Proofs.Conformance.Family

namespace P2pTransportConfig

deriving instance Lean.ToJson for Transport, TransportChoice

attribute [conformance_function] resolve

end P2pTransportConfig

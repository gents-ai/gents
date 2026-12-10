import Proofs.Clients.ClientShell.Attention
import Proofs.Conformance.Family

namespace Attention

deriving instance Lean.ToJson for Turn

attribute [conformance_function] sessionWaits itemWaits

end Attention

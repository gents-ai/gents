import Proofs.Clients.ClientShell.ViewForward
import Proofs.Conformance.Family

namespace ClientShell.ViewForward

deriving instance Lean.ToJson for Forward

attribute [conformance_function] comesForward reopenActs

end ClientShell.ViewForward

import Proofs.Clients.ClientShell.NotifyPermission
import Proofs.Conformance.Family

namespace ClientShell.NotifyPermission

deriving instance Lean.ToJson for Permission, Due

attribute [conformance_function] notifyDue asksSystem

end ClientShell.NotifyPermission

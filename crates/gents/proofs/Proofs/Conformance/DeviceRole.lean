import Proofs.Store.DeviceRole
import Proofs.Conformance.Family

namespace DeviceRole

deriving instance Lean.ToJson for Part, Pending, Start, Settle

attribute [conformance_function] startPart settle

end DeviceRole

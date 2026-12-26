import Proofs.Store.DeviceRole
import Proofs.Conformance.Family

namespace DeviceRole

deriving instance Lean.ToJson for Part, Pending, Start, Settle, RecoveryVoter

attribute [conformance_function] startPart settle activeNeedsRecord mayJournalRecovery

end DeviceRole

import Proofs.Tools.ExternalImport
import Proofs.Conformance.Family

namespace Tools.ExternalImport

deriving instance Lean.ToJson for PathClass, EnvEntryKind, AdmissionDecision,
  CursorStatus, OffsetRelation, HashRelation, SyncAction

attribute [conformance_function] decideSessionAdmission decideEnvAdmission decideSync

end Tools.ExternalImport

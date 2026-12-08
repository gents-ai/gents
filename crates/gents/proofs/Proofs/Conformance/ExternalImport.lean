import Proofs.Tools.ExternalImport
import Proofs.Conformance.Family

namespace Tools.ExternalImport

deriving instance Lean.ToJson for PathClass, EnvEntryKind, AdmissionDecision,
  CursorStatus, OffsetRelation, PrefixRelation, SyncAction

attribute [conformance_function] decideSessionAdmission decideEnvAdmission decideSync
  statMaySkip externalImportReferenceAllowed

end Tools.ExternalImport

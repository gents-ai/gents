import Proofs.Store.DocumentAcpChoice
import Proofs.Conformance.Family

namespace DocumentAcpChoice

deriving instance Lean.ToJson for Provider, Store, Admission, Reopening, Refusal, Reopened,
  PolicyIds, Administrator, Administration, Definer, RecordLayout, RecordCompatibility

attribute [conformance_function] admit reopened policyIds acceptsDeployment initialAdministration
  builtInDefiner recordCompatibility

end DocumentAcpChoice

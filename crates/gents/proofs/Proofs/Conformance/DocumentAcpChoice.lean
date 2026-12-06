import Proofs.Store.DocumentAcpChoice
import Proofs.Conformance.Family

namespace DocumentAcpChoice

deriving instance Lean.ToJson for Provider, Store, Admission, Reopening, Refusal, Reopened,
  PolicyIds, RecordLayout, RecordCompatibility

attribute [conformance_function] admit reopened policyIds acceptsDeployment initialOperatorThreshold
  recordCompatibility

end DocumentAcpChoice

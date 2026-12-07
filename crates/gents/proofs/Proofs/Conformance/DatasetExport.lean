import Proofs.Observe.DatasetExport
import Proofs.Conformance.Family

namespace Observe.DatasetExport

deriving instance Lean.ToJson for ExportRowDecision, SessionEligibility

attribute [conformance_function] decideExportRow decideSessionEligibility

end Observe.DatasetExport

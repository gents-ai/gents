import Proofs.Observe.TraceExport
import Proofs.Conformance.Family

namespace Observe.TraceExport

deriving instance Lean.ToJson for MatchCardinality, LookupDecision

attribute [conformance_function] decideLookup

end Observe.TraceExport

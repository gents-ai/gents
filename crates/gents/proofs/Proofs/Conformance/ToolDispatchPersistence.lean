import Proofs.ToolCalls.ToolDispatch
import Proofs.Conformance.Family

namespace ToolDispatch

deriving instance Lean.ToJson for PersistenceFailure, PersistenceStage, PersistenceAction

attribute [conformance_function] persistenceFailureAction

end ToolDispatch

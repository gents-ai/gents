import Proofs.ToolCalls.ToolDispatch
import Proofs.Conformance.Family

namespace ToolDispatch

deriving instance Lean.ToJson for PersistenceFailure, PersistenceAction

attribute [conformance_function] persistenceFailureAction

end ToolDispatch

import Proofs.Documents.Operations
import Proofs.Documents.SourceWorkspace
import Proofs.Conformance.Family

namespace DocumentOperations

deriving instance Lean.ToJson for Actor, Step, Digest, DeleteOutcome

attribute [conformance_function] deleteOutcome packDataAllowed

end DocumentOperations

namespace SourceWorkspace

deriving instance Lean.ToJson for Kind

end SourceWorkspace

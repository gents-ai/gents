import Proofs.Store.Identity.ConfigurationCreateGates
import Proofs.Conformance.Family

namespace Identity.ConfigurationCreateGates

deriving instance Lean.ToJson for Create

@[conformance_family]
def creation : Conformance.Family Create Bool where
  inputs := parents.flatMap fun (collection, _, _) => actors.map (⟨collection, ·⟩)
  model := admitted

end Identity.ConfigurationCreateGates

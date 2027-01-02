import Proofs.Store.Identity.ConfigurationCreateGates
import Proofs.Conformance.Family

namespace Identity.ConfigurationCreateGates

deriving instance Lean.ToJson for Create

@[conformance_family]
def creation : Conformance.Family Create Bool where
  inputs := parents.flatMap fun (collection, _, _) => actors.map (⟨collection, ·⟩)
  model := admitted

structure PublicationInput where
  collection : String
  canCreate : Bool
  transactional : Bool
  deriving Lean.ToJson

@[conformance_family]
def publication : Conformance.Family PublicationInput Bool where
  inputs := ["InferenceSampling", "InferenceProfile"].flatMap fun collection =>
    [false, true].flatMap fun canCreate =>
      [false, true].map fun transactional => ⟨collection, canCreate, transactional⟩
  model := fun input => requiresPublication input.collection input.canCreate input.transactional

end Identity.ConfigurationCreateGates

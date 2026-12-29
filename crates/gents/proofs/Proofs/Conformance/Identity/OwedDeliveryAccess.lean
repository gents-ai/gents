import Proofs.Store.Identity.OwedDeliveryAccess
import Proofs.Conformance.Family

namespace Conformance.OwedDeliveryAccess

open Lean Identity.Household

structure Input where
  actor : String
  deriving ToJson

/-- Who may file an owed delivery under the Node
(`Identity.OwedDeliveryAccess.only_the_node_key_and_the_node_owner_file_owed_deliveries`). -/
@[conformance_family]
def creation : Family Input Bool where
  inputs := ["runtime-key", "user", "admin", "a", "reader", "unrelated"].map (⟨·⟩)
  model := fun i =>
    gatedCreateAllowed policy Identity.OwedDeliveryAccess.fixture i.actor
      "owed_deliveries" "nodes" "node"

end Conformance.OwedDeliveryAccess

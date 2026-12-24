import Proofs.Store.Identity.AgentChildAccess
import Proofs.Conformance.Family

namespace Conformance.AgentChildAccess

open Lean

structure Input where
  collection : String
  actor : String
  deriving ToJson

/-- Who may file a row of each `agent_children` collection under the Agent
`worker` executes (`Identity.AgentChildAccess.files`). -/
@[conformance_family]
def creation : Family Input Bool where
  inputs := ["CallbackInvocation", "CallbackResult", "EventGroupState"].flatMap fun collection =>
    ["worker", "user", "writer", "reader", "other"].map fun actor => { collection, actor }
  model := fun i => Identity.AgentChildAccess.files i.actor "worker-agent"

end Conformance.AgentChildAccess

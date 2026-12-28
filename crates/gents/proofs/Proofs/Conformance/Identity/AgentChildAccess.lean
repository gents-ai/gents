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
  inputs := ["CallbackInvocation", "CallbackResult", "EventGroupState", "ExternalImportCursor"].flatMap
    fun collection =>
      ["worker", "user", "writer", "reader", "other"].map fun actor => { collection, actor }
  model := fun i => Identity.AgentChildAccess.files i.actor "worker-agent"

structure AccessInput where
  actor : String
  permission : String
  deriving ToJson

/-- Who may read or update a user-created `agent_children` row (such as
`ExternalImportCursor`) under `worker-agent`
(`Identity.AgentChildAccess.accessesSharedChild`). -/
@[conformance_family]
def sharedAccess : Family AccessInput Bool where
  inputs := ["worker", "user", "writer", "reader", "other"].flatMap fun actor =>
    ["read", "update"].map fun permission => { actor, permission }
  model := fun i => Identity.AgentChildAccess.accessesSharedChild i.actor i.permission

end Conformance.AgentChildAccess

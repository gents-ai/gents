import Proofs.Tools.SessionCustody
import Proofs.Conformance.Family

namespace Conformance.SessionCustody

open Lean Tools.SessionCustody

structure RelationChangeInput where
  collection : String
  revoke : Bool
  deriving ToJson

/-- The policy tool's relationship change on the session collection, the
documents beneath a session, the Agent and Node documents and an application
collection, as a grant and as a removal. -/
@[conformance_family]
def relationChange : Family RelationChangeInput Bool where
  inputs := (["AgentSession", "AgentRequest", "AgentMessage", "AgentSessionGoalControl",
      "Agent", "Node", "Skill", "Shipment"].flatMap fun collection =>
    [false, true].map fun revoke => { collection, revoke })
  model := fun i => relationChangeOffered i.collection i.revoke

structure RemovalInput where
  delegatedUser : Bool
  relation : String
  deriving ToJson

@[conformance_family]
def sessionGrant : Family RemovalInput Bool where
  inputs := [false, true].flatMap fun delegatedUser =>
    ["reader", "replier", "working_agent", "parent", "archive"].map fun relation =>
      { delegatedUser, relation }
  model := fun i => sessionGrantRemoval i.delegatedUser i.relation

end Conformance.SessionCustody

import Proofs.Tools.SessionCustody
import Proofs.Conformance.Family

namespace Conformance.SessionCustody

open Lean Tools.SessionCustody

structure RelationChangeInput where
  collection : String
  relation : String
  revoke : Bool
  deriving ToJson

/-- The policy tool's relationship change on the session collection, the
documents beneath a session, a question and its answer, the Agent and Node
documents and an application collection, across session access roles, question
recipient and non-access relations, as a grant and as a removal. -/
@[conformance_family]
def relationChange : Family RelationChangeInput Bool where
  inputs := (["AgentSession", "AgentRequest", "AgentMessage", "AgentSessionGoalControl",
      "Question", "QuestionAnswer", "Agent", "Node", "Skill", "Shipment"].flatMap fun collection =>
    ["reader", "replier", "working_agent", "recipient"].flatMap fun relation =>
      [false, true].map fun revoke => { collection, relation, revoke })
  model := fun i => relationChangeOffered i.collection i.relation i.revoke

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

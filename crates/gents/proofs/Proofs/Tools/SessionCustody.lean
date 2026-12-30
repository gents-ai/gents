import Proofs.Store.Identity.Operations

/-! What the tool surface offers a managed Agent on a session it published
and on a question it asked. -/

namespace Tools.SessionCustody

open Identity.Operations

/-- The policy resource of an `AgentSession` document. -/
def sessionResource : String := "sessions"

/-- The policy resources of a `Question` and a `QuestionAnswer` document. -/
def questionResources : List String := ["questions", "question_answers"]

/-- Whether the policy tool performs a change of `relation` on a document of
`collection`: a grant when `revoke` is false, a removal when it is true.

Decision: a managed Agent never changes any relation on a session document
(neither granting nor revoking `reader`, `replier`, `working_agent`, `parent`
or any other relation) and never deletes a session. Removing a session relation
would hide the Agent's activity from the User it works for, and granting any
session relation (`reader`, `replier`, `working_agent`, etc.) from inside a
managed Agent would let a prompt-injected Agent widen its own session access or
allow an outsider to drive it with full tools. The Agent is the native owner of
a session it publishes (`Identity.DelegatedPublication.commit`,
`Identity.Household.commitAgentSession`), and the native owner holds every
permission on its document, so document ACP admits those changes. The tool
surface therefore offers no operation that makes them: the policy tool refuses
every grant and removal on a document whose policy resource is `sessions`. A
session document is deleted by no Agent-reachable operation (the structure rule
`agent_reachable_surfaces_never_detach_or_delete_a_session`).

Decision: who a question is put to is decided by core alone. The asking Agent
is the native owner of the question and of its answer
(`Identity.QuestionAccess`), so document ACP lets it add or remove a
`recipient` of either, which would let it choose who reads and answers the
question, or take the question from the person it was put to. Filing the
question and claiming its answer are the only writers of that relation, so the
policy tool refuses every relation change, grant and removal, on a document
whose policy resource is one of `questionResources`, leaving every other
document to native authorization. -/
def relationChangeOffered (collection _relation : String) (_revoke : Bool) : Bool :=
  match networkProtocolResource collection with
  | some resource =>
    resource != sessionResource && !questionResources.contains resource
  | none => true

theorem no_session_relation_is_changed_by_agent (collection relation : String) (revoke : Bool)
    (session : networkProtocolResource collection = some sessionResource) :
    relationChangeOffered collection relation revoke = false := by
  simp [relationChangeOffered, session]

theorem agent_session_relations_are_kept :
    relationChangeOffered "AgentSession" "reader" true = false ∧
      relationChangeOffered "AgentSession" "reader" false = false ∧
      relationChangeOffered "AgentSession" "replier" false = false ∧
      relationChangeOffered "AgentSession" "working_agent" false = false ∧
      relationChangeOffered "AgentSession" "working_agent" true = false := by native_decide

theorem no_question_relation_is_changed (collection relation : String) (resource : String)
    (bound : networkProtocolResource collection = some resource)
    (question : resource ∈ questionResources) (revoke : Bool) :
    relationChangeOffered collection relation revoke = false := by
  simp [relationChangeOffered, bound, question]

theorem question_relations_are_cores :
    ["Question", "QuestionAnswer"].all (fun collection =>
      ["recipient", "reader"].all fun relation =>
        [false, true].all fun revoke => !relationChangeOffered collection relation revoke) = true := by
  native_decide

theorem other_changes_stay_with_native_authorization (collection relation : String) (revoke : Bool)
    (other : ∀ resource, networkProtocolResource collection = some resource →
      resource ≠ sessionResource ∧ resource ∉ questionResources) :
    relationChangeOffered collection relation revoke = true := by
  unfold relationChangeOffered
  cases bound : networkProtocolResource collection with
  | none => rfl
  | some resource =>
    have ⟨hnotSession, hnotQuestion⟩ := other resource bound
    simp [hnotSession, hnotQuestion]

theorem other_documents_stay_with_native_authorization :
    relationChangeOffered "Agent" "reader" true = true ∧
      relationChangeOffered "AgentRequest" "reader" true = true ∧
      relationChangeOffered "Shipment" "replier" false = true := by native_decide

/-- A delegated User may withdraw only a per-session reader or replier grant.
The transaction requires verified client authorization. Native ACP decides
whether the User manages the named relation. Neither grant changes the
session's binding or its working Agent. -/
def sessionGrantRemoval (delegatedUser : Bool) (relation : String) : Bool :=
  delegatedUser && (relation == "reader" || relation == "replier")

theorem agent_cannot_withdraw_session_grant (relation : String) :
    sessionGrantRemoval false relation = false := by rfl

theorem session_grant_removal_preserves_binding :
    sessionGrantRemoval true "parent" = false ∧
    sessionGrantRemoval true "working_agent" = false := by decide

end Tools.SessionCustody

import Proofs.Store.Identity.Operations

/-! What the tool surface offers a managed Agent on a session it published
and on a question it asked. -/

namespace Tools.SessionCustody

open Identity.Operations

/-- The policy resource of an `AgentSession` document. -/
def sessionResource : String := "sessions"

/-- The policy resources of a `Question` and a `QuestionAnswer` document. -/
def questionResources : List String := ["questions", "question_answers"]

/-- Whether the policy tool performs a change of one document relationship on
a document of `collection`: a grant when `revoke` is false, a removal when it
is true.

Decision: a managed Agent never detaches a session it published from itself,
never withdraws a relation that carries a User's access to it, and never
deletes it; each would hide the Agent's activity from the User it works for.
The Agent is the native owner of a session it publishes
(`Identity.DelegatedPublication.commit`, `Identity.Household.commitAgentSession`),
and the native owner holds every permission on its document, so document ACP
admits those changes. The tool surface therefore offers no operation that
makes them: the policy tool refuses to remove any relation of a document whose
policy resource is `sessions`, and leaves every other change, grants on a
session included, to native authorization. A session document is deleted by no
Agent-reachable operation (the structure rule
`agent_reachable_surfaces_never_detach_or_delete_a_session`).

Decision: who a question is put to is decided by core alone. The asking Agent
is the native owner of the question and of its answer
(`Identity.QuestionAccess`), so document ACP lets it add or remove a
`recipient` of either, which would let it choose who reads and answers the
question, or take the question from the person it was put to. Filing the
question and claiming its answer are the only writers of that relation, so the
policy tool refuses every relation change, grant and removal, on a document
whose policy resource is one of `questionResources`. -/
def relationChangeOffered (collection : String) (revoke : Bool) : Bool :=
  match networkProtocolResource collection with
  | some resource =>
    !questionResources.contains resource && !(revoke && resource == sessionResource)
  | none => true

theorem no_session_relation_is_removed (collection : String)
    (session : networkProtocolResource collection = some sessionResource) :
    relationChangeOffered collection true = false := by
  simp [relationChangeOffered, session]

theorem agent_session_relations_are_kept :
    relationChangeOffered "AgentSession" true = false := by native_decide

theorem no_question_relation_is_changed (collection : String) (resource : String)
    (bound : networkProtocolResource collection = some resource)
    (question : resource ∈ questionResources) (revoke : Bool) :
    relationChangeOffered collection revoke = false := by
  simp [relationChangeOffered, bound, question]

theorem question_relations_are_cores :
    ["Question", "QuestionAnswer"].all (fun collection =>
      [false, true].all fun revoke => !relationChangeOffered collection revoke) = true := by
  native_decide

theorem other_grants_stay_with_native_authorization (collection : String)
    (other : ∀ resource, networkProtocolResource collection = some resource →
      resource ∉ questionResources) :
    relationChangeOffered collection false = true := by
  unfold relationChangeOffered
  cases bound : networkProtocolResource collection with
  | none => rfl
  | some resource => simp [other resource bound]

theorem other_documents_stay_with_native_authorization :
    relationChangeOffered "Agent" true = true ∧
      relationChangeOffered "AgentRequest" true = true ∧
      relationChangeOffered "Shipment" true = true := by native_decide

end Tools.SessionCustody

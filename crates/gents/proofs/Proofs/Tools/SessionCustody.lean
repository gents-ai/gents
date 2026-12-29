import Proofs.Store.Identity.Operations

/-! What the tool surface offers a managed Agent on a session it published. -/

namespace Tools.SessionCustody

open Identity.Operations

/-- The policy resource of an `AgentSession` document. -/
def sessionResource : String := "sessions"

/-- Whether the policy tool performs a change of `relation` on a document of
`collection`: a grant when `revoke` is false, a removal when it is true.

Decision: a managed Agent never detaches a session it published from itself,
never withdraws a relation that carries a User's access to it, never grants
per-session `reader` or `replier` access on a session, and never deletes a
session. Removing a session relation would hide the Agent's activity from the
User it works for, and granting `reader` or `replier` from inside a managed
Agent would let a prompt-injected Agent widen its own session access or allow
an outsider to drive it through `sessions.reply`. The Agent is the native owner
of a session it publishes (`Identity.DelegatedPublication.commit`,
`Identity.Household.commitAgentSession`), and the native owner holds every
permission on its document, so document ACP admits those changes. The tool
surface therefore offers no operation that makes them: the policy tool refuses
to remove any relation of a document whose policy resource is `sessions` and
refuses to grant `reader` or `replier` on `sessions`, leaving every other
change to native authorization. A session document is deleted by no
Agent-reachable operation (the structure rule
`agent_reachable_surfaces_never_detach_or_delete_a_session`). -/
def relationChangeOffered (collection relation : String) (revoke : Bool) : Bool :=
  !(networkProtocolResource collection == some sessionResource &&
    (revoke || relation == "reader" || relation == "replier"))

theorem no_session_relation_is_removed (collection relation : String)
    (session : networkProtocolResource collection = some sessionResource) :
    relationChangeOffered collection relation true = false := by
  simp [relationChangeOffered, session]

theorem no_session_access_role_is_granted_by_agent (collection : String)
    (session : networkProtocolResource collection = some sessionResource) :
    relationChangeOffered collection "reader" false = false ∧
      relationChangeOffered collection "replier" false = false := by
  simp [relationChangeOffered, session]

theorem agent_session_relations_are_kept :
    relationChangeOffered "AgentSession" "reader" true = false ∧
      relationChangeOffered "AgentSession" "reader" false = false ∧
      relationChangeOffered "AgentSession" "replier" false = false := by native_decide

theorem other_grants_stay_with_native_authorization (collection relation : String)
    (hReader : relation ≠ "reader") (hReplier : relation ≠ "replier") :
    relationChangeOffered collection relation false = true := by
  simp [relationChangeOffered, hReader, hReplier]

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

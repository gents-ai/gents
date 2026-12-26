import Proofs.Store.Identity.AgentMemoryAccess

namespace Identity.AgentChildAccess

open Identity.Household Identity.AgentMemoryAccess

/-- A Node owned by `user` with an administrator `admin`, and two Agents the
user created: `worker-agent` executed by `worker` and `other-agent` executed by
`other`. `writer` may open sessions with `worker-agent` and `reader` reads its
configuration and sessions. -/
def fixture : State :=
  let base : State :=
    { objects := [⟨"nodes", "node", "user"⟩]
    , relations := [⟨"nodes", "node", "administrator", .actor "admin"⟩,
        ⟨"agents", "worker-agent", "session_writer", .actor "writer"⟩,
        ⟨"agents", "worker-agent", "reader", .actor "reader"⟩]
    , enrolled := [] }
  [("worker-agent", "worker"), ("other-agent", "other")].foldl
    (fun state (agentId, executor) =>
      commitAgentCreation state agentId "user" executor "node" "runtime" true) base

/-- Whether `actor` may file a child under `agentId`. -/
def files (actor agentId : String) : Bool :=
  gatedCreateAllowed policy fixture actor "agent_children" "agents" agentId

/-- Decision: a child is filed under an Agent only by the Agent itself or by
whoever administers it. An actor who may only open sessions with the Agent,
one who only reads it, another Agent of the Node and an unrelated actor file none. -/
theorem only_the_agent_and_its_administrators_file_children :
    ["worker", "user", "admin", "writer", "reader", "other", "unrelated"].map
      (files · "worker-agent") = [true, true, true, false, false, false, false] := by
  native_decide

/-- Every unique index of `CallbackInvocation`, `CallbackResult` and
`EventGroupState` holds the gated parent, as the memory collections do, so
`AgentMemoryAccess.other_agents_rows_never_refuse_a_create` and
`a_key_is_taken_only_through_its_agents_gate` hold for them too: `other` files
the key `worker` computes for a delivery only under its own Agent, and
`worker`'s create of that key is admitted. -/
theorem another_author_never_takes_a_childs_key :
    let theirs : IndexedKey := ⟨"idempotency_key", "other-agent", "delivery"⟩
    let ours : IndexedKey := ⟨"idempotency_key", "worker-agent", "delivery"⟩
    createAdmitted fixture [] "other" "agent_children" theirs = true ∧
      createAdmitted fixture [] "other" "agent_children" ours = false ∧
      keyTakenGlobally [theirs] ours = true ∧
      createAdmitted fixture [theirs] "worker" "agent_children" ours = true := by
  native_decide

end Identity.AgentChildAccess

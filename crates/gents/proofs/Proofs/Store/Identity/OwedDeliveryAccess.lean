import Proofs.Store.Identity.AgentMemoryAccess

namespace Identity.OwedDeliveryAccess

open Identity.Household

/-- A Node owned by `user` with an administrator `admin`, an Engineer the user
made a Node administrator, a `runtime_reader`, and one
Agent `a` with a session `s` it works in. The node key `runtime-key` has
published one owed delivery `owed` of a halt `a` performed on `s`, filed under
the Node, for which that key attests. `a` owns `s`, so it is both that delivery's recorded
actor and the identity its redrive runs as (`Hooks.OwedDelivery.owe`); the
plugin whose delivery it is has no identity of its own and acts only as that
runner. -/
def fixture : State :=
  let base : State :=
    { objects := [⟨"nodes", "node", "user"⟩, ⟨"sessions", "s", "a"⟩,
        ⟨"owed_deliveries", "owed", "runtime-key"⟩]
    , relations := [⟨"nodes", "node", "administrator", .actor "admin"⟩,
        ⟨"nodes", "node", "administrator", .actor "engineer"⟩,
        ⟨"nodes", "node", "runtime_reader", .actor "reader"⟩,
        ⟨"nodes", "node", "attestor", .actor "runtime-key"⟩,
        ⟨"sessions", "s", "parent", .object "agents" "a"⟩,
        ⟨"sessions", "s", "working_agent", .actor "a"⟩,
        ⟨"owed_deliveries", "owed", "parent", .object "nodes" "node"⟩]
    , enrolled := [] }
  commitAgentCreation base "a" "user" "a" "node" "runtime" true

def access (actor : String) : Bool × Bool × Bool :=
  (allowed 8 fixture actor "owed_deliveries" "owed" "read",
   allowed 8 fixture actor "owed_deliveries" "owed" "update",
   allowed 8 fixture actor "owed_deliveries" "owed" "delete")

/-- The node key, the record's native owner, is the only actor that updates
or deletes it, and reads it. The creator becomes the owner (`directCreate`),
and the redrive trusts a record only when that owner is the node key
(`forged_record_is_not_runtime_owned`). -/
theorem runtime_key_controls_owed_delivery :
    access "runtime-key" = (true, true, true) := by
  native_decide

/-- Node administration reads the record and nothing more: the Node owner, an
administrator, and an Engineer the user made an administrator read it, and
none of them updates or deletes it. -/
theorem node_administration_reads_owed_delivery :
    ["user", "admin", "engineer"].map access =
      [(true, false, false), (true, false, false), (true, false, false)] := by
  native_decide

/-- An Agent, including the delivery's own recorded actor and runner,
neither reads nor writes the record; nor does the narrow Node reader
(`runtime_reader`) or an unrelated actor. -/
theorem agents_and_non_administrators_cannot_access_owed_delivery :
    ["a", "reader", "stranger"].map access =
      [(false, false, false), (false, false, false), (false, false, false)] := by
  native_decide

/-- Only the node key manages the record's relations: `parent` has no manager
relation, so the Node owner and administrators cannot grant it onward. -/
theorem owed_delivery_relations_are_runtime_managed :
    ["user", "admin", "a"].map (fun actor =>
      mayManage fixture actor ⟨"owed_deliveries", "owed", "parent", .object "nodes" "other"⟩) =
      [false, false, false] ∧
    mayManage fixture "runtime-key"
      ⟨"owed_deliveries", "owed", "parent", .object "nodes" "node"⟩ = true := by
  native_decide

/-- No resource names `owed_deliveries` as a relation type, and none inherits a
permission from it, so a record is never a channel to another document: a
plugin's delivery reaches only what its runner's own grants reach. -/
theorem owed_deliveries_reach_nothing :
    policy.all (fun resource => resource.relations.all (fun relation =>
      relation.types.all (fun type =>
        !(type == "owed_deliveries" || type.startsWith "owed_deliveries->")))) = true := by
  native_decide

/-- The redrive acts on a record only when its native owner is the node key. -/
def runtimeOwned (state : State) (runtime id : String) : Bool :=
  state.objects.any fun object =>
    object.resource == "owed_deliveries" && object.id == id && object.owner == runtime

/-- Decision: a record is filed under a Node only by whoever attests for it,
the Node's own key, and by the Node's owner. An administrator, an Agent, even
the delivery's own runner, and a `runtime_reader` file none. -/
theorem only_the_node_key_and_the_node_owner_file_owed_deliveries :
    ["runtime-key", "user", "admin", "engineer", "a", "reader", "stranger"].map
      (gatedCreateAllowed policy fixture · "owed_deliveries" "nodes" "node") =
      [true, true, false, false, false, false, false] := by
  native_decide

/-- The unique index of the delivery key holds the gated parent, so a record
another actor files under a Node of its own never refuses this Node's
(`AgentMemoryAccess.keyTaken`). -/
theorem another_nodes_record_never_takes_a_delivery_key :
    let theirs : AgentMemoryAccess.IndexedKey := ⟨"delivery_key", "other-node", "halt"⟩
    let ours : AgentMemoryAccess.IndexedKey := ⟨"delivery_key", "node", "halt"⟩
    AgentMemoryAccess.keyTakenGlobally [theirs] ours = true ∧
      AgentMemoryAccess.keyTaken [theirs] ours = false := by
  native_decide

/-- An actor that passes the create gate of a Node owns the document it
creates, so the redrive does not act on it. -/
theorem forged_record_is_not_runtime_owned :
    runtimeOwned (directCreate fixture "a" "owed_deliveries" "forged" true true)
        "runtime-key" "forged" = false ∧
    runtimeOwned fixture "runtime-key" "owed" = true := by
  native_decide

end Identity.OwedDeliveryAccess

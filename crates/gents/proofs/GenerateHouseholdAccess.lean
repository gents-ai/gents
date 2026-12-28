import Proofs.Store.Identity.GrantSets

namespace HouseholdAccess

open Identity.Household

private structure Actor where
  column : String
  did : String
  holder : Identity.GrantSets.Holder

private def recipient (column did : String) (r : Identity.GrantSets.Recipient) : Actor :=
  ⟨column, did, Identity.GrantSets.holderOf (Identity.GrantSets.receives r)⟩

/-- The plugin acts as its runner, as in OwedDeliveryAccess.fixture. The table
uses a live baseline Agent for that runner. Each column has its initial grants
without optional tools or extra direct grants. -/
private def actors : List Actor :=
  let agent := recipient "agent" "agent" .agent
  [recipient "init_user" "user" .initUser,
   ⟨"node_key", "runtime", ⟨false, Identity.GrantSets.nodeRuntimePermissions⟩⟩,
   recipient "engineer" "engineer" .defaultAgent,
   agent, recipient "enrolled_member" "member" .enrolledUser,
   { agent with column := "plugin_as_agent" }]

private def row (fields : List String) (decision : Actor → Bool) : String :=
  String.intercalate "," (fields ++ actors.map fun a => if decision a then "yes" else "no")

private def nativeRows : List String :=
  let changes (name : String) (relation : Identity.GrantSets.Relation) :=
    ["grant", "revoke"].map fun op =>
      row ["NAC", "", "", "", op, name, "ordinary_actor"] fun a =>
        Identity.GrantSets.admits a.holder ⟨relation, op == "revoke", true, false⟩
  row ["NAC", "", "", "", "hold", "admin", ""] (·.holder.admin) ::
    changes "admin" .admin ++ Identity.GrantSets.nativePermissions.flatMap fun p =>
      row ["NAC", "", "", "", "hold", p, ""] (fun a => a.holder.holds p) ::
        changes p (.permission p)

private def objectId (resource : String) : String :=
  if resource == "nodes" then "node" else resource

/-- One object per resource. The catalog supplies the Node owner and its
administrators. The Agent and its session use the publication transitions.
The runtime owns the owed delivery. Other objects have an outside owner.
A parent or create link uses the first declared object type of that relation.
This is a snapshot of Household ACP, before native bypass or application
admission. The separate NAC rows show the native gates for each actor. -/
private def snapshot : State :=
  let base := commitAgentSession
    (commitAgentCreation catalogFixture "agents" "user" "agent" "node" "runtime" true)
    "sessions" "agent" "agents" true
  let extra := policy.filter fun r => !base.objects.any (·.resource == r.name)
  let parents := extra.flatMap fun r => r.relations.filterMap fun rel => do
    guard (rel.name == "parent" || r.create.any (·.1 == rel.name))
    let parent ← rel.types.head?
    return ⟨r.name, r.name, rel.name, .object parent (objectId parent)⟩
  { base with
    objects := base.objects ++ extra.map fun r =>
      ⟨r.name, r.name, if r.name == "owed_deliveries" then "runtime" else "other"⟩
    relations := base.relations ++ parents ++
      [⟨"nodes", "node", "runtime_reader", .actor "runtime"⟩,
       ⟨"nodes", "node", "attestor", .actor "runtime"⟩,
       ⟨"shared_inference_backends", "shared_inference_backends", "selection_manager", .entitySet "nodes" "node" "owner"⟩,
       ⟨"shared_inference_backends", "shared_inference_backends", "selection_manager", .entitySet "nodes" "node" "administrator"⟩,
       ⟨"shared_inference_backends", "shared_inference_backends", "uses_manager", .entitySet "nodes" "node" "owner"⟩,
       ⟨"shared_inference_backends", "shared_inference_backends", "uses_manager", .entitySet "nodes" "node" "administrator"⟩,
       ⟨"configuration", "configuration", "selection_manager", .entitySet "nodes" "node" "owner"⟩,
       ⟨"configuration", "configuration", "selection_manager", .entitySet "nodes" "node" "administrator"⟩,
       ⟨"workspace_roots", "workspace_roots", "reader_manager", .entitySet "nodes" "node" "owner"⟩,
       ⟨"workspace_roots", "workspace_roots", "reader_manager", .entitySet "nodes" "node" "administrator"⟩,
       ⟨"secret_configuration", "secret_configuration", "runtime_writer", .actor "runtime"⟩,
       ⟨"command_task_runs", "command_task_runs", "runtime_writer", .actor "runtime"⟩,
       ⟨"source_workspaces", "source_workspaces", "reader_manager", .entitySet "nodes" "node" "owner"⟩,
       ⟨"source_workspaces", "source_workspaces", "reader_manager", .entitySet "nodes" "node" "administrator"⟩] }

private def subject (kind : String) : Subject :=
  match kind.splitOn "->" with
  | ["actor"] => .actor "other"
  | [resource, relation] => .entitySet resource (objectId resource) relation
  | _ => .object kind (objectId kind)

private def documentRows (r : ResourceDefinition) : List String :=
  let id := objectId r.name
  let owner := (snapshot.objects.find? (·.resource == r.name)).map (·.owner) |>.getD ""
  let parentLink := r.create.map (·.1) |>.getD "parent"
  let parent := (snapshot.relations.find? (fun f => f.resource == r.name && f.relation == parentLink))
    |>.map (fun f => subjectType f.subject) |>.getD ""
  let fields := ["Household", r.name, owner, parent]
  let permissions := r.permissions.map fun p =>
    row (fields ++ ["permission", p.name, ""]) fun a =>
      allowed 8 snapshot a.did r.name id p.name
  let relations := r.relations.flatMap fun rel =>
    let held := row (fields ++ ["hold", rel.name, ""]) fun a =>
      allowed 8 snapshot a.did r.name id rel.name
    held :: rel.types.flatMap fun kind =>
      let fact : Relation := ⟨r.name, id, rel.name, subject kind⟩
      [row (fields ++ ["grant", rel.name, kind]) (fun a => grantAdmitted snapshot a.did fact),
       row (fields ++ ["revoke", rel.name, kind]) (fun a => mayManage snapshot a.did fact)]
  let create := match r.create with
    | none => "ungated"
    | some (link, required) => link ++ "->" ++ required
  row (fields ++ ["create", create, ""])
    (fun a => gatedCreateAllowed policy snapshot a.did r.name parent (objectId parent)) :: permissions ++ relations

/-- NAC records held permissions and delegation to an ordinary actor. Household
records document permissions, relation membership, and changes against each
declared subject type. A revoke asks whether the actor manages that relation,
assuming the tuple exists. An ungated create passes the Household gate alone. -/
def csv : String :=
  let header := ["layer", "resource", "owner", "parent", "operation", "name", "subject_type"]
  String.intercalate "\n" (String.intercalate "," (header ++ actors.map (·.column)) ::
    nativeRows ++ policy.flatMap documentRows) ++ "\n"

end HouseholdAccess

def main : IO Unit := IO.print HouseholdAccess.csv

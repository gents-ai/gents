import Proofs.Store.Identity.Household

/-!
# Who files a tenant, a registration, a backend, a credential or a secret

Each of these is filed under one parent: a Node, or for a pack secret a
Tenant. Its create gate asks what the creator holds there.

The gate decides on the parent, not on the `node_did` a row spells. So the
unique key of a registration, an account, a backend credential and a pack
secret starts with the bound parent, and their readers keep only the rows under
the Node they were asked for. A Tenant and a backend are keyed by `node_did`:
their readers include members and Agents that cannot see the Node.

Decision: `secret_configuration` is gated on its Node although the policy also
names a tenant parent. No production writer files an account or a backend
credential under a Tenant; a pack secret has its own resource.
-/

namespace Identity.ConfigurationCreateGates

open Identity.Household

/-- What a Node's owner grants the Node's own key when it publishes the Node.
Decision: `tenant_creator` lets the hosting runtime file the Tenants it is the
custodian of, so that no administrator owns one
(`Identity.Tenant.tenant_creator_grants_no_node_admin`). -/
def nodeKeyRelations : List String := ["runtime_reader", "attestor", "tenant_creator"]

/-- A Node with its owner, an administrator, the runtime's key and an ordinary
Agent; a Tenant the runtime filed, with its owner and its administrator; and an
unrelated User with a Node of its own. -/
def fixture : State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"nodes", "unrelated-node", "unrelated"⟩,
      ⟨"tenants", "tenant", "runtime"⟩, ⟨"agents", "agent-doc", "user"⟩],
    relations := nodeKeyRelations.map (fun relation => ⟨"nodes", "node", relation, .actor "runtime"⟩) ++
      [⟨"nodes", "node", "administrator", .actor "administrator"⟩,
       ⟨"agents", "agent-doc", "parent", .object "nodes" "node"⟩,
       ⟨"agents", "agent-doc", "executor", .actor "agent"⟩,
       ⟨"tenants", "tenant", "parent", .object "nodes" "node"⟩,
       ⟨"tenants", "tenant", "tenant_owner", .actor "tenant-owner"⟩,
       ⟨"tenants", "tenant", "administrator", .actor "tenant-administrator"⟩],
    enrolled := [] }

/-- The gated collections and the parent each is filed under in `fixture`. -/
def parents : List (String × String × String) :=
  [("Tenant", "tenants", "nodes"), ("TenantRegistration", "tenant_registrations", "nodes"),
   ("InferenceBackendMetadata", "shared_inference_backends", "nodes"),
   ("OAuthCredential", "secret_configuration", "nodes"),
   ("BackendCredential", "secret_configuration", "nodes"),
   ("PackSecret", "tenant_secret_configuration", "tenants")]

def actors : List String :=
  ["user", "administrator", "runtime", "agent", "tenant-owner", "tenant-administrator", "unrelated"]

structure Create where
  collection : String
  actor : String
  deriving DecidableEq, Repr

/-- Whether `create` is admitted under the Node, or the Tenant, of `fixture`. -/
def admitted (create : Create) : Bool :=
  match parents.find? (·.1 == create.collection) with
  | some (_, resource, "tenants") =>
      gatedCreateAllowed policy fixture create.actor resource "tenants" "tenant"
  | some (_, resource, parent) =>
      gatedCreateAllowed policy fixture create.actor resource parent "node"
  | none => false

/-- Each collection's creators, and nobody else: an ordinary Agent and an
unrelated User file nothing under a Node or a Tenant that is not theirs. -/
theorem each_row_has_its_creators :
    parents.map (fun (collection, _, _) => actors.filter (fun actor => admitted ⟨collection, actor⟩)) =
      [["user", "administrator", "runtime"], ["user", "administrator"], ["user", "administrator"],
       ["user", "administrator"], ["user", "administrator"], ["runtime", "tenant-owner"]] := by
  native_decide

/-- The rows an unrelated User files under its own Node are its own: the gate decides
on the Node a row is filed under and knows nothing of the `node_did` it spells. -/
theorem an_unrelated_user_files_only_under_its_own_node :
    parents.all (fun (_, resource, parent) => parent != "nodes" ||
      (gatedCreateAllowed policy fixture "unrelated" resource "nodes" "unrelated-node" &&
        !gatedCreateAllowed policy fixture "unrelated" resource "nodes" "node")) = true := by
  native_decide

/-- A standalone GraphQL create of sampling settings commits only the document
(`Household.directCreate`). The profile's `selected_by` grant requires a
relationship write in the publication transaction. Refuse standalone creates
before execution so the caller can publish through `gents config apply`.
External premise: DefraDB treats create and add as Add, and upsert can insert
a new document. A transaction can stage relationships before commit. -/
def requiresPublication (collection : String) (canCreate transactional : Bool) : Bool :=
  collection == "InferenceSampling" && canCreate && !transactional

theorem publication_transaction_can_file_sampling :
    requiresPublication "InferenceSampling" true true = false := by rfl

end Identity.ConfigurationCreateGates

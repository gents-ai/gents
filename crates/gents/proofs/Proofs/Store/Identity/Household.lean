import Proofs.Store.Identity.Permission
import Lean

namespace Identity.Household

structure RelationDefinition where
  name : String
  types : List String := []
  manages : List String := []
  deriving BEq, Repr

structure PermissionDefinition where
  name : String
  relations : List String := []
  parents : List (String × String) := []
  deriving BEq, Repr

structure ResourceDefinition where
  name : String
  relations : List RelationDefinition
  permissions : List PermissionDefinition
  /-- The resource's `collection.create` as the arrow `relation->required`:
  the relation a governed collection binds to an `@immutable` relation field
  with `@policy(relation:)`, and what its creator must hold on the object
  that field names. -/
  create : Option (String × String) := none
  deriving BEq, Repr

def permission (name : String) (relations : List String)
    (parents : List (String × String)) : PermissionDefinition :=
  ⟨name, relations, parents⟩

/-- A transport row's owner grants its account's device userset authority to
manage readers. A writer can maintain or retract this row, including when its
creator writes to a replica owned by the receiving node. -/
private def transportResource (name : String) : ResourceDefinition :=
  { name
    relations := [⟨"parent", ["nodes"], []⟩, ⟨"reader", ["actor"], []⟩,
      ⟨"reader_manager", ["actor", "device_groups->member"], ["reader"]⟩,
      ⟨"writer", ["actor"], []⟩, ⟨"local_publication", ["actor"], []⟩,
      ⟨"pending_parent", ["actor"], []⟩]
    permissions := [permission "read" ["reader", "writer"] [("parent", "read")],
      permission "update" ["writer"] [], permission "delete" ["writer"] []] }

/-- Users own Node
configuration and transitively administer Agent configuration through its parent Node.
Narrower per-Agent reader, session-writer and administrator grants stay independent.
User-created sessions are user-owned with an explicit working agent. Unattended sessions
are agent-owned and inherit configured user access and deletion through their parent Agent.
Session children are agent-owned and inherit user access and control from their session.
Agent children such as callback invocations and results are agent-owned and inherit
user access and control from their physical Agent parent. The runtime key owns
node-local operational data not caused by an agent and authenticates peer admission;
operational children inherit user access from the user-owned Node. Agent-caused work
never falls back to runtime authority. Enrollment itself grants no document access. ACP1 cannot create relationships
on demand when an event triggers an agent; configure required grants beforehand where
possible. Runtime configuration readers do not inherit session access: session_read
and session_admin follow user ownership and explicit grants, separately from Agent
configuration read and self-configuration. All checks are native database
read/update/delete and ownership checks. A distinct native Agent invoke
permission grants request creation; a configuration reader cannot invoke. A
delivered request is sender-owned and may link to its target Agent after its
creation; that grant is not atomic with document creation. Once its session
exists, the session relationship also permits explicitly granted session readers
to observe it. A session `replier` may submit
requests into that session without Agent-wide invoke; session owners and Agent
administrators manage `reader` and `replier`. Inherited document permissions do not grant relation management:
the document owner or a directly granted manager must perform those grants. Native
collection bindings contain the policy ID. Adding resources changes that ID; existing
bindings cannot be silently rewritten and require an explicit supported upgrade.

`agent_manager` on a Node grants only `manage_agents`: the agent catalog
(create and clone an Agent, choose the default Agent;
`SelfConfig.categoryGroupings`). No other permission names it and no permission
inherits `manage_agents` through a parent, so it confers none of
`administrator`'s Node read, update or delete, nor the Agent, configuration and
session permissions those confer through `parent`
(`SelfConfig.agent_manager_is_catalog_only`). An administrator or the Node owner
manages it. Decision: its only subject is the userset of a Node's
administrators (`agent_manager_admits_no_actor`).

`command_task_runs` holds one manual request to run a command Task on its Node
(gents#3954). Decision: its parent is the Node, bound through an `@immutable`
relation field (`@policy(relation: "parent")`), and its create gate is
`parent->update`, so only the Node's owner or a Node administrator can ask the
Node to execute host code — an ordinary Agent, `runtime_reader`, `agent_manager`
or stranger is refused natively by document ACP. In the creating transaction the
requester grants `runtime_writer` to the hosting Node's DID so the runtime can
update execution state and outcome (`running`, `succeeded`, `failed`,
`timed_out`, `interrupted`, `exit_code`, `output_tail`, `started_at`,
`finished_at`) even without `bypass-dac`. Read flows from `runtime_writer` and
`parent->update` (Node owner and administrators, not `runtime_reader`), so
read-only clients cannot inspect host command output; update is limited to
`runtime_writer` plus the requester's native DefraDB creator ownership (same
native-owner premise as `delivered_requests`; non-creator administrators,
`runtime_reader`, ordinary Agents and strangers cannot update); delete flows
from `parent->delete`. No other resource names `command_task_runs` as a parent
or relation type, so holding any permission on it reaches nothing else
(`command_task_runs_reach_nothing`).

`default_agent_selections` holds a Node's default Agent selection, one document
per Node (`SelfConfig.initDefaultSelection`). Its update is its parent Node's
`manage_agents`, so choosing the default is authorized by document ACP itself;
its read is the Node's read or `manage_agents`, so a catalog holder sees the
selection it changes; its delete is the Node's delete. Decision: the selection
leaves the Node document, so the catalog never needs Node update.

`owed_deliveries` holds the lifecycle deliveries a must-commit transition owes
a plugin whose staging was dropped (`Hooks.OwedDelivery`). Decision: it is
node-owned operational state, because the runtime
must redrive it whatever the owing actor's own grants are. Only its native
owner, the node key, creates, updates and deletes it: `update` and `delete`
name no relation. Its creation is its parent Node's `attest`, which the node key
and the Node's owner hold, and the Node is part of the unique delivery key, so a
record another actor files never takes this Node's key.
Its read is its parent Node's `update`, Node administration
(the Node owner and its administrators); `runtime_reader` and `agent_manager`
do not read it, because a record names sessions, requests and actors across
every Agent of the Node. No relation grants it to an Agent, a session or a
plugin, and no resource names it as a parent or a relation type, so holding it
reaches nothing else (`Identity.OwedDeliveryAccess`).

`application_pairings` holds an Agent's opt-in to replicate named application
collections toward one enrolled peer (`DataPlanePairingDesired`,
`PairingReconcile.OverlayBinding`). Decision: the
overlay is the authoring Agent's own document, parented by its Node. Creation is
the native create gate, so its creator, the authoring Agent, is its owner; only
the owner adds the `parent` relation, which has no manager. Its update names no
relation, so only the author rewrites it: a Node administrator cannot re-bind or
widen an Agent's pairing. Its read is the Node's read, so the Node owner, its
administrators and the runtime reader the reconciler acts as see every pairing.
Its delete is the Node's delete, so whoever administers the Node, and so can
grant or withdraw an Agent's P2P mutation, can also stop any pairing. No
resource names it as a relation type or a parent, so holding any permission on
it reaches no other document, and the overlay grants no access to the
collections it names (`Identity.ApplicationPairingAccess`).

`session_interrupts` holds a session's interrupt marker
(`SessionQueue.InterruptGeneration`), one per session, its parent that
session. Decision: it grants no new authority. It is created with the session,
in the transaction that creates the session and as that session's creator, so
its owner is the session's owner. Its read is the session's read, so every
claim and wake publication of the session reads it by id; its update is the
session's update (the working Agent, the Agent's session administrators and,
through them, the Node's), exactly who may update a request of the session;
its delete is the session's delete (`Identity.SessionInterrupt`).

`host` on an Agent names the node that runs it (gents#4245,
`RuntimeReconcile.Placement`). Its subject is the node's DID. No relation
manages it and no permission names it, so only the Agent's owner places it and
holding it grants nothing: the receiving node reads it only as a certified
assignment whose creator is the issuer it trusts
(`only_the_owner_places_an_agent`, `a_host_grants_no_permission`).

`agent_children` holds what an Agent's automation and import state record under
its own Agent: callback invocations and results, event groups, and external
import cursors. Decision: its create gate is the Agent's `memory_write`, which
the Agent itself (`executor`) and whoever administers it hold and a
`session_writer` or `reader` does not; its `read` and `update` permissions also
inherit `parent->memory_write` so the Agent and its administrators share cursor
and child state regardless of which of them created the row, while `delete`
remains `parent->session_admin` and every unique index of its collections is
composite with the gated parent, so no other author files a row under the Agent
or takes one of its keys (`Identity.AgentChildAccess`). The parent is stored
with the row, so a committed row is linked.

`agent_memory` holds an Agent's experience: its problems, attempts, outcomes,
alias rows and alias guard (`Tools.Memory.Experience`); `agent_memory_facts`
holds its facts (`Identity.AgentMemoryAccess`). Decision (operator, Q1): the
parent of both is the Agent, so memory outlives the session that recorded it.
Decision (operator, H2): a row is filed under an Agent only by an actor holding
the Agent's `memory_write`: the Agent itself, its `executor`, or whoever holds
`session_admin` on it (an `administrator`, and the Node's delete). The create
gate checks it when the row is created and when a parent link is added
(`gatedCreateAllowed`, `parentLinkAllowed`), so no other Agent files a row under
it (`only_the_agent_and_its_administrators_file_memory`). Decision (operator,
re-review H2): every unique index of the memory collections is composite with
the gated parent field `agent_doc_id`, so a row another Agent files under its
own Agent never takes one of this Agent's values
(`Identity.AgentMemoryAccess.keyTaken`). Rows are selected by
the `agent_did` field their creator wrote, which no permission checks: the gate
is what makes that field trustworthy, because a row under an Agent was written
by that Agent or its administrators, so a reader selecting an Agent's rows by
`agent_did` also requires them to be filed under that Agent. A row's creator
owns it and reads, updates and deletes it natively. Experience is read through
the Agent's `memory_read`: an explicit `memory_reader`, a configuration
`reader`, an `administrator`, and the Node's delete as for `session_read`, so
whoever may change memory through `session_admin` also reads it. Decision
(operator, M8): facts are read only through `memory_fact_read`: an explicit
`memory_fact_reader`, an `administrator`, and the Node's delete; only an
`administrator` manages `memory_fact_reader`, so an Agent shares its experience
on its own but never its facts. Updates and deletes of both are the Agent's
`session_admin`. Decision (operator): `forget` is a tombstone, not a delete:
the Agent sets `forgotten_at` on a fact it owns and search, list and recall
skip it; the memory tool carries no `delete-document`, so deleting memory rows
stays with the Agent's `session_admin` holders. Sharing is one relationship on
the Agent document, never one per row, and grants nothing else
(`memory_reader_grants_only_memory_read`,
`memory_fact_reader_grants_only_memory_fact_read`). Decision (operator, Q2):
`administrator` manages `memory_reader`, and so does `executor`, so an Agent
may share its own experience; an executor manages no other relation, and only
on its own Agent document (`an_executor_shares_only_its_own_memory`).

`source_workspaces`, `source_files` and `source_receipts` hold a source
workspace's header, its files and what a Node attests about its builds and
installs; `attestor` on a Node names the key that attests for it and grants
only `attest`, the receipt create gate. Their decisions and theorems are
`Identity.SourceWorkspaceAccess`.

`questions` and `question_answers` hold what an Agent asks a person and the
answer that closes it. `questions` names no parent, so session readers and
repliers never inherit access to a question; `question_answers` binds `parent`
to `questions` with create gate `parent->update`, so only the asking Agent
(owner of the question) can create an answer for it and no other actor can
squat an open question's answer slot. A `recipient` relation on each document
is the only other access. Their decisions and theorems are
`Identity.QuestionAccess`. -/
def policy : List ResourceDefinition :=
  [ { name := "nodes"
      relations := [⟨"administrator", ["actor"], ["administrator", "runtime_reader", "agent_manager", "tenant_creator"]⟩,
        ⟨"runtime_reader", ["actor"], []⟩, ⟨"agent_manager", ["nodes->administrator"], []⟩,
        ⟨"tenant_creator", ["actor"], []⟩,
        ⟨"attestor", ["actor"], []⟩]
      permissions := [permission "read" ["administrator", "runtime_reader"] [],
        permission "update" ["administrator"] [], permission "delete" ["administrator"] [],
        permission "manage_agents" ["administrator", "agent_manager"] [],
        permission "create_tenant" ["administrator", "tenant_creator"] [],
        permission "attest" ["attestor"] []] }
  , { name := "tenant_registrations"
      relations := [⟨"parent", ["nodes"], []⟩]
      permissions := [permission "read" [] [("parent", "read")],
        permission "update" [] [("parent", "update")],
        permission "delete" [] [("parent", "delete")]]
      create := some ("parent", "update") }
  , { name := "tenants"
      relations := [⟨"parent", ["nodes"], []⟩,
        ⟨"tenant_owner", ["actor"],
          ["tenant_owner", "administrator", "member", "agent_manager"]⟩,
        ⟨"administrator", ["actor"], ["agent_manager"]⟩,
        ⟨"member", ["actor"], []⟩,
        ⟨"agent_manager", ["tenants->tenant_owner", "tenants->administrator"], []⟩]
      permissions := [permission "read" ["tenant_owner", "administrator", "member"] [],
        permission "update" ["tenant_owner", "administrator"] [],
        permission "delete" ["tenant_owner"] [],
        permission "tenant_admin" ["tenant_owner", "administrator"] [],
        permission "manage_agents" ["tenant_owner", "administrator", "agent_manager"] []]
      create := some ("parent", "create_tenant") }
  , { name := "tenant_default_agent_selections"
      relations := [⟨"parent", ["tenants"], []⟩]
      permissions := [permission "read" [] [("parent", "read"), ("parent", "manage_agents")],
        permission "update" [] [("parent", "manage_agents")],
        permission "delete" [] [("parent", "tenant_admin")]] }
  , { name := "tenant_configuration"
      relations := [⟨"parent", ["tenants"], []⟩, ⟨"reader", ["actor"], []⟩,
        ⟨"selected_by", ["tenant_agents->executor", "agents->executor", "tenant_configuration->selected_by"], []⟩,
        ⟨"selection_manager",
          ["actor", "tenants->tenant_owner", "tenants->administrator", "tenant_agents->config_writer", "agents->config_writer"],
          ["selected_by"]⟩,
        ⟨"reader_manager", ["tenants->tenant_owner"], ["reader", "writer"]⟩,
        ⟨"writer", ["actor", "tenant_agents->config_writer", "agents->config_writer"], []⟩]
      permissions := [permission "read" ["reader", "writer", "selected_by"] [("parent", "read")],
        permission "update" ["writer"] [("parent", "update")],
        permission "delete" [] [("parent", "tenant_admin")]] }
  , { name := "tenant_pack_approvals"
      relations := [⟨"parent", ["tenants"], []⟩]
      permissions := [permission "read" [] [("parent", "read")],
        permission "update" [] [("parent", "delete")],
        permission "delete" [] [("parent", "delete")]] }
  , { name := "tenant_workspace_roots"
      relations := [⟨"parent", ["tenants"], []⟩, ⟨"reader", ["actor"], []⟩,
        ⟨"reader_manager", ["tenants->tenant_owner", "tenants->administrator"], ["reader"]⟩]
      permissions := [permission "read" ["reader"] [("parent", "read")],
        permission "update" [] [("parent", "update")],
        permission "delete" [] [("parent", "tenant_admin")]] }
  , { name := "tenant_source_workspaces"
      relations := [⟨"parent", ["tenants"], []⟩, ⟨"reader", ["actor"], []⟩,
        ⟨"reader_manager", ["tenants->tenant_owner"], ["reader"]⟩]
      permissions := [permission "read" ["reader"] [("parent", "read")],
        permission "update" [] [("parent", "tenant_admin")],
        permission "delete" [] [("parent", "delete")]] }
  , { name := "tenant_secret_configuration"
      relations := [⟨"parent", ["tenants"], []⟩, ⟨"runtime_writer", ["actor"], []⟩,
        ⟨"uses", ["actor", "tenant_agents->executor", "agents->executor"], []⟩,
        ⟨"uses_manager", ["tenants->tenant_owner"], ["uses"]⟩]
      permissions := [permission "read" ["runtime_writer"] [],
        permission "use" ["uses", "runtime_writer"] [],
        permission "update" ["runtime_writer"] [],
        permission "delete" [] []]
      create := some ("parent", "delete") }
  , { name := "tenant_agents"
      relations := [⟨"parent", ["tenants"], []⟩, ⟨"reader", ["actor"], []⟩,
        ⟨"workspace_selected_by", ["tenant_agents->executor", "agents->executor"], []⟩,
        ⟨"session_writer", ["actor"], []⟩,
        ⟨"administrator", ["actor", "tenants->tenant_owner", "tenants->administrator"],
          ["session_writer", "config_writer"]⟩,
        ⟨"privacy_manager", ["tenants->tenant_owner"],
          ["administrator", "executor", "reader", "memory_reader", "memory_fact_reader"]⟩,
        ⟨"executor", ["actor"], []⟩, ⟨"config_writer", ["actor"], []⟩, ⟨"host", ["actor"], []⟩,
        ⟨"memory_reader", ["actor"], []⟩, ⟨"memory_fact_reader", ["actor"], []⟩]
      permissions := [permission "read" ["reader", "workspace_selected_by", "session_writer", "administrator", "executor", "config_writer"] [("parent", "read")],
        permission "update" ["administrator", "config_writer"] [("parent", "update")],
        permission "delete" ["administrator"] [("parent", "tenant_admin")],
        permission "invoke" ["session_writer", "executor", "administrator"] [("parent", "tenant_admin")],
        permission "session_read" ["reader"] [],
        permission "session_admin" [] [("parent", "delete")],
        permission "session_delete" [] [("parent", "delete")],
        permission "memory_read" ["memory_reader", "reader"] [],
        permission "memory_fact_read" ["memory_fact_reader"] [],
        permission "memory_write" ["executor"] []] }
  , { name := "shared_inference_backends"
      relations := [⟨"parent", ["nodes"], []⟩,
        ⟨"uses", ["actor", "tenants->tenant_owner", "tenants->administrator", "tenants->member"], []⟩,
        ⟨"uses_manager", ["nodes->owner", "nodes->administrator"], ["uses"]⟩,
        ⟨"reader", ["actor"], []⟩,
        ⟨"selected_by", ["agents->executor", "tenant_agents->executor", "configuration->selected_by"], []⟩,
        ⟨"selection_manager", ["actor", "nodes->owner", "nodes->administrator", "agents->config_writer"], ["selected_by"]⟩,
        ⟨"writer", ["actor", "agents->config_writer"], []⟩]
      permissions := [permission "read" ["uses", "reader", "writer", "selected_by"] [("parent", "read")],
        permission "use" ["uses"] [("parent", "read")],
        permission "update" ["writer"] [("parent", "update")],
        permission "delete" [] [("parent", "delete")]]
      create := some ("parent", "update") }
  , { name := "default_agent_selections"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"tenant_parent", ["tenants"], []⟩]
      permissions := [permission "read" [] [("parent", "read"), ("parent", "manage_agents"), ("tenant_parent", "read"), ("tenant_parent", "manage_agents")],
        permission "update" [] [("parent", "manage_agents"), ("tenant_parent", "manage_agents")],
        permission "delete" [] [("parent", "delete"), ("tenant_parent", "tenant_admin")]] }
  , { name := "operations"
      relations := [⟨"parent", ["nodes"], []⟩]
      permissions := [permission "read" [] [("parent", "read")],
        permission "update" [] [], permission "delete" [] []] }
  , { name := "owed_deliveries"
      relations := [⟨"parent", ["nodes"], []⟩]
      permissions := [permission "read" [] [("parent", "update")],
        permission "update" [] [], permission "delete" [] []]
      create := some ("parent", "attest") }
  , { name := "application_pairings"
      relations := [⟨"parent", ["nodes"], []⟩]
      permissions := [permission "read" [] [("parent", "read")],
        permission "update" [] [], permission "delete" [] [("parent", "delete")]] }
  , { name := "pairing_observations"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"route_reader", ["actor"], []⟩,
        ⟨"tool_reader", ["actor"], []⟩,
        ⟨"reader_manager", ["actor"], ["route_reader", "tool_reader"]⟩]
      permissions := [permission "read" ["route_reader", "tool_reader"] [("parent", "read")],
        permission "update" [] [], permission "delete" [] []] }
  , { name := "device_groups"
      relations := [⟨"member", ["actor"], []⟩]
      permissions := [permission "read" ["member"] [], permission "update" [] [],
        permission "delete" [] []] }
  , transportResource "discovery"
  , transportResource "scoped_discovery"
  , transportResource "enrollment_records"
  , { name := "configuration"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"tenant_parent", ["tenants"], []⟩, ⟨"reader", ["actor"], []⟩,
        ⟨"selected_by", ["agents->executor", "configuration->selected_by",
          "shared_inference_backends->selected_by", "shared_inference_backends->uses"], []⟩,
        ⟨"selection_manager", ["actor", "nodes->owner", "nodes->administrator", "tenants->tenant_owner", "tenants->administrator", "agents->config_writer"], ["selected_by"]⟩,
        ⟨"writer", ["actor", "agents->config_writer"], []⟩]
      permissions := [permission "read" ["reader", "writer", "selected_by"] [("parent", "read"), ("tenant_parent", "read")],
        permission "update" ["writer"] [("parent", "update"), ("tenant_parent", "update")],
        permission "delete" [] [("parent", "delete"), ("tenant_parent", "tenant_admin")]] }
  , { name := "workspace_roots"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"tenant_parent", ["tenants"], []⟩, ⟨"reader", ["actor"], []⟩,
        ⟨"reader_manager", ["nodes->owner", "nodes->administrator", "tenants->tenant_owner", "tenants->administrator"], ["reader"]⟩]
      permissions := [permission "read" ["reader"] [("parent", "read"), ("tenant_parent", "read")],
        permission "update" [] [("parent", "update"), ("tenant_parent", "update")],
        permission "delete" [] [("parent", "delete"), ("tenant_parent", "tenant_admin")]] }
  , { name := "secret_configuration"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"tenant_parent", ["tenants"], []⟩, ⟨"runtime_writer", ["actor"], []⟩]
      permissions := [permission "read" ["runtime_writer"] [],
        permission "update" ["runtime_writer"] [],
        permission "delete" [] []]
      create := some ("parent", "update") }
  , { name := "agents"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"tenant_parent", ["tenants"], []⟩, ⟨"reader", ["actor"], []⟩,
        ⟨"workspace_selected_by", ["configuration->reader", "agents->executor"], []⟩,
        ⟨"archive_worker", ["actor"], []⟩, ⟨"archive_manager", ["actor"], ["archive_worker"]⟩,
        ⟨"session_writer", ["actor"], []⟩, ⟨"administrator", ["actor", "nodes->owner", "nodes->administrator", "tenants->tenant_owner"],
          ["reader", "session_writer", "administrator", "executor", "config_writer",
            "memory_reader", "memory_fact_reader"]⟩,
        ⟨"executor", ["actor"], ["memory_reader"]⟩, ⟨"config_writer", ["actor"], []⟩, ⟨"host", ["actor"], []⟩,
        ⟨"memory_reader", ["actor"], []⟩, ⟨"memory_fact_reader", ["actor"], []⟩]
      permissions := [permission "read" ["reader", "workspace_selected_by", "session_writer", "administrator", "executor", "config_writer"] [("parent", "read"), ("tenant_parent", "read")],
        permission "update" ["administrator", "config_writer"] [("parent", "update"), ("tenant_parent", "update")],
        permission "delete" ["administrator"] [("parent", "delete"), ("tenant_parent", "tenant_admin")],
        permission "invoke" ["session_writer", "executor", "administrator"] [("parent", "delete"), ("tenant_parent", "tenant_admin")],
        permission "session_read" ["reader", "administrator"] [("parent", "delete"), ("tenant_parent", "delete")],
        permission "session_admin" ["administrator"] [("parent", "delete"), ("tenant_parent", "delete")],
        permission "memory_read" ["memory_reader", "reader", "administrator"] [("parent", "delete"), ("tenant_parent", "delete")],
        permission "memory_fact_read" ["memory_fact_reader", "administrator"] [("parent", "delete"), ("tenant_parent", "delete")],
        permission "memory_write" ["executor", "administrator"] [("parent", "delete"), ("tenant_parent", "delete")]] }
  , { name := "session_access_grants"
      relations := [⟨"session", ["sessions"], []⟩, ⟨"reader", ["actor"], []⟩,
        ⟨"writer", ["actor"], []⟩]
      permissions := [permission "read" ["reader", "writer"] [("session", "manage_access")],
        permission "update" ["writer"] [("session", "manage_access")],
        permission "delete" ["writer"] []]
      create := some ("session", "manage_access") }
  , { name := "sessions"
      relations := [⟨"parent", ["agents"], []⟩, ⟨"reader", ["actor"], []⟩,
        ⟨"replier", ["actor"], []⟩, ⟨"working_agent", ["actor"], []⟩,
        ⟨"archive", ["agents->archive_worker"], []⟩,
        ⟨"reader_manager", ["nodes->owner", "nodes->administrator", "agents->administrator"],
          ["reader", "replier"]⟩]
      permissions := [permission "read" ["reader", "replier", "working_agent", "archive"] [("parent", "session_read")],
        permission "reply" ["replier"] [],
        permission "manage_access" ["reader_manager"] [],
        permission "deliver" ["replier", "working_agent", "archive"] [("parent", "session_admin")],
        permission "update" ["working_agent", "archive"] [("parent", "session_admin")],
        permission "interrupt" ["working_agent"] [("parent", "session_admin")],
        permission "delete" [] [("parent", "session_admin")]]
      create := some ("parent", "invoke") }
  , { name := "delivered_requests"
      relations := [⟨"parent", ["agents"], []⟩, ⟨"session", ["sessions"], []⟩,
        ⟨"working_agent", ["actor"], []⟩,
        ⟨"reader", ["actor"], []⟩]
      permissions := [permission "read" ["working_agent", "reader"] [("parent", "session_read"), ("session", "read")],
        permission "update" ["working_agent"] [("parent", "session_admin"), ("session", "delete")],
        permission "delete" [] [("parent", "session_admin"), ("session", "delete")]]
      create := some ("session", "deliver") }
  , { name := "request_retry_budgets"
      relations := [⟨"parent", ["delivered_requests"], []⟩]
      permissions := [permission "read" [] [("parent", "read")],
        permission "update" [] [], permission "delete" [] []] }
  , { name := "goal_controls"
      relations := [⟨"parent", ["sessions"], []⟩, ⟨"working_agent", ["actor"], []⟩]
      permissions := [permission "read" ["working_agent"] [("parent", "read")],
        permission "update" ["working_agent"] [("parent", "delete")],
        permission "delete" [] [("parent", "delete")]]
      create := some ("parent", "update") }
  , { name := "goal_policies"
      relations := [⟨"parent", ["agents"], []⟩, ⟨"reader", ["actor"], []⟩]
      permissions := [permission "read" ["reader"] [("parent", "session_read")],
        permission "update" [] [("parent", "session_admin")],
        permission "delete" [] [("parent", "session_admin")]]
      create := some ("parent", "session_admin") }
  , { name := "goal_receipts"
      relations := [⟨"parent", ["goal_controls"], []⟩, ⟨"reader", ["actor"], []⟩]
      permissions := [permission "read" ["reader"] [("parent", "read")],
        permission "update" [] [], permission "delete" [] []]
      create := some ("parent", "update") }
  , { name := "agent_children"
      relations := [⟨"parent", ["agents"], []⟩]
      permissions := [permission "read" [] [("parent", "session_read"), ("parent", "memory_write")],
        permission "update" [] [("parent", "memory_write")],
        permission "delete" [] [("parent", "session_admin")]]
      create := some ("parent", "memory_write") }
  , { name := "agent_memory"
      relations := [⟨"parent", ["agents"], []⟩]
      permissions := [permission "read" [] [("parent", "memory_read")],
        permission "update" [] [("parent", "session_admin")],
        permission "delete" [] [("parent", "session_admin")]]
      create := some ("parent", "memory_write") }
  , { name := "agent_memory_facts"
      relations := [⟨"parent", ["agents"], []⟩]
      permissions := [permission "read" [] [("parent", "memory_fact_read")],
        permission "update" [] [("parent", "session_admin")],
        permission "delete" [] [("parent", "session_admin")]]
      create := some ("parent", "memory_write") }
  , { name := "workspaces"
      relations := [⟨"parent", ["agents"], []⟩, ⟨"reader", ["actor"], []⟩, ⟨"writer", ["actor"], []⟩,
        ⟨"integrator", ["actor"], []⟩]
      permissions := [permission "read" ["reader", "writer", "integrator"] [("parent", "session_read")],
        permission "update" ["writer", "integrator"] [("parent", "session_admin")],
        permission "delete" [] [("parent", "session_admin")]] }
  , { name := "workspace_children"
      relations := [⟨"parent", ["workspaces"], []⟩]
      permissions := [permission "read" [] [("parent", "read")],
        permission "update" [] [("parent", "update")],
        permission "delete" [] [("parent", "delete")]] }
  , { name := "children"
      relations := [⟨"parent", ["sessions"], []⟩, ⟨"reader", ["actor"], []⟩,
        ⟨"working_agent", ["actor"], []⟩]
      permissions := [permission "read" ["reader", "working_agent"] [("parent", "read")],
        permission "update" ["working_agent"] [("parent", "delete")],
        permission "delete" [] [("parent", "delete")]]
      create := some ("parent", "update") }
  , { name := "session_interrupts"
      relations := [⟨"parent", ["sessions"], []⟩]
      permissions := [permission "read" [] [("parent", "read")],
        permission "update" [] [("parent", "interrupt")],
        permission "delete" [] [("parent", "delete")]]
      create := some ("parent", "interrupt") }
  , { name := "command_task_runs"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"runtime_writer", ["actor"], []⟩]
      permissions := [permission "read" ["runtime_writer"] [("parent", "update")],
        permission "update" ["runtime_writer"] [],
        permission "delete" [] [("parent", "delete")]]
      create := some ("parent", "update") }
  , { name := "source_workspaces"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"tenant_parent", ["tenants"], []⟩, ⟨"reader", ["actor"], []⟩,
        ⟨"reader_manager", ["nodes->owner", "nodes->administrator", "tenants->tenant_owner"], ["reader"]⟩]
      permissions := [permission "read" ["reader"] [("parent", "read"), ("tenant_parent", "read")],
        permission "update" [] [("parent", "update"), ("tenant_parent", "update")],
        permission "delete" [] [("parent", "delete"), ("tenant_parent", "delete")]] }
  , { name := "source_files"
      relations := [⟨"parent", ["source_workspaces"], []⟩]
      permissions := [permission "read" [] [("parent", "read")],
        permission "update" [] [("parent", "update")],
        permission "delete" [] [("parent", "update")]]
      create := some ("parent", "update") }
  , { name := "source_receipts"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"workspace", ["source_workspaces"], []⟩]
      permissions := [permission "read" [] [("parent", "read"), ("workspace", "read")],
        permission "update" [] [],
        permission "delete" [] [("parent", "delete")]]
      create := some ("parent", "attest") }
  , { name := "questions"
      relations := [⟨"recipient", ["actor"], []⟩]
      permissions := [permission "read" ["recipient"] [],
        permission "update" [] [], permission "answer" ["recipient"] [],
        permission "delete" [] []] }
  , { name := "question_answers"
      relations := [⟨"parent", ["questions"], []⟩, ⟨"recipient", ["actor"], []⟩]
      permissions := [permission "read" ["recipient"] [],
        permission "update" [] [], permission "delete" [] []]
      create := some ("parent", "update") } ]

/-- Why each resource without a create gate has none. `readTier`: the
runtime takes a row by its recorded owner, never by the parent it names
(`Identity.ConfigurationAdmission`). `root`: nothing is above it to gate it.
`transport`: gated on homes whose policy is `transportV2Policy`. `unread`: no
collection of a runtime home is bound to it. `signed`: a
reader takes a row only with its recorded writer's signature, whatever parent
it names, and that writer holds nothing on the parent
(`Identity.RequestRetryBudget`). `parentless`: it has no parent
relation, so a row names nobody else's parent. `open`: no gate is decided
yet; this list only shrinks. `configuration` is `open`: a gate names one
relation while its rows are filed under a Node or a Tenant, and the runtime
view admits them by owner (`Identity.ConfigurationAdmission`). -/
inductive Ungated where
  | readTier
  | root
  | transport
  | unread
  | signed
  | parentless
  | open
  deriving DecidableEq, Repr

def ungated : List (String × Ungated) :=
  [("nodes", .root), ("device_groups", .root),
   ("configuration", .open), ("default_agent_selections", .readTier),
   ("agents", .readTier),
   ("discovery", .transport), ("scoped_discovery", .transport),
   ("enrollment_records", .transport),
   ("tenant_default_agent_selections", .unread), ("tenant_configuration", .unread),
   ("tenant_pack_approvals", .unread), ("tenant_workspace_roots", .unread),
   ("tenant_source_workspaces", .unread),
   ("tenant_agents", .unread),
   ("request_retry_budgets", .signed),
   ("operations", .open), ("application_pairings", .open),
   ("pairing_observations", .open), ("workspace_roots", .open),
   ("workspaces", .open),
   ("workspace_children", .open), ("source_workspaces", .open),
   ("questions", .parentless)]

/-- The resources of the policies kept beside `policy`: the client journal and
the retained file images. -/
def separatelyGoverned : List (String × Ungated) :=
  [("journals", .parentless), ("file_images", .parentless)]

/-- The relation a collection of `resource` binds to an `@immutable` relation
field, or `none` for a resource whose missing gate is explained. -/
def boundRelation (resource : String) : Option String :=
  ((policy.find? (·.name == resource)).bind (·.create)).map (·.1)

/-- Every resource has a create gate or a stated reason, never both, and no
reason outlives its resource: a resource added to `policy` fails here until its
creators are decided. -/
theorem every_resource_is_gated_or_explained :
    policy.all (fun resource =>
      resource.create.isSome != ungated.any (·.1 == resource.name)) &&
    ungated.all (fun entry => policy.any (·.name == entry.1)) = true := by native_decide

/-- A gate names one relation of its resource, and that relation admits objects
of exactly one resource, which defines what the gate requires. -/
theorem every_gate_is_decidable :
    policy.all (fun resource => match resource.create with
      | none => true
      | some (relation, required) =>
        match (resource.relations.find? (·.name == relation)).map (·.types) with
        | some [parent] => policy.any (fun target =>
            target.name == parent && target.permissions.any (·.name == required))
        | _ => false) = true := by native_decide

def transportV2Policy : List ResourceDefinition := policy.map fun resource =>
  if resource.name == "nodes" then
    { resource with relations := resource.relations ++ [⟨"transport_publisher", ["actor"], []⟩] }
  else if ["discovery", "scoped_discovery", "enrollment_records"].contains resource.name then
    { resource with create := some ("parent", "transport_publisher") }
  else resource

structure Object where
  resource : String
  id : String
  owner : DID
  deriving Repr

inductive Subject where
  | wildcard
  | actor (did : DID)
  | object (resource id : String)
  | entitySet (resource id relation : String)
  deriving BEq, Repr

structure Relation where
  resource : String
  id : String
  relation : String
  subject : Subject
  deriving BEq, Repr

structure State where
  objects : List Object
  relations : List Relation
  enrolled : List DID
  published : List (String × String × DID) := []
  pendingParents : List (String × String × DID) := []
  deriving Repr

/-- Managed Agent creation stages the child, Node parent, executor, Node
manager and placement relationships in one native transaction. A failed
transaction exposes none of them; NAC capabilities are granted only after
commit. Decision: the creator places the Agent on its creating node
(`host`, subject that node's DID `nodeDid`) in the same transaction, so on a
Vera home ownership alone never starts an Agent
(`RuntimeReconcile.Placement.ownership_alone_starts_nothing_on_a_vera_home`). -/
def commitAgentCreation (state : State) (childId creator childDid nodeId nodeDid : String)
    (commit : Bool) : State :=
  if commit then
    { state with
      objects := ⟨"agents", childId, creator⟩ :: state.objects
      relations := ⟨"agents", childId, "parent", .object "nodes" nodeId⟩ ::
        ⟨"agents", childId, "executor", .actor childDid⟩ ::
        ⟨"agents", childId, "administrator", .entitySet "nodes" nodeId "owner"⟩ ::
        ⟨"agents", childId, "administrator", .entitySet "nodes" nodeId "administrator"⟩ ::
        ⟨"agents", childId, "host", .actor nodeDid⟩ :: state.relations }
  else state

theorem aborted_agent_creation_is_unchanged (state : State)
    (childId creator childDid nodeId nodeDid : String) :
    commitAgentCreation state childId creator childDid nodeId nodeDid false = state := by rfl

theorem committed_agent_creation_retains_creator_and_parent (state : State)
    (childId creator childDid nodeId nodeDid : String) :
    (commitAgentCreation state childId creator childDid nodeId nodeDid true).objects =
      ⟨"agents", childId, creator⟩ :: state.objects ∧
    (commitAgentCreation state childId creator childDid nodeId nodeDid true).relations =
      ⟨"agents", childId, "parent", .object "nodes" nodeId⟩ ::
        ⟨"agents", childId, "executor", .actor childDid⟩ ::
        ⟨"agents", childId, "administrator", .entitySet "nodes" nodeId "owner"⟩ ::
        ⟨"agents", childId, "administrator", .entitySet "nodes" nodeId "administrator"⟩ ::
        ⟨"agents", childId, "host", .actor nodeDid⟩ :: state.relations := by
  exact ⟨rfl, rfl⟩

/-- A committed creation places the Agent on its creating node, written by
the Agent's owner, the creator. -/
theorem creation_places_the_agent_on_its_creating_node (state : State)
    (childId creator childDid nodeId nodeDid : String) :
    ⟨"agents", childId, "host", .actor nodeDid⟩ ∈
      (commitAgentCreation state childId creator childDid nodeId nodeDid true).relations ∧
    ⟨"agents", childId, creator⟩ ∈
      (commitAgentCreation state childId creator childDid nodeId nodeDid true).objects := by
  simp [commitAgentCreation]

/-- Conditional atomic-publication contract for an implementation whose native
transaction actually includes both the document and its relationships. ACP1
alone does not supply that premise when grants are made after creation. -/
def commitUserSession (state : State) (sessionId user agent agentId : String) (commit : Bool) : State :=
  if commit then
    { state with
      objects := ⟨"sessions", sessionId, user⟩ :: state.objects
      relations := ⟨"sessions", sessionId, "parent", .object "agents" agentId⟩ ::
        ⟨"sessions", sessionId, "working_agent", .actor agent⟩ ::
        ⟨"sessions", sessionId, "reader_manager", .entitySet "agents" agentId "administrator"⟩ ::
        state.relations }
  else state

theorem aborted_user_session_is_unchanged (state : State) (sessionId user agent agentId : String) :
    commitUserSession state sessionId user agent agentId false = state := by rfl

theorem committed_user_session_has_working_agent (state : State) (sessionId user agent agentId : String) :
    (commitUserSession state sessionId user agent agentId true).relations =
      ⟨"sessions", sessionId, "parent", .object "agents" agentId⟩ ::
      ⟨"sessions", sessionId, "working_agent", .actor agent⟩ ::
      ⟨"sessions", sessionId, "reader_manager", .entitySet "agents" agentId "administrator"⟩ ::
      state.relations := by rfl

/-- A fresh client reservation publishes its session and both relationships
in one native transaction. An existing session is never regranted by repeating
the reservation; an interrupted older pending publication is recovered by its
separate creator-checked recovery owner. -/
def reserveUserSession (state : State) (sessionId user agent agentId : String)
    (fresh commit : Bool) : State :=
  if fresh then commitUserSession state sessionId user agent agentId commit else state

theorem user_session_reservation_duplicate_preserves_state
    (state : State) (sessionId user agent agentId : String) (commit : Bool) :
    reserveUserSession state sessionId user agent agentId false commit = state := by rfl

theorem user_session_reservation_abort
    (state : State) (sessionId user agent agentId : String) (fresh : Bool) :
    reserveUserSession state sessionId user agent agentId fresh false = state := by
  cases fresh <;> rfl

/-- Conditional atomic-publication contract for an agent-created session and
its Agent parent; it depends on the document and grant sharing a transaction. -/
def commitAgentSession (state : State) (sessionId agent agentId : String) (commit : Bool) : State :=
  if commit then
    { state with
      objects := ⟨"sessions", sessionId, agent⟩ :: state.objects
      relations := ⟨"sessions", sessionId, "parent", .object "agents" agentId⟩ ::
        ⟨"sessions", sessionId, "working_agent", .actor agent⟩ ::
        ⟨"sessions", sessionId, "reader_manager", .entitySet "agents" agentId "administrator"⟩ ::
        state.relations }
  else state

theorem aborted_agent_session_is_unchanged (state : State) (sessionId agent agentId : String) :
    commitAgentSession state sessionId agent agentId false = state := by rfl

theorem committed_agent_session_has_parent (state : State) (sessionId agent agentId : String) :
    (commitAgentSession state sessionId agent agentId true).relations =
      ⟨"sessions", sessionId, "parent", .object "agents" agentId⟩ ::
      ⟨"sessions", sessionId, "working_agent", .actor agent⟩ ::
      ⟨"sessions", sessionId, "reader_manager", .entitySet "agents" agentId "administrator"⟩ ::
      state.relations := by rfl

/-- A User can reindex a session. Its selected Agent needs the child grant
    to supersede the resulting chunks when the Node changes its cut. -/
def commitSearchChunk (state : State) (chunk sessionId creator agent : String)
    (commit : Bool) : State :=
  if commit then
    { state with
      objects := ⟨"children", chunk, creator⟩ :: state.objects
      relations := ⟨"children", chunk, "parent", .object "sessions" sessionId⟩ ::
        ⟨"children", chunk, "working_agent", .actor agent⟩ :: state.relations }
  else state

/-- The row of an agent child and its parent, which one create stores. Whether
the creator may name that parent is its create gate (`gatedCreateAllowed`). -/
def commitAgentChild (state : State) (childId agent agentId : String) (commit : Bool) : State :=
  if commit then
    { state with
      objects := ⟨"agent_children", childId, agent⟩ :: state.objects
      relations := ⟨"agent_children", childId, "parent", .object "agents" agentId⟩ :: state.relations }
  else state

theorem aborted_agent_child_is_unchanged (state : State) (childId agent agentId : String) :
    commitAgentChild state childId agent agentId false = state := by rfl

theorem committed_agent_child_has_owner_and_parent (state : State) (childId agent agentId : String) :
    (commitAgentChild state childId agent agentId true).objects =
      ⟨"agent_children", childId, agent⟩ :: state.objects ∧
    (commitAgentChild state childId agent agentId true).relations =
      ⟨"agent_children", childId, "parent", .object "agents" agentId⟩ :: state.relations := by
  exact ⟨rfl, rfl⟩

/-- ACP1 admits a direct document create when the authenticated actor passes
the node's create gate. The new native owner is that actor; target fields do
not themselves install or authorize any relationship. This transition models
the adversarial GraphQL path, independently of trusted publishers. -/
def directCreate (state : State) (actor resource id : String)
    (authenticated nodeCreate : Bool) : State :=
  if authenticated && nodeCreate &&
      !(state.objects.any (fun object => object.resource == resource && object.id == id)) then
    { state with objects := ⟨resource, id, actor⟩ :: state.objects }
  else state

theorem direct_create_has_no_implicit_relations (state : State)
    (actor resource id : String) (authenticated nodeCreate : Bool) :
    (directCreate state actor resource id authenticated nodeCreate).relations = state.relations := by
  unfold directCreate
  split <;> rfl

theorem direct_receipt_creator_need_not_be_selected_agent
    (state : State) (actor selectedAgent id : String) (_different : actor ≠ selectedAgent)
    (fresh : state.objects.any (fun object => object.resource == "goal_receipts" && object.id == id) = false) :
    (directCreate state actor "goal_receipts" id true true).objects =
      ⟨"goal_receipts", id, actor⟩ :: state.objects := by simp [directCreate, fresh]

/-- Conditional authorization fence: this calculation is sound only if the
native transaction observes and validates the versions of all direct and
inherited ACP dependencies. ACP1's detached permission and relationship calls
alone do not establish that external premise. -/
def commitAuthorized (authorized : Bool) (observedVersion currentVersion : Nat) : Bool :=
  authorized && observedVersion == currentVersion

theorem revoked_authority_cannot_commit (version : Nat) :
    commitAuthorized true version (version + 1) = false := by simp [commitAuthorized]

theorem authority_race_cases :
    [commitAuthorized true 7 7, commitAuthorized true 7 8,
      commitAuthorized false 8 8, commitAuthorized true 7 9] =
    [true, false, false, false] := by decide

/-- Go-compatible IDs omit types and management metadata. Registration must
atomically compare the complete policy at its ID, including those fields; a
preflight read followed by an overwrite does not satisfy this contract. -/
def registerPolicy (existing : Option String) (candidate : String) : Option String :=
  match existing with
  | none => some candidate
  | some prior => if prior == candidate then some prior else none

theorem conflicting_policy_cannot_replace (prior candidate : String) (different : prior ≠ candidate) :
    registerPolicy (some prior) candidate = none := by
  simp [registerPolicy, beq_iff_eq, different]

theorem two_distinct_policy_registrations_cannot_both_win
    (left right : String) (different : left ≠ right) :
    registerPolicy (registerPolicy none left) right = none := by
  simp [registerPolicy, beq_iff_eq, different]

/-- Fuel bounds the child → session → Agent → Node hierarchy for registered
objects. Unregistered existing objects follow `nativeReadForExisting` instead;
their fail-open behavior is not represented by this lookup. Native cycle handling
is not asserted by this model. Relation targets such as session_writer are native
tuple-to-userset checks and do not inherit the automatic object-owner permission. -/
def allowedIn : List ResourceDefinition → Nat → State → DID → String → String → String → Bool
  | _, 0, _, _, _, _, _ => false
  | definitions, fuel + 1, state, actor, resource, id, permission =>
    match state.objects.find? (fun object => object.resource == resource && object.id == id),
        (definitions.find? (·.name == resource)).bind (fun r => r.permissions.find? (·.name == permission)) with
    | some object, some definition =>
      object.owner == actor || definition.relations.any (fun relation =>
        state.relations.any (fun fact => fact.resource == resource && fact.id == id &&
          fact.relation == relation && match fact.subject with
          | .actor did => did == actor
          | .wildcard => true
          | .object .. => false
          | .entitySet target targetId targetRelation =>
            allowedIn definitions fuel state actor target targetId targetRelation)) ||
      definition.parents.any (fun (relation, inherited) => state.relations.any (fun fact =>
        fact.resource == resource && fact.id == id && fact.relation == relation &&
        match fact.subject with
        | .actor _ => false
        | .wildcard => false
        | .entitySet .. => false
        | .object parentResource parentId =>
          allowedIn definitions fuel state actor parentResource parentId inherited))
    | some object, none =>
      if permission == "owner" then object.owner == actor else
      ((definitions.find? (·.name == resource)).map (fun definition =>
        definition.relations.any (·.name == permission))).getD false &&
        state.relations.any (fun fact => fact.resource == resource && fact.id == id &&
          fact.relation == permission && match fact.subject with
          | .actor did => did == actor
          | .wildcard => true
          | .object .. => false
          | .entitySet target targetId targetRelation =>
            allowedIn definitions fuel state actor target targetId targetRelation)
    | _, _ => false

/-- Document-specific ACP grants, independent of a native NAC administrator's
query DAC bypass. Native conformance observes named document permissions; ordinary
client query isolation also depends on the native node permissions it holds. -/
def allowed (fuel : Nat) (state : State) (actor resource id permission : String) : Bool :=
  allowedIn policy fuel state actor resource id permission

theorem selected_agent_can_replace_user_chunk :
    allowed 5 (commitSearchChunk { objects := [], relations := [], enrolled := [] }
      "chunk" "session" "user" "agent" true) "agent" "children" "chunk" "update" = true := by
  native_decide

theorem transport_v2_requires_an_explicit_publisher_grant :
    let initial : State := { objects := [⟨"nodes", "node", "account"⟩], relations := [], enrolled := [] }
    let delegated := { initial with relations := [⟨"nodes", "node", "transport_publisher", .actor "device"⟩] }
    (allowedIn transportV2Policy 5 initial "account" "nodes" "node" "transport_publisher",
     allowedIn transportV2Policy 5 initial "device" "nodes" "node" "transport_publisher",
     allowedIn transportV2Policy 5 delegated "device" "nodes" "node" "transport_publisher") =
      (false, false, true) := by native_decide

/-- What a read observes, given whether the reader bypasses document ACP and
what the document policy answers.

External premise (defradb.rs `LensedDocFetcher::dac_bypass` read by
`QueryRunner::lent`; upstream models `NacDacBypass.tla` and `NacOrder.lean`):
while node access control is on, a named caller that it grants `bypass-dac`
reads every document on that node, whatever document ACP answers, decided at
the read's own snapshot. The NAC owner holds every node permission, and Gents
enables NAC with the node key as owner (`with_node_acp_enabled` on a node
built with that identity), so the hosting runtime's node key reads every
document on its own node. A native admin (`GrantSets.householdOwner`) holds
`bypass-dac` too, but every request Gents makes as a managed Agent denies
itself the bypass (defradb.rs `RequestContext::with_dac_bypass_denied`),
so an Agent that is a native admin still reads only what document ACP grants
(`Configuration.toolSessionReadAllowed`).

Decision: accepted and modeled as it is. `allowed` remains the document
policy's own answer and decides every other actor, including another node's
key and every Agent. -/
def readObserved (bypass documentAcp : Bool) : Bool := bypass || documentAcp

def nativeRead (bypass : Bool) (fuel : Nat) (state : State) (actor resource id : String) : Bool :=
  readObserved bypass (allowed fuel state actor resource id "read")

/-- The hosting runtime's node key reads whatever the relationships say, so no
revocation withdraws its read. -/
theorem bypass_reads_every_document (fuel : Nat) (state : State) (actor resource id : String) :
    nativeRead true fuel state actor resource id = true := by
  simp [nativeRead, readObserved]

/-- Every actor without the bypass reads exactly what document ACP grants, so
a revocation that narrows document ACP narrows its read. -/
theorem without_bypass_document_acp_decides (fuel : Nat) (state : State)
    (actor resource id : String) :
    nativeRead false fuel state actor resource id = allowed fuel state actor resource id "read" := by
  simp [nativeRead, readObserved]

/-- A create gate `(relation, required)` admits a create only when the creator
holds `required` on the object the new document names through `relation`.
External premise (defradb.rs `db::create_gate`, `defra.acp.create_gate`): in a
governed collection DefraDB derives `relation` from the field bound to it with
`@policy(relation:)` and checks `collection.create` (`relation->required`) over
it before the create writes; under Vera, vera.rs checks it again when it
registers the document with that relationship. The parent may be created in the
same transaction, or its registration may still be owed: its recorded creator
holds every permission on it. The embedded store decides inside the transaction
and meets this. The session tier is gated only on a home whose provider meets
it. -/
def gatedCreateAllowed (definitions : List ResourceDefinition) (state : State)
    (actor resource parentResource parentId : String) : Bool :=
  match (definitions.find? (·.name == resource)).bind (·.create) with
  | none => true
  | some (_, required) => allowedIn definitions 5 state actor parentResource parentId required

/-- Whether a relationship may link a document to a parent. External premise
(defradb.rs `ZanzibarDocumentACP::check_parent_link`, run on every added
relationship): on a resource with a create gate `(relation, required)`, a
`relation` relationship names an object on which its requester holds
`required`, as at creation, so a gated document is filed under a parent only by
whoever may create under it, its owner included. Any other relationship passes.
The pinned embedded store enforces this on every relationship addition. On an
external provider only the provider can decide it: it holds once vera.rs decides
a later relationship of a gated object as a create, so a shared home needs a
Vera release with that rule. -/
def parentLinkAllowed (definitions : List ResourceDefinition) (state : State) (actor : DID)
    (relation : Relation) : Bool :=
  match (definitions.find? (·.name == relation.resource)).bind (·.create) with
  | some (parent, required) =>
    if relation.relation == parent then
      match relation.subject with
      | .object resource id => allowedIn definitions 5 state actor resource id required
      | _ => false
    else true
  | none => true

/-- A Goal's stop policy (`goal_policies`): what a blocked report does and the
user's budget ceiling. Its parent is the working Agent's Agent document, which
a User signs, so only the Agent's `session_admin` (its user owner or an
administrator) creates, updates or deletes it; the working Agent is granted
`reader` and reads it. The Goal document stays writable by its working Agent;
the policy is a separate document because ACP authorizes whole documents. -/
def goalPolicyFixture : State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"agents", "worker", "user"⟩,
      ⟨"goal_policies", "policy", "user"⟩],
    relations := [⟨"agents", "worker", "parent", .object "nodes" "node"⟩,
      ⟨"agents", "worker", "session_writer", .actor "worker"⟩,
      ⟨"agents", "worker", "executor", .actor "worker"⟩,
      ⟨"goal_policies", "policy", "parent", .object "agents" "worker"⟩,
      ⟨"goal_policies", "policy", "reader", .actor "worker"⟩],
    enrolled := [] }

theorem the_working_agent_reads_but_cannot_change_its_goal_policy :
    [allowed 5 goalPolicyFixture "worker" "goal_policies" "policy" "read",
     allowed 5 goalPolicyFixture "worker" "goal_policies" "policy" "update",
     allowed 5 goalPolicyFixture "worker" "goal_policies" "policy" "delete",
     gatedCreateAllowed policy goalPolicyFixture "worker" "goal_policies" "agents" "worker",
     allowed 5 goalPolicyFixture "user" "goal_policies" "policy" "update",
     gatedCreateAllowed policy goalPolicyFixture "user" "goal_policies" "agents" "worker",
     allowed 5 goalPolicyFixture "stranger" "goal_policies" "policy" "read"] =
    [true, false, false, false, true, true, false] := by native_decide

/-- A user's session with its working Agent, another Agent of the same Node, a
`session_writer` who may invoke the working Agent, and a reader of the
session. The other Agent and the session writer own sessions of their own. -/
def sessionTierFixture : State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"agents", "worker", "user"⟩,
      ⟨"agents", "other", "user"⟩, ⟨"sessions", "session", "user"⟩,
      ⟨"sessions", "guest-session", "guest"⟩, ⟨"sessions", "other-session", "other"⟩,
      ⟨"sessions", "replier-session", "replier"⟩,
      ⟨"session_access_grants", "grant", "user"⟩,
      ⟨"delivered_requests", "request", "user"⟩, ⟨"goal_controls", "goal", "worker"⟩],
    relations := [⟨"nodes", "node", "runtime_reader", .actor "runtime"⟩,
      ⟨"agents", "worker", "parent", .object "nodes" "node"⟩,
      ⟨"agents", "worker", "executor", .actor "worker"⟩,
      ⟨"agents", "worker", "administrator", .actor "agent-admin"⟩,
      ⟨"agents", "worker", "session_writer", .actor "guest"⟩,
      ⟨"agents", "other", "parent", .object "nodes" "node"⟩,
      ⟨"agents", "other", "executor", .actor "other"⟩,
      ⟨"sessions", "session", "parent", .object "agents" "worker"⟩,
      ⟨"sessions", "session", "working_agent", .actor "worker"⟩,
      ⟨"sessions", "session", "reader_manager", .entitySet "agents" "worker" "administrator"⟩,
      ⟨"sessions", "session", "reader", .actor "reader"⟩,
      ⟨"sessions", "session", "replier", .actor "replier"⟩,
      ⟨"sessions", "guest-session", "parent", .object "agents" "worker"⟩,
      ⟨"sessions", "guest-session", "working_agent", .actor "worker"⟩,
      ⟨"sessions", "other-session", "parent", .object "agents" "other"⟩,
      ⟨"sessions", "replier-session", "parent", .object "agents" "worker"⟩,
      ⟨"session_access_grants", "grant", "session", .object "sessions" "session"⟩,
      ⟨"session_access_grants", "grant", "reader", .actor "reader"⟩,
      ⟨"delivered_requests", "request", "parent", .object "agents" "worker"⟩,
      ⟨"delivered_requests", "request", "session", .object "sessions" "session"⟩,
      ⟨"delivered_requests", "request", "working_agent", .actor "worker"⟩,
      ⟨"goal_controls", "goal", "parent", .object "sessions" "session"⟩,
      ⟨"goal_controls", "goal", "working_agent", .actor "worker"⟩],
    enrolled := [] }

/-- The parent each session-tier gate decides on in `sessionTierFixture`. -/
def sessionTierParents : List (String × String × String) :=
  [("children", "sessions", "session"), ("delivered_requests", "sessions", "session"),
   ("goal_controls", "sessions", "session"), ("session_interrupts", "sessions", "session"),
   ("goal_receipts", "goal_controls", "goal")]

/-- Only the session's owner and its working Agent write into a session.
Another Agent of the Node, whoever may only invoke the working Agent, a reader
and an unrelated actor file nothing there, though each may write into a session of its
own. -/
theorem only_the_owner_and_working_agent_write_into_a_session :
    sessionTierParents.all (fun (resource, parentResource, parent) =>
      gatedCreateAllowed policy sessionTierFixture "worker" resource parentResource parent) &&
    ["children", "delivered_requests", "goal_controls", "session_interrupts"].all (fun resource =>
      gatedCreateAllowed policy sessionTierFixture "user" resource "sessions" "session" &&
      gatedCreateAllowed policy sessionTierFixture "guest" resource "sessions" "guest-session" &&
      gatedCreateAllowed policy sessionTierFixture "other" resource "sessions" "other-session") &&
    sessionTierParents.all (fun (resource, parentResource, parent) =>
      ["other", "guest", "reader", "stranger"].all (fun actor =>
        !gatedCreateAllowed policy sessionTierFixture actor resource parentResource parent)) =
      true := by native_decide

/-- A session `replier` may deliver requests into the granted session without
holding Agent-wide `invoke` or session `update`, and cannot file `children`,
`goal_controls`, `session_interrupts` or `session_access_grants` there. -/
theorem session_replier_delivers_requests_without_updating_session :
    [gatedCreateAllowed policy sessionTierFixture "replier" "delivered_requests" "sessions" "session",
     gatedCreateAllowed policy sessionTierFixture "replier" "children" "sessions" "session",
     gatedCreateAllowed policy sessionTierFixture "replier" "goal_controls" "sessions" "session",
     gatedCreateAllowed policy sessionTierFixture "replier" "session_interrupts" "sessions" "session",
     gatedCreateAllowed policy sessionTierFixture "replier" "session_access_grants" "sessions" "session",
     allowed 5 sessionTierFixture "replier" "sessions" "session" "read",
     allowed 5 sessionTierFixture "replier" "sessions" "session" "reply",
     allowed 5 sessionTierFixture "replier" "sessions" "session" "update"] =
      [true, false, false, false, false, true, true, false] := by native_decide

/-- Only the session owner and managers (`session->manage_access`) may create or
update `session_access_grants` for a session; `runtime_reader`, `worker`,
`reader`, `replier` and strangers cannot create or spoof grants, and
`runtime_reader` cannot read them. -/
theorem session_access_grants_require_session_manage_access :
    ["user", "agent-admin", "worker", "other", "guest", "reader", "replier", "runtime", "stranger"].map
      (fun actor =>
        gatedCreateAllowed policy sessionTierFixture actor "session_access_grants" "sessions" "session") =
      [true, true, false, false, false, false, false, false, false] ∧
    ["user", "agent-admin", "reader", "replier", "runtime", "stranger"].map
      (fun actor =>
        allowed 5 sessionTierFixture actor "session_access_grants" "grant" "read") =
      [true, true, true, false, false, false] ∧
    ["user", "agent-admin", "reader", "replier", "runtime", "stranger"].map
      (fun actor =>
        allowed 5 sessionTierFixture actor "session_access_grants" "grant" "update") =
      [true, true, false, false, false, false] := by native_decide

/-- A session is opened on an Agent by whoever may invoke it. -/
theorem only_an_invoker_opens_a_session :
    ["worker", "user", "guest", "other", "reader", "stranger"].map (fun actor =>
      gatedCreateAllowed policy sessionTierFixture actor "sessions" "agents" "worker") =
      [true, true, true, false, false, false] := by native_decide

/-- A row filed under the writer's own session is not relinked to another's. -/
theorem a_session_row_is_not_relinked_to_anothers_session :
    ["other", "guest", "reader"].all (fun actor =>
      !parentLinkAllowed policy sessionTierFixture actor
        ⟨"children", "row", "parent", .object "sessions" "session"⟩) = true := by native_decide

/-- A manual command-Task run (`command_task_runs`): created by Node
administration (`parent->update`) with `runtime_writer` granted to the hosting
Node runtime so the runtime records execution state and outcome. Ordinary Agents,
`runtime_reader`s and strangers can neither create nor read nor update it. -/
def commandTaskRunFixture : State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"agents", "worker", "user"⟩,
      ⟨"command_task_runs", "run", "user"⟩],
    relations := [⟨"nodes", "node", "administrator", .actor "admin"⟩,
      ⟨"nodes", "node", "runtime_reader", .actor "runtime"⟩,
      ⟨"nodes", "node", "runtime_reader", .actor "readonly_client"⟩,
      ⟨"agents", "worker", "parent", .object "nodes" "node"⟩,
      ⟨"agents", "worker", "executor", .actor "worker"⟩,
      ⟨"command_task_runs", "run", "parent", .object "nodes" "node"⟩,
      ⟨"command_task_runs", "run", "runtime_writer", .actor "runtime"⟩],
    enrolled := [] }

theorem only_node_administration_creates_and_runtime_updates_command_task_run :
    [gatedCreateAllowed policy commandTaskRunFixture "user" "command_task_runs" "nodes" "node",
     gatedCreateAllowed policy commandTaskRunFixture "admin" "command_task_runs" "nodes" "node",
     gatedCreateAllowed policy commandTaskRunFixture "worker" "command_task_runs" "nodes" "node",
     gatedCreateAllowed policy commandTaskRunFixture "readonly_client" "command_task_runs" "nodes" "node",
     gatedCreateAllowed policy commandTaskRunFixture "stranger" "command_task_runs" "nodes" "node",
     allowed 5 commandTaskRunFixture "user" "command_task_runs" "run" "read",
     allowed 5 commandTaskRunFixture "user" "command_task_runs" "run" "update",
     allowed 5 commandTaskRunFixture "user" "command_task_runs" "run" "delete",
     allowed 5 commandTaskRunFixture "admin" "command_task_runs" "run" "read",
     allowed 5 commandTaskRunFixture "admin" "command_task_runs" "run" "update",
     allowed 5 commandTaskRunFixture "admin" "command_task_runs" "run" "delete",
     allowed 5 commandTaskRunFixture "runtime" "command_task_runs" "run" "read",
     allowed 5 commandTaskRunFixture "runtime" "command_task_runs" "run" "update",
     allowed 5 commandTaskRunFixture "runtime" "command_task_runs" "run" "delete",
     allowed 5 commandTaskRunFixture "readonly_client" "command_task_runs" "run" "read",
     allowed 5 commandTaskRunFixture "readonly_client" "command_task_runs" "run" "update",
     allowed 5 commandTaskRunFixture "readonly_client" "command_task_runs" "run" "delete",
     allowed 5 commandTaskRunFixture "worker" "command_task_runs" "run" "read",
     allowed 5 commandTaskRunFixture "worker" "command_task_runs" "run" "update",
     allowed 5 commandTaskRunFixture "stranger" "command_task_runs" "run" "read"] =
    [true, true, false, false, false,
     true, true, true,
     true, false, true,
     true, true, false,
     false, false, false,
     false, false, false] := by native_decide

theorem command_task_runs_reach_nothing :
    policy.all (fun resource => resource.relations.all (fun relation =>
      relation.types.all (fun type =>
        !(type == "command_task_runs" || type.startsWith "command_task_runs->")))) = true := by
  native_decide

/-- An Agent-created Agent is owned by the creating Agent. The Node parent
separately gives its user owner inherited control; an ungranted sibling has no
access merely because it belongs to the same runtime. -/
def agentCreatedAgentFixture : State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"agents", "child", "creator"⟩],
    relations := [⟨"agents", "child", "parent", .object "nodes" "node"⟩],
    enrolled := [] }

theorem agent_creator_and_node_owner_control_child :
    [allowed 5 agentCreatedAgentFixture "creator" "agents" "child" "read",
     allowed 5 agentCreatedAgentFixture "creator" "agents" "child" "update",
     allowed 5 agentCreatedAgentFixture "user" "agents" "child" "read",
     allowed 5 agentCreatedAgentFixture "user" "agents" "child" "update",
     allowed 5 agentCreatedAgentFixture "sibling" "agents" "child" "read",
     allowed 5 agentCreatedAgentFixture "sibling" "agents" "child" "update"] =
    [true, true, true, true, false, false] := by native_decide

/-- After an Agent is admitted, each effect is authorized as that Agent by
DefraDB. An invoker does not narrow the Agent's principal or intersect its
document permissions. Granting `invoke` therefore makes the Agent's configured
authority reachable to its invokers; ordinary native ACP still decides each
effect. -/
def agentEffectAllowed (state : State) (agent : DID) (resource id permission : String) : Bool :=
  allowed 5 state agent resource id permission

theorem agent_effect_is_its_native_document_authority (state : State) (agent : DID)
    (resource id permission : String) :
    agentEffectAllowed state agent resource id permission =
      allowed 5 state agent resource id permission := rfl

/-- Unattended work uses the Agent's standing, user-granted native authority;
it does not require an online requester. This is a configuration premise for
the work, not a separate document authorization mechanism. -/
def unattendedEffectAllowed (standingUserGrant : Bool) (state : State) (agent : DID)
    (resource id permission : String) : Bool :=
  standingUserGrant && agentEffectAllowed state agent resource id permission

/-- Configured subagent targets and pack grants must expose only authority that
each of the parent Agent's invokers may reach. This is an obligation on the
person configuring those grants, not an additional runtime authorization layer. -/
def configuredAuthorityPremise (invokers resources : List String)
    (configured : String → Bool) (mayReach : String → String → Bool) : Prop :=
  ∀ invoker, invoker ∈ invokers → ∀ resource, resource ∈ resources →
    configured resource = true → mayReach invoker resource = true

theorem configured_authority_is_reachable (invokers resources : List String)
    (configured : String → Bool) (mayReach : String → String → Bool)
    (premise : configuredAuthorityPremise invokers resources configured mayReach)
    (invoker resource : String) (invokerMember : invoker ∈ invokers)
    (resourceMember : resource ∈ resources) (enabled : configured resource = true) :
    mayReach invoker resource = true :=
  premise invoker invokerMember resource resourceMember enabled

/-- A subagent result becomes available through the parent when it has been
delivered as a child of that readable parent session. This does not imply a
direct grant to the subagent's session or documents. -/
def returnedResultReadable (state : State) (reader result : String) : Bool :=
  allowed 5 state reader "children" result "read"

theorem parent_owner_reads_returned_result :
    returnedResultReadable
      { objects := [⟨"sessions", "parent", "user"⟩, ⟨"children", "result", "agent"⟩],
        relations := [⟨"children", "result", "parent", .object "sessions" "parent"⟩],
        enrolled := [] } "user" "result" = true := by native_decide

theorem enrollment_grants_no_document_access_in (definitions : List ResourceDefinition)
    (fuel : Nat) (state : State) (enrolled : List DID) (actor resource id permission : String) :
    allowedIn definitions fuel { state with enrolled := enrolled } actor resource id permission =
      allowedIn definitions fuel state actor resource id permission := by
  induction fuel generalizing actor resource id permission with
  | zero => rfl
  | succ fuel ih => simp only [allowedIn]; simp_all

theorem enrollment_grants_no_document_access (fuel : Nat) (state : State)
    (enrolled : List DID) (actor resource id permission : String) :
    allowed fuel { state with enrolled := enrolled } actor resource id permission =
      allowed fuel state actor resource id permission :=
  enrollment_grants_no_document_access_in policy fuel state enrolled actor resource id permission

/-- Native relationship management accepts the document owner or a subject
of an explicitly declared manager relation on the same document. Entity-set
managers use the same native relation evaluation as document reads. -/
def mayManage (state : State) (actor : DID) (relation : Relation) : Bool :=
  match policy.find? (·.name == relation.resource),
      state.objects.find? (fun object => object.resource == relation.resource && object.id == relation.id) with
  | some definition, some object =>
      relation.relation != "owner" &&
        (object.owner == actor || definition.relations.any (fun manager =>
          manager.manages.contains relation.relation &&
          allowed 8 state actor relation.resource relation.id manager.name))
  | _, _ => false

/-- The importer joins only newly archived sessions to its target Agent's
worker set. A manager can add or remove a worker on that Agent, including
itself. The role alone does not make the manager a worker. -/
def archiveExample (granted : Bool) : State :=
  { objects := [⟨"agents", "a", "owner"⟩, ⟨"sessions", "archive", "owner"⟩,
      ⟨"sessions", "ordinary", "owner"⟩]
    relations := [⟨"sessions", "archive", "parent", .object "agents" "a"⟩,
      ⟨"sessions", "ordinary", "parent", .object "agents" "a"⟩,
      ⟨"sessions", "archive", "archive", .entitySet "agents" "a" "archive_worker"⟩,
      ⟨"agents", "a", "administrator", .actor "admin"⟩,
      ⟨"agents", "a", "archive_manager", .actor "manager"⟩] ++
      (if granted then [⟨"agents", "a", "archive_worker", .actor "worker"⟩] else [])
    enrolled := [] }

theorem archive_worker_is_scoped_and_revocable :
    let has := fun grant id perm => allowed 8 (archiveExample grant) "worker" "sessions" id perm
    has true "archive" "read" = true ∧ has true "archive" "update" = true ∧
    has true "archive" "delete" = false ∧ has true "ordinary" "read" = false ∧
    has true "ordinary" "update" = false ∧ has false "archive" "read" = false ∧
    has false "archive" "update" = false := by native_decide

theorem archive_manager_manages_only_workers :
    let manages := fun actor relation => mayManage (archiveExample true) actor
      ⟨"agents", "a", relation, .actor "other"⟩
    manages "owner" "archive_manager" = true ∧ manages "admin" "archive_manager" = false ∧
    manages "owner" "archive_worker" = true ∧ manages "admin" "archive_worker" = false ∧
    manages "manager" "archive_worker" = true ∧ manages "manager" "archive_manager" = false ∧
    manages "manager" "administrator" = false ∧ manages "worker" "archive_worker" = false ∧
    allowed 8 (archiveExample true) "manager" "sessions" "archive" "read" = false := by native_decide

/-- No relation of the policy manages `host`. -/
theorem no_relation_manages_host :
    (policy.all fun resource => resource.relations.all fun relation =>
      !relation.manages.contains "host") = true := by native_decide

/-- No permission and no userset reads `host`, so holding it grants nothing. -/
theorem a_host_grants_no_permission :
    (policy.all fun resource =>
      (resource.permissions.all fun permission => !permission.relations.contains "host") &&
      resource.relations.all fun relation =>
        relation.types.all fun type => !type.endsWith "->host") = true := by native_decide

/-- Only an Agent's owner places it: a `host` relationship is managed by no
relation, so its native owner is the only actor that may write or delete one. -/
theorem only_the_owner_places_an_agent (state : State) (actor : DID) (relation : Relation)
    (host : relation.relation = "host") (h : mayManage state actor relation = true) :
    ∃ object, state.objects.find? (fun object =>
        object.resource == relation.resource && object.id == relation.id) = some object ∧
      object.owner = actor := by
  unfold mayManage at h
  split at h
  · rename_i definition object hdef hobj
    simp only [Bool.and_eq_true, Bool.or_eq_true, List.any_eq_true] at h
    rcases h with ⟨_, owner | ⟨manager, hmanager, manages, _⟩⟩
    · exact ⟨object, hobj, by simpa using owner⟩
    · have all := no_relation_manages_host
      simp only [List.all_eq_true, Bool.not_eq_true'] at all
      have := all definition (List.mem_of_find?_eq_some hdef) manager hmanager
      rw [host] at manages
      simp_all
  · simp at h

/-- The two manager usersets are published with the exact physical Node on
creation. Removing either tuple or a Node administrator grant is a native
revocation; an ordinary update does not recreate it. -/
def nodeManagerFixture : State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"nodes", "other-node", "other-user"⟩,
      ⟨"configuration", "config", "creator-agent"⟩,
      ⟨"workspace_roots", "root", "creator-agent"⟩,
      ⟨"agents", "agent", "creator-agent"⟩],
    relations := [⟨"nodes", "node", "administrator", .actor "admin"⟩,
      ⟨"nodes", "other-node", "administrator", .actor "other-admin"⟩,
      ⟨"configuration", "config", "parent", .object "nodes" "node"⟩,
      ⟨"configuration", "config", "selection_manager", .entitySet "nodes" "node" "owner"⟩,
      ⟨"configuration", "config", "selection_manager", .entitySet "nodes" "node" "administrator"⟩,
      ⟨"workspace_roots", "root", "parent", .object "nodes" "node"⟩,
      ⟨"workspace_roots", "root", "reader_manager", .entitySet "nodes" "node" "owner"⟩,
      ⟨"workspace_roots", "root", "reader_manager", .entitySet "nodes" "node" "administrator"⟩,
      ⟨"agents", "agent", "parent", .object "nodes" "node"⟩,
      ⟨"agents", "agent", "administrator", .entitySet "nodes" "node" "owner"⟩,
      ⟨"agents", "agent", "administrator", .entitySet "nodes" "node" "administrator"⟩],
    enrolled := [] }

theorem node_owner_and_admin_manage_selection :
    mayManage nodeManagerFixture "user" ⟨"configuration", "config", "selected_by", .actor "agent"⟩ = true ∧
    mayManage nodeManagerFixture "admin" ⟨"configuration", "config", "selected_by", .actor "agent"⟩ = true := by
  native_decide

theorem manager_does_not_control_other_relations :
    mayManage nodeManagerFixture "admin" ⟨"configuration", "config", "writer", .actor "agent"⟩ = false ∧
    mayManage nodeManagerFixture "other-admin" ⟨"workspace_roots", "root", "reader", .actor "agent"⟩ = false := by
  native_decide

inductive Action where
  | grant (relation : Relation)
  | revoke (relation : Relation)
  | grantAs (actor : DID) (relation : Relation)
  | revokeAs (actor : DID) (relation : Relation)
  | check (actor : DID) (resource id permission : String)
  deriving Repr

def apply (state : State) : Action → State
  | .grant relation => { state with relations := relation :: state.relations }
  | .revoke relation => { state with relations := state.relations.filter (· != relation) }
  | .grantAs actor relation => if mayManage state actor relation then
      { state with relations := relation :: state.relations } else state
  | .revokeAs actor relation => if mayManage state actor relation then
      { state with relations := state.relations.filter (· != relation) } else state
  | .check .. => state

/-- Document ACP is monotone in relationship tuples: no permission expression
subtracts, so a check that passes with fewer tuples passes with more. -/
theorem allowedIn_mono (definitions : List ResourceDefinition) (fuel : Nat) (narrowed state : State)
    (objects : narrowed.objects = state.objects)
    (sub : ∀ r, r ∈ narrowed.relations → r ∈ state.relations)
    (actor resource id permission : String)
    (h : allowedIn definitions fuel narrowed actor resource id permission = true) :
    allowedIn definitions fuel state actor resource id permission = true := by
  induction fuel generalizing actor resource id permission with
  | zero => simp [allowedIn] at h
  | succ fuel ih =>
    simp only [allowedIn] at h ⊢
    rw [objects] at h
    split at h
    · rename_i object definition hobj hdef
      simp only [Bool.or_eq_true, List.any_eq_true] at h ⊢
      rcases h with (h | ⟨rel, hrel, fact, hmem, hfact⟩) | ⟨⟨rel, inh⟩, hrel, fact, hmem, hfact⟩
      · exact Or.inl (Or.inl h)
      · refine Or.inl (Or.inr ⟨rel, hrel, fact, sub _ hmem, ?_⟩)
        rcases fact with ⟨_, _, _, subject⟩
        cases subject <;> simp only [Bool.and_eq_true] at hfact ⊢ <;>
          first | exact hfact | exact ⟨hfact.1, ih _ _ _ _ hfact.2⟩
      · refine Or.inr ⟨⟨rel, inh⟩, hrel, fact, sub _ hmem, ?_⟩
        rcases fact with ⟨_, _, _, subject⟩
        cases subject <;> simp only [Bool.and_eq_true] at hfact ⊢ <;>
          first | exact hfact | exact ⟨hfact.1, ih _ _ _ _ hfact.2⟩
    · rename_i object hobj hdef
      split at h
      · rename_i hperm
        rw [if_pos hperm]
        exact h
      · rename_i hperm
        rw [if_neg hperm]
        simp only [Bool.and_eq_true, List.any_eq_true] at h ⊢
        rcases h with ⟨hdefs, fact, hmem, hfact⟩
        refine ⟨hdefs, fact, sub _ hmem, ?_⟩
        rcases fact with ⟨_, _, _, subject⟩
        cases subject <;> simp only [Bool.and_eq_true] at hfact ⊢ <;>
          first | exact hfact | exact ⟨hfact.1, ih _ _ _ _ hfact.2⟩
    · simp at h

theorem allowed_mono (fuel : Nat) (narrowed state : State)
    (objects : narrowed.objects = state.objects)
    (sub : ∀ r, r ∈ narrowed.relations → r ∈ state.relations)
    (actor resource id permission : String)
    (h : allowed fuel narrowed actor resource id permission = true) :
    allowed fuel state actor resource id permission = true :=
  allowedIn_mono policy fuel narrowed state objects sub actor resource id permission h

theorem mayManage_mono (narrowed state : State)
    (objects : narrowed.objects = state.objects)
    (sub : ∀ r, r ∈ narrowed.relations → r ∈ state.relations)
    (actor : DID) (relation : Relation)
    (h : mayManage narrowed actor relation = true) : mayManage state actor relation = true := by
  unfold mayManage at h ⊢
  rw [objects] at h
  split at h
  · rename_i definition object _ _
    simp only [Bool.and_eq_true, Bool.or_eq_true, List.any_eq_true] at h ⊢
    rcases h with ⟨notOwner, owner | ⟨manager, hmanager, manages, hallowed⟩⟩
    · exact ⟨notOwner, Or.inl owner⟩
    · exact ⟨notOwner, Or.inr ⟨manager, hmanager, manages,
        allowed_mono 8 narrowed state objects sub _ _ _ _ hallowed⟩⟩
  · simp at h

/-- Revoking only narrows: whatever any actor may do after a relationship is
removed, it could do before. A revoke admitted by `delete-dac-relation`
therefore never widens what an Agent, or anyone else, can see or reach. -/
theorem revocation_only_narrows (state : State) (revoker : DID) (relation : Relation)
    (fuel : Nat) (actor resource id permission : String)
    (h : allowed fuel (apply state (.revokeAs revoker relation)) actor resource id permission = true) :
    allowed fuel state actor resource id permission = true := by
  simp only [apply] at h
  split at h
  · refine allowed_mono fuel { state with relations := state.relations.filter (· != relation) }
      state rfl ?_ _ _ _ _ h
    intro r hr
    exact (List.mem_filter.mp hr).1
  · exact h

/-- Revoking never confers relation management on anyone. -/
theorem revocation_never_widens_management (state : State) (revoker actor : DID)
    (revoked relation : Relation)
    (h : mayManage (apply state (.revokeAs revoker revoked)) actor relation = true) :
    mayManage state actor relation = true := by
  simp only [apply] at h
  split at h
  · refine mayManage_mono { state with relations := state.relations.filter (· != revoked) }
      state rfl ?_ _ _ h
    intro r hr
    exact (List.mem_filter.mp hr).1
  · exact h

/-- Decision: whoever may grant access on a document may revoke it. Native relationship management admits grants and
revokes through the one gate `mayManage`; a grant only adds a tuple, so the
grantor keeps the standing that admitted it and its revoke removes exactly
that tuple. -/
theorem grantor_may_revoke (state : State) (actor : DID) (relation : Relation)
    (granted : mayManage state actor relation = true) :
    mayManage (apply state (.grantAs actor relation)) actor relation = true ∧
      (apply (apply state (.grantAs actor relation)) (.revokeAs actor relation)).relations =
        (relation :: state.relations).filter (· != relation) := by
  have shape : apply state (.grantAs actor relation) =
      { state with relations := relation :: state.relations } := by
    simp [apply, granted]
  have after : mayManage { state with relations := relation :: state.relations } actor relation = true := by
    refine mayManage_mono state { state with relations := relation :: state.relations } rfl ?_ _ _ granted
    intro r hr
    exact List.mem_cons_of_mem _ hr
  rw [shape]
  exact ⟨after, by simp [apply, after]⟩

/-- The role on one physical Agent controls each explicitly linked document.
Revocation does not remove an independent direct document grant. -/
def agentConfigWriterFixture : State :=
  { nodeManagerFixture with relations :=
    ⟨"agents", "agent", "config_writer", .actor "engineer"⟩ ::
    ⟨"configuration", "config", "writer", .entitySet "agents" "agent" "config_writer"⟩ ::
    ⟨"configuration", "config", "selection_manager", .entitySet "agents" "agent" "config_writer"⟩ ::
    ⟨"configuration", "config", "writer", .actor "direct"⟩ :: nodeManagerFixture.relations }

def agentConfigWriterRevoked : State :=
  apply agentConfigWriterFixture (.revoke ⟨"agents", "agent", "config_writer", .actor "engineer"⟩)

theorem agent_config_writer_role_revocation_is_scoped :
    allowed 8 agentConfigWriterFixture "engineer" "configuration" "config" "update" = true ∧
    mayManage agentConfigWriterFixture "engineer" ⟨"configuration", "config", "selected_by", .actor "target"⟩ = true ∧
    allowed 8 agentConfigWriterRevoked "engineer" "configuration" "config" "update" = false ∧
    mayManage agentConfigWriterRevoked "engineer" ⟨"configuration", "config", "selected_by", .actor "target"⟩ = false ∧
    allowed 8 agentConfigWriterRevoked "direct" "configuration" "config" "update" = true := by
  native_decide

/-- ACP1 owners can manage their own document relationships. A parent tuple
does not prove that the owner was authorized to use the target; that must be
established by another trusted boundary or by a native create constraint. -/
def trialBase : State :=
  { objects := [⟨"sessions", "victim-session", "victim"⟩,
      ⟨"goal_controls", "command", "victim"⟩],
    relations := [], enrolled := [] }

def forgedChild : State :=
  apply (directCreate trialBase "attacker" "children" "forged" true true)
    (.grantAs "attacker" ⟨"children", "forged", "parent", .object "sessions" "victim-session"⟩)

theorem owner_can_attach_unverified_parent :
    allowed 5 forgedChild "victim" "children" "forged" "read" = true := by native_decide

/-- The receipt creator and the reader grant are separate ACP1 operations. A
crash or observer between them can see the document before its intended reader
is granted access; an atomic combined transaction is an additional premise. -/
def receiptBeforeGrant : State :=
  directCreate trialBase "agent" "goal_receipts" "receipt" true true

def receiptAfterGrant : State :=
  apply receiptBeforeGrant
    (.grantAs "agent" ⟨"goal_receipts", "receipt", "parent", .object "goal_controls" "command"⟩)

theorem receipt_grant_window :
    (allowed 5 receiptBeforeGrant "agent" "goal_receipts" "receipt" "read",
     allowed 5 receiptBeforeGrant "victim" "goal_receipts" "receipt" "read",
     allowed 5 receiptAfterGrant "victim" "goal_receipts" "receipt" "read") =
      (true, false, true) := by native_decide

/-- Receipt trust requires a valid signature over the exact command-bound
payload under the selected agent's DID. ACP1 ownership and a parent tuple do
not authenticate that signature. The Boolean is the cryptographic verifier's
external result for that payload and DID. -/
def acceptGoalReceipt (selectedAgent signer : DID) (signatureValid : Bool) : Bool :=
  signatureValid && signer == selectedAgent

theorem receipt_with_other_signer_is_rejected (selectedAgent signer : DID)
    (different : signer ≠ selectedAgent) (signatureValid : Bool) :
    acceptGoalReceipt selectedAgent signer signatureValid = false := by
  simp [acceptGoalReceipt, beq_iff_eq, different]

/-- The ACP1 trial assumes authenticated node writers follow the trusted
publication protocol. This is an operating premise, not document isolation
against a malicious enrolled writer, which can use `directCreate` and
owner-managed relationships. A pending marker records unfinished grants; the
marker and its owner are themselves subject to ordinary ACP1 mutations. -/
structure PendingPublication where
  committed : Bool
  pending : Bool
  parentGranted : Bool
  readerGranted : Bool
  deriving Repr

def beginPublication : PendingPublication := ⟨true, true, false, false⟩

/-- Grant success means the native operation completed with the relation
present, including an idempotent already-present result. Failure preserves the
prior state so a sweep can retry it. -/
def grantParent (state : PendingPublication) (succeeded : Bool) : PendingPublication :=
  { state with parentGranted := state.parentGranted || succeeded }

def grantReader (state : PendingPublication) (succeeded : Bool) : PendingPublication :=
  { state with readerGranted := state.readerGranted || succeeded }

def clearPublicationMarker (state : PendingPublication) : PendingPublication :=
  if state.committed && state.parentGranted && state.readerGranted then
    { state with pending := false }
  else state

def sweepPublication (state : PendingPublication) (parentOk readerOk : Bool) : PendingPublication :=
  if state.pending then
    clearPublicationMarker (grantReader (grantParent state parentOk) readerOk)
  else state

/-- A receipt is filed under its command by its own create, so it is readable
through that parent while its reader grant is still pending. -/
def beginFiledPublication : PendingPublication :=
  { beginPublication with parentGranted := true }

theorem filed_publication_completes_with_its_reader_grant :
    (sweepPublication beginFiledPublication true false).pending = true ∧
      (sweepPublication beginFiledPublication true true).pending = false := by decide

theorem failed_grants_remain_pending :
    (sweepPublication beginPublication false false).pending = true := by rfl

theorem subsequent_successful_sweep_completes :
    let failed := sweepPublication beginPublication false false
    let repaired := sweepPublication failed true true
    repaired.pending = false ∧ repaired.parentGranted = true ∧ repaired.readerGranted = true := by decide

theorem single_failed_grant_does_not_clear_marker :
    (sweepPublication beginPublication true false).pending = true ∧
      (sweepPublication beginPublication false true).pending = true := by decide

/-- An owner may revoke a relationship after completion. A cleared marker is
not proof that grants still exist unless their current state is re-observed. -/
def ownerRevokesParent (state : PendingPublication) : PendingPublication :=
  { state with parentGranted := false }

theorem completed_marker_does_not_fence_owner_revocation :
    let completed := sweepPublication beginPublication true true
    let revoked := ownerRevokesParent completed
    revoked.pending = false ∧ revoked.parentGranted = false := by decide

/-- A deferred publication records an unlinked document before the owner grants
its parent and marks the link complete. Grant success includes an already-present
result. A retry must preserve a successful grant; visibility and cursor
advancement remain separate observations. -/
structure ParentPublication where
  committed : Bool
  parentGranted : Bool
  parentLinked : Bool
  deriving Repr, DecidableEq

def beginParentPublication : ParentPublication := ⟨true, false, false⟩

def repairParent (state : ParentPublication) (grantSucceeded markSucceeded : Bool) : ParentPublication :=
  let granted := state.parentGranted || grantSucceeded
  { state with
    parentGranted := granted
    parentLinked := state.parentLinked || (state.committed && granted && markSucceeded) }

theorem failed_parent_grant_cannot_mark_linked :
    (repairParent beginParentPublication false true).parentLinked = false := by rfl

theorem grant_survives_failed_marker_and_retry_completes :
    let interrupted := repairParent beginParentPublication true false
    let retried := repairParent interrupted false true
    interrupted.parentGranted = true ∧ interrupted.parentLinked = false ∧
      retried.parentGranted = true ∧ retried.parentLinked = true := by decide

/-- Recovery may authenticate a creator independently of writable row metadata
and compare it with native ownership. The check binds context; actual relation
management remains a native ACP1 operation. Missing or conflicting evidence
cannot select a node or another agent as a substitute actor.

External premise (defradb.rs): outside a native transaction a relationship
change also requires node `get-collection`, which every document write
requires too, so an Agent creator holds it through its baseline
(`NodeProvisioning.requiredPermissions`). Fork-child repair commits the grant
and the marker in one native transaction as the creator for
atomicity, so only the `grantSucceeded = markSucceeded` outcomes arise
there; the unequal outcomes remain modeled for children whose grant committed
separately. -/
def recoverParent (state : ParentPublication)
    (nativeOwner claimedCreator authenticatedCreator : Option DID)
    (grantSucceeded markSucceeded : Bool) : ParentPublication :=
  if nativeOwner.isSome && nativeOwner == claimedCreator && nativeOwner == authenticatedCreator then
    repairParent state grantSucceeded markSucceeded
  else state

theorem forged_creator_metadata_cannot_select_recovery_actor :
    recoverParent beginParentPublication (some "agent") (some "other") (some "agent") true true =
      beginParentPublication := by decide

theorem missing_authenticated_creator_cannot_select_recovery_actor :
    recoverParent beginParentPublication (some "agent") (some "agent") none true true =
      beginParentPublication := by decide

theorem authenticated_parent_recovery_is_idempotent :
    let once := recoverParent beginParentPublication (some "agent") (some "agent")
      (some "agent") true true
    recoverParent once (some "agent") (some "agent") (some "agent") true true = once := by decide

def ownerRevokesLinkedParent (state : ParentPublication) : ParentPublication :=
  { state with parentGranted := false }

theorem linked_marker_does_not_fence_later_revocation :
    let linked := repairParent beginParentPublication true true
    let revoked := ownerRevokesLinkedParent linked
    revoked.parentLinked = true ∧ revoked.parentGranted = false := by decide

/-- A worker that already observed an incomplete marker can finish a detached
grant after a concurrent owner completes and then revokes the relationship.
ACP1 supplies no commit fence for that stale observation. -/
def finishStaleParentGrant (state : ParentPublication)
    (observedIncomplete grantSucceeded : Bool) : ParentPublication :=
  if observedIncomplete && grantSucceeded then { state with parentGranted := true } else state

theorem stale_repair_can_restore_revoked_parent :
    let linked := repairParent beginParentPublication true true
    let revoked := ownerRevokesLinkedParent linked
    let stale := finishStaleParentGrant revoked true true
    stale.parentLinked = true ∧ stale.parentGranted = true := by decide

theorem completed_marker_does_not_schedule_new_repair :
    let linked := repairParent beginParentPublication true true
    let revoked := ownerRevokesLinkedParent linked
    finishStaleParentGrant revoked false true = revoked := by rfl

/-- An actor-scoped lookup precedes a separate ACP1 relationship operation.
An absent or hidden Agent has the same observation. Native document ACP cannot
fence a document replacement between the lookup and the relationship grant, so
the outcome takes no generation: a later native manager decision does not
establish that the lookup still names a live document of the same generation. -/
structure SelfConfigAttempt where
  present : Bool
  visible : Bool
  nativeAllows : Bool
  deriving Repr

def selfConfigOutcome (attempt : SelfConfigAttempt) : String :=
  if !attempt.present || !attempt.visible then "unavailable"
  else if attempt.nativeAllows then "applied" else "denied"

theorem self_config_absent_and_hidden_are_indistinguishable :
    selfConfigOutcome ⟨false, false, false⟩ =
      selfConfigOutcome ⟨true, false, true⟩ := by rfl

/-- Desired-state creation commits before ACP1 relationship operations. The
creator receives the remaining grants after a reported failure, but a process
crash loses that in-memory result. Replaying the desired configuration cannot
infer which missing relations were intentionally revoked after publication. -/
structure ConfigPublication where
  committed : Bool
  grantsComplete : Bool
  incompleteReported : Bool
  deriving Repr, DecidableEq

def finishConfigPublication (grantOk crashed : Bool) : ConfigPublication :=
  ⟨true, grantOk, !grantOk && !crashed⟩

theorem config_grant_failure_reports_committed_incomplete :
    finishConfigPublication false false = ⟨true, false, true⟩ := by rfl

theorem config_crash_loses_incomplete_report :
    finishConfigPublication false true = ⟨true, false, false⟩ := by rfl

/-- An ambiguous commit response cannot establish whether any document exists;
blind transaction replay would treat a committed creation as an update and lose
its grants. The caller must retain the intended grants and resolve the outcome. -/
def configMayReplay (commitConfirmedAbsent hasGrants : Bool) : Bool :=
  commitConfirmedAbsent || !hasGrants

theorem ambiguous_config_commit_with_grants_cannot_replay :
    configMayReplay false true = false := by rfl

theorem config_revocation_is_indistinguishable_from_missing_grant :
    (finishConfigPublication false true).grantsComplete =
      ({ finishConfigPublication true false with grantsComplete := false } : ConfigPublication).grantsComplete := by rfl

/-- A node-level permission is an independent gate. Giving two authenticated
actors the same node permission says nothing about which Agent documents they
may access. -/
def nodeGateAllows (nodePermission : Bool) (_actor _selectedAgent : DID) : Bool :=
  nodePermission

theorem node_gate_does_not_distinguish_agents (first second agent : DID) :
    nodeGateAllows true first agent = nodeGateAllows true second agent := by rfl

def twoAgentFixture : State :=
  { objects := [⟨"agents", "first-agent", "first"⟩,
      ⟨"agents", "second-agent", "second"⟩], relations := [], enrolled := [] }

theorem node_gate_does_not_grant_other_agent_document_access :
    nodeGateAllows true "second" "first-agent" = true ∧
      allowed 5 twoAgentFixture "second" "agents" "first-agent" "update" = false := by native_decide

/-- DefraDB's current ACP1 document check treats a policy-bound existing object
without an owner registration as readable. Enabling a policy on legacy rows
therefore needs a native fail-closed premise or verified registration first. -/
def nativeReadForExisting (registered permissionGranted : Bool) : Bool :=
  !registered || permissionGranted

theorem unregistered_existing_object_is_readable :
    nativeReadForExisting false false = true := by rfl

structure QueuedAuthority where
  observed : Bool
  current : Bool
  executed : Bool
  deriving Repr

def revokeQueued (state : QueuedAuthority) : QueuedAuthority :=
  { state with current := false }

/-- A permission observed before enqueue does not authenticate a later
execution. The fresh observation and its effect must share a conflict-validated
native transaction for revocation before execution to be decisive. -/
def executeWithCachedPermission (state : QueuedAuthority) : QueuedAuthority :=
  { state with executed := state.observed }

def executeWithCurrentPermission (state : QueuedAuthority) : QueuedAuthority :=
  { state with executed := state.current }

theorem queued_revocation_needs_current_permission :
    let revoked := revokeQueued ⟨true, true, false⟩
    (executeWithCachedPermission revoked).executed = true ∧
      (executeWithCurrentPermission revoked).executed = false := by decide

/-- Whether the hosting runtime may use a document it reads: a credential it
serves with, a backend it lists or probes, the Node whose hop cap bounds a
spawn or whose chunking cuts an index, or the Node through which it admits
agent creation. It is document
ACP's own `read` answer for the runtime's DID, never what its read observes.

Decision: the read past document ACP (`readObserved`) stays, and "may use" is a separate
decision from "can read", so revoking `runtime_reader` on the Node or
`runtime_writer` on a credential still stops the runtime from using them.
External premise: DefraDB answers this through a named document capability
check for an explicit DID (`DocumentAccessMode::Named`), which evaluates the
document policy with the `bypass-dac` read switched off, on the snapshot of
the transaction that makes the use. A use is decided in the same transaction
as its effect (`queued_revocation_needs_current_permission`). -/
def runtimeMayUse (fuel : Nat) (state : State) (runtime resource id : String) : Bool :=
  allowed fuel state runtime resource id "read"

/-- What the runtime acts on: a document it observes and may use. -/
def usedRead (bypass : Bool) (fuel : Nat) (state : State) (runtime resource id : String) : Bool :=
  nativeRead bypass fuel state runtime resource id && runtimeMayUse fuel state runtime resource id

/-- Use is the read an actor without the bypass would observe. -/
theorem runtime_use_is_the_read_without_bypass (fuel : Nat) (state : State)
    (runtime resource id : String) :
    runtimeMayUse fuel state runtime resource id = nativeRead false fuel state runtime resource id := by
  simp [runtimeMayUse, nativeRead, readObserved]

/-- The bypass changes what the runtime reads, never what it uses. -/
theorem bypass_does_not_change_use (fuel : Nat) (state : State) (runtime resource id : String) :
    usedRead true fuel state runtime resource id = usedRead false fuel state runtime resource id := by
  cases h : runtimeMayUse fuel state runtime resource id <;>
    simp_all [usedRead, nativeRead, readObserved, runtimeMayUse]

/-- A revocation never widens use. -/
theorem revocation_never_widens_use (fuel : Nat) (state : State) (relation : Relation)
    (runtime resource id : String)
    (h : runtimeMayUse fuel (apply state (.revoke relation)) runtime resource id = true) :
    runtimeMayUse fuel state runtime resource id = true :=
  allowed_mono fuel (apply state (.revoke relation)) state rfl
    (fun _ member => (List.mem_filter.mp member).1) runtime resource id "read" h

/-- The runtime work whose use `runtimeMayUse` decides, and the document deciding it. -/
inductive RuntimeUse where
  | oauthCredential
  | backend
  | hopCap
  | memoryChunking
  | agentCreation
  deriving BEq, DecidableEq, Repr

def RuntimeUse.all : List RuntimeUse :=
  [.oauthCredential, .backend, .hopCap, .memoryChunking, .agentCreation]

def RuntimeUse.wire : RuntimeUse → String
  | .oauthCredential => "oauth_credential"
  | .backend => "backend"
  | .hopCap => "hop_cap"
  | .memoryChunking => "memory_chunking"
  | .agentCreation => "agent_creation"

/-- An `OAuthCredential` is `secret_configuration` and an
`InferenceBackendMetadata` is `shared_inference_backends`, each with the Node as parent;
the hop cap, chunking and agent creation read the Node itself. -/
def RuntimeUse.document : RuntimeUse → String × String
  | .oauthCredential => ("secret_configuration", "credential")
  | .backend => ("shared_inference_backends", "backend")
  | .hopCap => ("nodes", "node")
  | .memoryChunking => ("nodes", "node")
  | .agentCreation => ("nodes", "node")

/-- A User-owned Node granting `runtime_reader`, a credential it parents that
grants `runtime_writer`, and a backend it parents. -/
def runtimeUseFixture : State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"secret_configuration", "credential", "user"⟩,
      ⟨"shared_inference_backends", "backend", "user"⟩],
    relations := [⟨"nodes", "node", "runtime_reader", .actor "runtime"⟩,
      ⟨"secret_configuration", "credential", "parent", .object "nodes" "node"⟩,
      ⟨"secret_configuration", "credential", "runtime_writer", .actor "runtime"⟩,
      ⟨"shared_inference_backends", "backend", "parent", .object "nodes" "node"⟩],
    enrolled := [] }

def nodeReaderGrant : Relation := ⟨"nodes", "node", "runtime_reader", .actor "runtime"⟩
def credentialWriterGrant : Relation :=
  ⟨"secret_configuration", "credential", "runtime_writer", .actor "runtime"⟩

def runtimeUseRevoked (nodeReader credentialWriter : Bool) : State :=
  let state := if nodeReader then apply runtimeUseFixture (.revoke nodeReaderGrant) else runtimeUseFixture
  if credentialWriter then apply state (.revoke credentialWriterGrant) else state

/-- Decision: an account also needs the runtime's read of its Node. Whether the
account's author may store one is decided on the Node
(`ConfigurationAdmission.only_the_node_side_stores_an_account`), so a runtime
that cannot read its Node uses no account a User stored. -/
def runtimeMayUseFor (use : RuntimeUse) (nodeReader credentialWriter : Bool) : Bool :=
  let mayUse := runtimeMayUse 5 (runtimeUseRevoked nodeReader credentialWriter) "runtime"
  mayUse use.document.1 use.document.2 && mayUse "nodes" "node"

def hostingRuntimeReads (bypass : Bool) (use : RuntimeUse) (nodeReader credentialWriter : Bool) : Bool :=
  nativeRead bypass 5 (runtimeUseRevoked nodeReader credentialWriter) "runtime"
    use.document.1 use.document.2

/-- With its grants in place the runtime uses every document. -/
theorem granted_runtime_uses_every_document :
    RuntimeUse.all.map (runtimeMayUseFor · false false) = [true, true, true, true, true] := by
  native_decide

/-- Revoking the Node's `runtime_reader` and the credential's `runtime_writer`
stops every use, while the hosting runtime still reads every one of them. -/
theorem revoked_grants_stop_every_use :
    RuntimeUse.all.map (runtimeMayUseFor · true true) = [false, false, false, false, false] ∧
      RuntimeUse.all.map (hostingRuntimeReads true · true true) = [true, true, true, true, true] ∧
      RuntimeUse.all.map (hostingRuntimeReads false · true true) = [false, false, false, false, false] := by
  native_decide

/-- Revoking `runtime_reader` alone stops every use. -/
theorem revoked_node_reader_stops_every_use :
    RuntimeUse.all.map (runtimeMayUseFor · true false) = [false, false, false, false, false] := by
  native_decide

/-- Revoking `runtime_writer` stops the credential read immediately because
`secret_configuration` grants `read` strictly to `runtime_writer` (never `parent->read`),
so no Agent holding `nodes#administrator` or `runtime_reader` reads raw credentials via ACP. -/
theorem revoked_credential_writer_alone_stops_credential_use :
    runtimeMayUseFor .oauthCredential false true = false := by native_decide

def check (state : State) : Action → Option Bool
  | .check actor resource id permission => some (allowed 5 state actor resource id permission)
  | _ => none

open Lean

def policyName : String := "Gents identity ownership model"

def policyYamlNamed (name : String) (definitions : List ResourceDefinition) : String :=
  "name: " ++ name ++ "\nresources:\n" ++ String.join (definitions.map fun resource =>
    "  - name: " ++ resource.name ++ "\n" ++
    (if resource.relations.isEmpty then "    relations: []\n" else "    relations:\n") ++
    String.join (resource.relations.map fun relation =>
      "      - name: " ++ relation.name ++ "\n" ++
      (if relation.types.isEmpty then "" else
        "        types: [" ++ String.intercalate ", " relation.types ++ "]\n") ++
      (if relation.manages.isEmpty then "" else
        "        manages: [" ++ String.intercalate ", " relation.manages ++ "]\n")) ++
    "    permissions:\n" ++ String.join (resource.permissions.map fun permission =>
      "      - name: " ++ permission.name ++ "\n" ++
      (let expression := String.intercalate " + " (permission.relations ++
          permission.parents.map (fun (relation, inherited) => relation ++ "->" ++ inherited))
       if expression.isEmpty then "" else "        expr: " ++ expression ++ "\n")) ++
    (match resource.create with
     | none => ""
     | some (relation, required) =>
       "    collection:\n      create: " ++ relation ++ "->" ++ required ++ "\n"))

def policyYamlOf (definitions : List ResourceDefinition) : String :=
  policyYamlNamed policyName definitions

def policyYaml : String := policyYamlOf policy

def transportV2PolicyYaml : String := policyYamlOf transportV2Policy

/-- The Go-compatible ID input deliberately excludes relation types and
management metadata, while including each resource's `collection.create` gate.
Equality of this projection is sufficient for a collision when the policy name
and registration counter are unchanged. -/
def policyIdInput (definitions : List ResourceDefinition) :
    List (String × List String × List (String × List String × List (String × String)) ×
      Option (String × String)) :=
  definitions.map fun resource => (resource.name, resource.relations.map (·.name),
    resource.permissions.map fun permission => (permission.name, permission.relations, permission.parents),
    resource.create)

def policyWithDifferentManagement : List ResourceDefinition := policy.map fun resource =>
  if resource.name == "agents" then
    { resource with relations := resource.relations.map fun relation =>
        if relation.name == "administrator" then { relation with manages := ["reader"] } else relation }
  else resource

def policyWithDifferentTypes : List ResourceDefinition := policy.map fun resource =>
  if resource.name == "nodes" then
    { resource with relations := resource.relations.map fun relation =>
        if relation.name == "runtime_reader" then { relation with types := [] } else relation }
  else resource

theorem management_change_collides :
    (policyIdInput policy == policyIdInput policyWithDifferentManagement) = true := by native_decide

theorem type_change_collides :
    (policyIdInput policy == policyIdInput policyWithDifferentTypes) = true := by native_decide

/-- The subject shape a relation type names. External premise: the pinned
DefraDB `acp::policy_yaml::build_subject_restriction`, enforced when a
relationship is added: `actor` admits any actor DID and the all-actors
wildcard, a bare resource admits an object of it, and `resource->relation`
admits that userset. -/
def subjectType : Subject → String
  | .wildcard | .actor _ => "actor"
  | .object resource _ => resource
  | .entitySet resource _ relation => resource ++ "->" ++ relation

/-- A relation that declares no type admits every subject. -/
def typeAdmitted (definitions : List ResourceDefinition) (resource relation type : String) : Bool :=
  match (definitions.find? (·.name == resource)).bind
      (fun definition => definition.relations.find? (·.name == relation)) with
  | some definition => definition.types.isEmpty || definition.types.contains type
  | none => false

def subjectAdmittedIn (definitions : List ResourceDefinition) (relation : Relation) : Bool :=
  typeAdmitted definitions relation.resource relation.relation (subjectType relation.subject) ||
    match relation.subject with
    | .actor _ => typeAdmitted definitions relation.resource relation.relation "actor:individual"
    | _ => false

def subjectAdmitted (relation : Relation) : Bool := subjectAdmittedIn policy relation

/-- A publisher grant names one device. External premise (acp-rs
`Restriction::Actor`, ADR 0020): vera.rs has no restriction admitting single
actors without the wildcard `actor:*`, so the policy admits a wildcard
publisher. Decision: no relation manages `transport_publisher`, so the Node's
owner, the account, is its only writer, and the account's publisher approval
refuses the wildcard (`transport_sentinel::prepare_publisher`,
`submit_publisher`). -/
theorem transport_v2_publisher_is_written_only_by_the_node_owner :
    (subjectAdmittedIn transportV2Policy ⟨"nodes", "node", "transport_publisher", .actor "device"⟩,
     subjectAdmittedIn transportV2Policy ⟨"nodes", "node", "transport_publisher", .wildcard⟩,
     (transportV2Policy.find? (·.name == "nodes")).map fun resource =>
       resource.relations.any (·.manages.contains "transport_publisher")) =
      (true, true, some false) := by native_decide

/-- A relation's declared types name subject shapes, never kinds of actor: no
policy admits one actor DID as a relation's subject and refuses another. A
User, an Agent, an enrolled member and an unknown DID are the same subject to
document ACP. -/
theorem subject_types_do_not_separate_actors (definitions : List ResourceDefinition)
    (resource id relation : String) (first second : DID) :
    subjectAdmittedIn definitions ⟨resource, id, relation, .actor first⟩ =
      subjectAdmittedIn definitions ⟨resource, id, relation, .actor second⟩ := rfl

theorem agent_manager_types :
    typeAdmitted policy "nodes" "agent_manager" "actor" = false ∧
    typeAdmitted policy "nodes" "agent_manager" ("nodes" ++ "->" ++ "administrator") = true := by
  native_decide

/-- Decision: `agent_manager` takes only the userset of a Node's administrators. No actor DID and no
wildcard is its subject, so the catalog cannot be given directly to an Agent,
to an unenrolled DID or to everyone. By
`subject_types_do_not_separate_actors` no type could have admitted an enrolled
User and refused an Agent; the userset is what document ACP can say. An
enrollment approval makes its member a Node administrator
(`Identity.EnrollmentGrant.approve_grants_node_administrator_and_operator_user`),
so every enrolled User holds `manage_agents` through `administrator`
(`administrator_holds_catalog`). The one way to give an actor the catalog is to
make it a Node administrator; there is no catalog-only holder. -/
theorem agent_manager_admits_no_actor (node : String) (did : DID) :
    subjectAdmitted ⟨"nodes", node, "agent_manager", .actor did⟩ = false ∧
    subjectAdmitted ⟨"nodes", node, "agent_manager", .wildcard⟩ = false ∧
    subjectAdmitted ⟨"nodes", node, "agent_manager", .entitySet "nodes" node "administrator"⟩ =
      true :=
  ⟨agent_manager_types.1, agent_manager_types.1, agent_manager_types.2⟩

/-- A relationship is added when a parent link passes its create gate, its
requester manages the relation and the relation takes the subject. `apply`
models the management condition alone; this is the whole native admission. -/
def grantAdmitted (state : State) (actor : DID) (relation : Relation) : Bool :=
  parentLinkAllowed policy state actor relation && mayManage state actor relation &&
    subjectAdmitted relation

/-- Whoever asks, on whatever state: no actor and no wildcard is granted
`agent_manager`. -/
theorem no_actor_is_granted_agent_manager (state : State) (grantor : DID) (node : String)
    (did : DID) :
    grantAdmitted state grantor ⟨"nodes", node, "agent_manager", .actor did⟩ = false ∧
    grantAdmitted state grantor ⟨"nodes", node, "agent_manager", .wildcard⟩ = false := by
  constructor
  · simp only [grantAdmitted, (agent_manager_admits_no_actor node did).1, Bool.and_false]
  · simp only [grantAdmitted, (agent_manager_admits_no_actor node did).2.1, Bool.and_false]

/-- A Node owned by `user`. `member` is an enrolled User and `engineer` the
Engineer; both hold `administrator`. The Node's administrators are its
`agent_manager` userset. `agent` holds no Node relation. -/
def catalogFixture : State :=
  { objects := [⟨"nodes", "node", "user"⟩],
    relations := [⟨"nodes", "node", "administrator", .actor "member"⟩,
      ⟨"nodes", "node", "administrator", .actor "engineer"⟩,
      ⟨"nodes", "node", "agent_manager", .entitySet "nodes" "node" "administrator"⟩],
    enrolled := ["member"] }

/-- The Node owner and every administrator, enrolled User or Engineer, hold
`manage_agents`; an actor with no Node relation does not. -/
theorem administrator_holds_catalog :
    ["user", "member", "engineer", "agent"].map (fun actor =>
      allowed 8 catalogFixture actor "nodes" "node" "manage_agents") =
      [true, true, true, false] := by native_decide

/-- Revoking an actor's `administrator` removes its catalog, with the userset
relationship still in place: the userset holds administrators and nobody else.
Another administrator is unaffected. -/
theorem revoked_administrator_loses_catalog :
    let revoked := apply catalogFixture
      (.revokeAs "user" ⟨"nodes", "node", "administrator", .actor "member"⟩)
    ["member", "engineer", "user"].map (fun actor =>
      allowed 8 revoked actor "nodes" "node" "manage_agents") = [false, true, true] := by
  native_decide

/-- The policy before the decision, which admitted any actor as
`agent_manager`. -/
def policyWithActorCatalog : List ResourceDefinition := policy.map fun resource =>
  if resource.name == "nodes" then
    { resource with relations := resource.relations.map fun relation =>
        if relation.name == "agent_manager" then { relation with types := ["actor"] } else relation }
  else resource

/-- The restriction changes a relation's types and nothing the policy ID
hashes, so a policy that admits an actor catalog has the same ID. Registering
a different policy at an ID a store already holds is refused
(`conflicting_policy_cannot_replace`), so a store holding the other policy does
not start on this one, and nothing replaces its policy. -/
theorem catalog_restriction_keeps_policy_id :
    (policyIdInput policy == policyIdInput policyWithActorCatalog) = true ∧
    typeAdmitted policyWithActorCatalog "nodes" "agent_manager" "actor" = true := by
  native_decide

def objectJson (object : Object) : Json := Json.mkObj
  [("resource", toJson object.resource), ("id", toJson object.id), ("owner", toJson object.owner)]

def relationJson (relation : Relation) : Json := Json.mkObj
  [("resource", toJson relation.resource), ("id", toJson relation.id),
   ("relation", toJson relation.relation),
   ("subject", match relation.subject with
     | .actor did => Json.mkObj [("actor", toJson did)]
     | .wildcard => Json.mkObj [("wildcard", toJson true)]
     | .object resource id => Json.mkObj [("resource", toJson resource), ("id", toJson id)]
     | .entitySet resource id targetRelation => Json.mkObj
       [("resource", toJson resource), ("id", toJson id), ("target_relation", toJson targetRelation)])]

def actionJson (state : State) (action : Action) : Json :=
  match action with
  | .grant relation => Json.mkObj [("action", toJson "grant"), ("relation", relationJson relation)]
  | .revoke relation => Json.mkObj [("action", toJson "revoke"), ("relation", relationJson relation)]
  | .grantAs actor relation => Json.mkObj [("action", toJson "grant_as"), ("actor", toJson actor),
      ("relation", relationJson relation), ("expected", toJson (mayManage state actor relation))]
  | .revokeAs actor relation => Json.mkObj [("action", toJson "revoke_as"), ("actor", toJson actor),
      ("relation", relationJson relation), ("expected", toJson (mayManage state actor relation))]
  | .check actor resource id permission => Json.mkObj
      [("action", toJson "check"), ("actor", toJson actor), ("resource", toJson resource),
       ("id", toJson id), ("permission", toJson permission),
       ("expected", toJson (allowed 5 state actor resource id permission))]

def traceJson (state : State) : List Action → List Json
  | [] => []
  | action :: rest => actionJson state action :: traceJson (apply state action) rest

end Identity.Household

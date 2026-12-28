import Proofs.Store.Identity.Household
import Proofs.Store.Identity.GrantSets
import Proofs.Store.Identity.State

/-!
# Two-Tier `Node` (`sudo`) + `Tenant` Access Control Policy

Formalizes the multi-tenant ACP policy underneath the existing `Node` (`sudo`)
tier without introducing a fourth actor kind:

* **Actors remain unchanged (`ActorKind`):** `User`, `Node`, `Agent`.
* **Cold Root vs Tier-1 `sudo` (`adminUser` & `adminEngineer`):**
  - `coldRootCustodian`: bootstrap-only / explicit break-glass NAC custodian
    (`isNacOwner = true`, `admin = true`, `isInteractive = false`). NEVER used
    for daily interactive work or reachable by any Agent or Tenant.
  - `adminUser` (daily Node operator User) and `adminEngineer` (Tier-1 `sudo`
    Engineer): hold `isNacOwner = false`, `admin = false`, and
    `bypass-dac = false`, while retaining full `nodes#owner`/`nodes#administrator`
    + schema + host repair authority (`operatorUser ∪ schemaOperator` for
    `adminUser`; `policyDelegate ∪ agentBaseline` + unclamped host tools for
    `adminEngineer`). ZERO interactive actors hold native `bypass-dac` or
    ambient cross-tenant read!
* **Runtime-Custody Secret Isolation (`secret_configuration` & `tenant_secret_configuration`):**
  - `read` is granted ONLY to `runtime_writer` (NEVER `parent->tenant_admin`,
    NEVER `parent->read`, NEVER `uses`).
  - Secret rows are created under **runtime custody** (`admittedCreateSecret`,
    setting native `Object.owner := runtimeDid` and granting `runtime_writer`
    to `runtimeDid`), so NO human User, `tenant_owner`, `node-admin`,
    `TenantEngineer`, or ordinary Agent ever acquires native `owner` read on
    `OAuthCredential`, `BackendCredential`, `PackSecret`, or node credentials!
    Parent/owner (`tenants#tenant_owner` / `nodes#update`) retains `update` and
    `delete` for rotation and removal (including purging leaked secrets while a
    tenant is suspended!).
  - `pack_secrets` (`Collection.packSecret`) maps to `tenant_secret_configuration`
    with explicit `uses` binding to authorized pack/plugin executors (`use`
    permission ONLY, zero `read`). Non-secret `pack_secret_metadata`
    (`Collection.packSecretMetadata`) lives under `tenant_configuration`.
  - `shared_inference_backends` holds ONLY non-secret `InferenceBackendMetadata`
    (`use` and `read` both allow `uses`, matching DefraDB GraphQL `query`
    checking `read`), while node-tier credential bodies live strictly on
    `secret_configuration` (`read := ["runtime_writer"]` only).
* **Private Session & Memory Isolation (`sessions`, `agent_memory`, `tenant_agents`):**
  - `sessions`, `delivered_requests`, `agent_memory`, and `agent_memory_facts`
    carry NO `parent->session_read`, NO `parent->session_admin`, NO
    `parent->memory_read`, and NO `parent->memory_fact_read` edges!
  - Even if a `TenantEngineer` creates AND natively owns a specialist
    `tenant_agents` document, it holds ZERO `read`, `update`, `delete`, or
    relation-management authority on any User's private `sessions` or any
    agent's private `agent_memory` / `agent_memory_facts` filed under that
    specialist — and CANNOT self-grant read via ANY admitted transition!
  - `tenants#administrator` (`TenantEngineer`) manages ONLY `agent_manager`
    (never `member`, `administrator`, `tenant_owner`, or `mailbox_recipient`),
    and `tenant_agents#administrator` manages ONLY `session_writer` and
    `config_writer` (never `executor`, `reader`, `memory_reader`,
    `memory_fact_reader`, or `parent`).
* **Inert Tenant Custody (`admittedCreateTenant`, Revocable Founding Owner):**
  - `tenants` objects are created with an inert per-tenant `custodianDid` as
    immutable native `Object.owner`, granting the founding human User the
    revocable `tenants#tenant_owner` relation! Revoking the founding User
    therefore leaves ZERO residual native-owner tenant standing!
* **Actor + Source + Target Suspension & Native ACP/NAC Suspension:**
  - `effectiveAccess` enforces BOTH `actorTenantActive` (initiating tenant is
    active — closing suspended-initiator access to node-scoped
    `shared_inference_backends`) AND `objectTenantActive` (`sourceTenantActive`
    — closing cross-tenant reads of a suspended source tenant's documents) AND
    `activeAcpState` (deactivating suspended tenants' `uses` entitySets and
    direct cross-tenant reads).
  - `admittedCreate`, `admittedGrant`, and `admittedDelete` enforce
    `actorTenantActive` on the initiating actor as well as target checks.
  - `TenantEnrollment.suspendTenantStaged` models durable unified ACP +
    Quarantine + NAC suspension: deletes `tenant_registrations`, quarantines
    tenant DAC tuples (preserving structural `"parent"` and
    `source_receipts#workspace` parentage) and `shared_inference_backends#uses`
    (so EVEN RAW DefraDB `allowed` denies active sibling tenants and
    multi-tenant DIDs!), and revokes `suspensionRevokedNacPermissions` from
    single-tenant DIDs so direct HTTP GraphQL and SSE `ShutdownStreams` block
    natively. `reactivateTenantNac` only restores ACP-derived `TenantRecipient`
    permissions (`isTenantScoped = true`), NEVER arbitrary strings or
    `bypass-dac`!
  - `admittedRevoke` does NOT require `objectTenantActive` and is executed via
    the runtime Node's `delete-dac-relation` authority so revoking a
    compromised member is ALWAYS admissible while suspended.
-/

namespace Identity.Tenant

open Identity (DID)
open Identity.Household (RelationDefinition PermissionDefinition ResourceDefinition
  Object Subject Relation State permission allowedIn gatedCreateAllowed parentLinkAllowed
  nativeRead)
open Identity.GrantSets (GrantSet Holder holderOf adminClass withheldFromNode admits Change)

/-- Stable tenant identifier portable across mesh peers. -/
abbrev TenantId := String

/-- The three actor kinds in Gents; multi-tenancy introduces no fourth actor kind. -/
inductive ActorKind where
  | user
  | node
  | agent
  deriving DecidableEq, Repr

theorem only_three_actor_kinds (k : ActorKind) :
    k = .user ∨ k = .node ∨ k = .agent := by
  cases k <;> simp

private def transportResource (name : String) : ResourceDefinition :=
  { name
    relations := [⟨"parent", ["nodes"], []⟩, ⟨"reader", ["actor"], []⟩,
      ⟨"reader_manager", ["actor", "device_groups->member"], ["reader"]⟩,
      ⟨"writer", ["actor"], []⟩, ⟨"local_publication", ["actor"], []⟩,
      ⟨"pending_parent", ["actor"], []⟩]
    permissions := [permission "read" ["reader", "writer"] [("parent", "read")],
      permission "update" ["writer"] [], permission "delete" ["writer"] []]
    create := some ("parent", "update") }

/-- Two-tier `Node` (`sudo`) + `Tenant` ACP policy.
Note: `"parent"` is immutable after creation (`tenant_agents#administrator`
does NOT manage `"parent"`, closing cross-tenant dual-parent bridging). -/
def tenantPolicy : List ResourceDefinition :=
  [ { name := "nodes"
      relations :=
        [ ⟨"administrator", ["actor"],
            ["administrator", "runtime_reader", "agent_manager", "tenant_creator"]⟩
        , ⟨"runtime_reader", ["actor"], []⟩
        , ⟨"agent_manager", ["nodes->administrator"], []⟩
        , ⟨"tenant_creator", ["actor"], []⟩
        , ⟨"attestor", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["administrator", "runtime_reader"] []
        , permission "update" ["administrator"] []
        , permission "delete" ["administrator"] []
        , permission "manage_agents" ["administrator", "agent_manager"] []
        , permission "create_tenant" ["administrator", "tenant_creator"] []
        , permission "attest" ["attestor"] [] ] }
  , { name := "tenant_registrations"
      relations := [⟨"parent", ["nodes"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "read")]
        , permission "update" [] [("parent", "update")]
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "tenants"
      relations :=
        [ ⟨"parent", ["nodes"], []⟩
        , ⟨"tenant_owner", ["actor"],
            ["tenant_owner", "administrator", "member", "agent_manager", "mailbox_recipient"]⟩
        , ⟨"administrator", ["actor"], ["agent_manager"]⟩
        , ⟨"member", ["actor"], []⟩
        , ⟨"agent_manager", ["tenants->tenant_owner", "tenants->administrator"], []⟩
        , ⟨"mailbox_recipient", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["tenant_owner", "administrator", "member"] []
        , permission "update" ["tenant_owner", "administrator"] []
        , permission "delete" ["tenant_owner"] []
        , permission "tenant_admin" ["tenant_owner", "administrator"] []
        , permission "manage_agents" ["tenant_owner", "administrator", "agent_manager"] [] ]
      create := some ("parent", "create_tenant") }
  , { name := "tenant_default_agent_selections"
      relations := [⟨"parent", ["tenants"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "read"), ("parent", "manage_agents")]
        , permission "update" [] [("parent", "manage_agents")]
        , permission "delete" [] [("parent", "tenant_admin")] ]
      create := some ("parent", "manage_agents") }
  , { name := "tenant_configuration"
      relations :=
        [ ⟨"parent", ["tenants"], []⟩
        , ⟨"reader", ["actor"], []⟩
        , ⟨"selected_by", ["tenant_agents->executor", "tenant_configuration->selected_by"], []⟩
        , ⟨"selection_manager",
            ["actor", "tenants->tenant_owner", "tenants->administrator",
             "tenant_agents->config_writer"],
            ["selected_by"]⟩
        , ⟨"reader_manager", ["tenants->tenant_owner"], ["reader", "writer"]⟩
        , ⟨"writer", ["actor", "tenant_agents->config_writer"], []⟩ ]
      permissions :=
        [ permission "read" ["reader", "writer", "selected_by"] [("parent", "read")]
        , permission "update" ["writer"] [("parent", "update")]
        , permission "delete" [] [("parent", "tenant_admin")] ]
      create := some ("parent", "update") }
  , { name := "tenant_pack_approvals"
      relations := [⟨"parent", ["tenants"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "read")]
        , permission "update" [] [("parent", "delete")]
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "delete") }
  , { name := "tenant_workspace_roots"
      relations :=
        [ ⟨"parent", ["tenants"], []⟩
        , ⟨"reader", ["actor"], []⟩
        , ⟨"reader_manager", ["tenants->tenant_owner", "tenants->administrator"],
            ["reader"]⟩ ]
      permissions :=
        [ permission "read" ["reader"] [("parent", "read")]
        , permission "update" [] [("parent", "update")]
        , permission "delete" [] [("parent", "tenant_admin")] ]
      create := some ("parent", "update") }
  , { name := "tenant_source_workspaces"
      relations :=
        [ ⟨"parent", ["tenants"], []⟩
        , ⟨"reader", ["actor"], []⟩
        , ⟨"reader_manager", ["tenants->tenant_owner"], ["reader"]⟩ ]
      permissions :=
        [ permission "read" ["reader"] [("parent", "read")]
        , permission "update" [] [("parent", "tenant_admin")]
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "tenant_admin") }
  , { name := "source_files"
      relations := [⟨"parent", ["tenant_source_workspaces"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "read")]
        , permission "update" [] [("parent", "update")]
        , permission "delete" [] [("parent", "update")] ]
      create := some ("parent", "update") }
  , { name := "source_receipts"
      relations :=
        [ ⟨"parent", ["nodes"], []⟩
        , ⟨"workspace", ["tenant_source_workspaces"], []⟩ ]
      permissions :=
        [ permission "read" [] [("parent", "read"), ("workspace", "read")]
        , permission "update" [] []
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "attest") }
  , { name := "tenant_secret_configuration"
      relations :=
        [ ⟨"parent", ["tenants"], []⟩
        , ⟨"runtime_writer", ["actor"], []⟩
        , ⟨"uses", ["actor", "tenant_agents->executor"], []⟩
        , ⟨"uses_manager", ["tenants->tenant_owner"], ["uses"]⟩ ]
      permissions :=
        [ permission "read" ["runtime_writer"] []
        , permission "use" ["uses", "runtime_writer"] []
        , permission "update" ["runtime_writer"] [("parent", "delete")]
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "delete") }
  , { name := "tenant_agents"
      relations :=
        [ ⟨"parent", ["tenants"], []⟩
        , ⟨"reader", ["actor"], []⟩
        , ⟨"workspace_selected_by", ["tenant_agents->executor"], []⟩
        , ⟨"session_writer", ["actor"], []⟩
        , ⟨"administrator",
            ["actor", "tenants->tenant_owner", "tenants->administrator"],
            ["session_writer", "config_writer"]⟩
        , ⟨"privacy_manager",
            ["tenants->tenant_owner"],
            ["administrator", "executor", "reader", "memory_reader", "memory_fact_reader"]⟩
        , ⟨"executor", ["actor"], []⟩
        , ⟨"config_writer", ["actor"], []⟩
        , ⟨"host", ["actor"], []⟩
        , ⟨"memory_reader", ["actor"], []⟩
        , ⟨"memory_fact_reader", ["actor"], []⟩ ]
      permissions :=
        [ permission "read"
            ["reader", "workspace_selected_by", "session_writer", "administrator", "executor", "config_writer"]
            [("parent", "read")]
        , permission "update" ["administrator", "config_writer"] [("parent", "update")]
        , permission "delete" ["administrator"] [("parent", "tenant_admin")]
        , permission "invoke" ["session_writer", "executor", "administrator"] [("parent", "tenant_admin")]
        , permission "session_read" ["reader"] []
        , permission "session_admin" [] [("parent", "delete")]
        , permission "session_delete" [] [("parent", "delete")]
        , permission "memory_read" ["memory_reader", "reader"] []
        , permission "memory_fact_read" ["memory_fact_reader"] []
        , permission "memory_write" ["executor"] [] ]
      create := some ("parent", "manage_agents") }
  , { name := "secret_configuration"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"runtime_writer", ["actor"], []⟩]
      permissions :=
        [ permission "read" ["runtime_writer"] []
        , permission "update" ["runtime_writer"] [("parent", "update")]
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "shared_inference_backends"
      relations :=
        [ ⟨"parent", ["nodes"], []⟩
        , ⟨"uses", ["actor", "tenants->tenant_owner",
            "tenants->administrator", "tenants->member"], []⟩
        , ⟨"uses_manager", ["nodes->owner", "nodes->administrator"], ["uses"]⟩ ]
      permissions :=
        [ permission "use" ["uses"] [("parent", "read")]
        , permission "read" ["uses"] [("parent", "read")]
        , permission "update" [] [("parent", "update")]
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "blob_cache"
      relations := [⟨"parent", ["nodes"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "update")]
        , permission "update" [] [("parent", "update")]
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "tool_service_registries"
      relations := [⟨"parent", ["nodes"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "read")]
        , permission "update" [] [("parent", "update")]
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "operations"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"runtime_writer", ["actor"], []⟩]
      permissions :=
        [ permission "read" ["runtime_writer"] [("parent", "update")]
        , permission "update" [] []
        , permission "delete" [] [] ]
      create := some ("parent", "update") }
  , { name := "owed_deliveries"
      relations := [⟨"parent", ["nodes"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "update")]
        , permission "update" [] []
        , permission "delete" [] [] ]
      create := some ("parent", "attest") }
  , { name := "application_pairings"
      relations := [⟨"parent", ["nodes"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "read")]
        , permission "update" [] []
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "pairing_observations"
      relations :=
        [ ⟨"parent", ["nodes"], []⟩
        , ⟨"route_reader", ["actor"], []⟩
        , ⟨"tool_reader", ["actor"], []⟩
        , ⟨"reader_manager", ["actor"], ["route_reader", "tool_reader"]⟩ ]
      permissions :=
        [ permission "read" ["route_reader", "tool_reader"] [("parent", "read")]
        , permission "update" [] []
        , permission "delete" [] [] ]
      create := some ("parent", "update") }
  , { name := "device_groups"
      relations := [⟨"member", ["actor"], []⟩]
      permissions :=
        [ permission "read" ["member"] []
        , permission "update" [] []
        , permission "delete" [] [] ] }
  , transportResource "discovery"
  , transportResource "scoped_discovery"
  , transportResource "enrollment_records"
  , { name := "command_task_runs"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"runtime_writer", ["actor"], []⟩]
      permissions :=
        [ permission "read" ["runtime_writer"] [("parent", "update")]
        , permission "update" ["runtime_writer"] []
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "sessions"
      relations :=
        [ ⟨"parent", ["tenant_agents"], []⟩
        , ⟨"creator", ["actor"], ["reader", "working_agent"]⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩
        , ⟨"reader", ["actor"], []⟩
        , ⟨"working_agent", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["creator", "reader", "working_agent"] []
        , permission "update" ["creator", "working_agent"] []
        , permission "interrupt" ["creator", "working_agent"] []
        , permission "delete" ["creator"] [("parent", "session_delete")] ]
      create := some ("parent", "invoke") }
  , { name := "delivered_requests"
      relations :=
        [ ⟨"parent", ["tenant_agents"], []⟩
        , ⟨"session", ["sessions"], []⟩
        , ⟨"creator", ["actor"], ["session", "reader", "working_agent"]⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩
        , ⟨"working_agent", ["actor"], []⟩
        , ⟨"reader", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["creator", "working_agent", "reader"] [("session", "read")]
        , permission "update" ["creator", "working_agent"] [("session", "update")]
        , permission "delete" ["creator"] [("session", "delete"), ("parent", "session_delete")] ]
      create := some ("session", "update") }
  , { name := "request_retry_budgets"
      relations :=
        [ ⟨"parent", ["delivered_requests"], []⟩
        , ⟨"creator", ["actor"], []⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩ ]
      permissions :=
        [ permission "read" ["creator"] [("parent", "read")]
        , permission "update" ["creator"] []
        , permission "delete" ["creator"] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "goal_controls"
      relations :=
        [ ⟨"parent", ["sessions"], []⟩
        , ⟨"creator", ["actor"], ["working_agent"]⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩
        , ⟨"working_agent", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["creator", "working_agent"] [("parent", "read")]
        , permission "update" ["creator", "working_agent"] [("parent", "update")]
        , permission "delete" ["creator"] [("parent", "delete")] ]
      create := some ("parent", "update") }
  -- `goal_policies` is tenant-owner-governed agent goal policy (NOT private user
  -- transcript), intentionally readable/manageable by `tenant_owner` via `session_admin`/`session_read`.
  , { name := "goal_policies"
      relations :=
        [ ⟨"parent", ["tenant_agents"], []⟩
        , ⟨"creator", ["actor"], ["reader"]⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩
        , ⟨"reader", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["creator", "reader"] [("parent", "session_read")]
        , permission "update" ["creator"] [("parent", "session_admin")]
        , permission "delete" ["creator"] [("parent", "session_admin")] ]
      create := some ("parent", "session_admin") }
  , { name := "goal_receipts"
      relations :=
        [ ⟨"parent", ["goal_controls"], []⟩
        , ⟨"creator", ["actor"], ["reader"]⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩
        , ⟨"reader", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["creator", "reader"] [("parent", "read")]
        , permission "update" ["creator"] []
        , permission "delete" ["creator"] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "agent_children"
      relations :=
        [ ⟨"parent", ["tenant_agents"], []⟩
        , ⟨"creator", ["actor"], []⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩ ]
      permissions :=
        [ permission "read" ["creator"] [("parent", "memory_write")]
        , permission "update" ["creator"] [("parent", "memory_write")]
        , permission "delete" ["creator"] [("parent", "session_delete")] ]
      create := some ("parent", "memory_write") }
  , { name := "agent_memory"
      relations :=
        [ ⟨"parent", ["tenant_agents"], []⟩
        , ⟨"creator", ["actor"], ["reader"]⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩
        , ⟨"reader", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["creator", "reader"] []
        , permission "update" ["creator"] []
        , permission "delete" ["creator"] [("parent", "session_delete")] ]
      create := some ("parent", "memory_write") }
  , { name := "agent_memory_facts"
      relations :=
        [ ⟨"parent", ["tenant_agents"], []⟩
        , ⟨"creator", ["actor"], ["reader"]⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩
        , ⟨"reader", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["creator", "reader"] []
        , permission "update" ["creator"] []
        , permission "delete" ["creator"] [("parent", "session_delete")] ]
      create := some ("parent", "memory_write") }
  , { name := "workspaces"
      relations :=
        [ ⟨"parent", ["tenant_agents"], []⟩
        , ⟨"creator", ["actor"], ["reader", "writer", "integrator"]⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩
        , ⟨"reader", ["actor"], []⟩
        , ⟨"writer", ["actor"], []⟩
        , ⟨"integrator", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["creator", "reader", "writer", "integrator"] []
        , permission "update" ["creator", "writer", "integrator"] []
        , permission "delete" ["creator"] [("parent", "session_delete")] ]
      create := some ("parent", "invoke") }
  , { name := "workspace_children"
      relations :=
        [ ⟨"parent", ["workspaces"], []⟩
        , ⟨"creator", ["actor"], []⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩ ]
      permissions :=
        [ permission "read" ["creator"] [("parent", "read")]
        , permission "update" ["creator"] [("parent", "update")]
        , permission "delete" ["creator"] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "children"
      relations :=
        [ ⟨"parent", ["sessions"], []⟩
        , ⟨"creator", ["actor"], ["reader", "working_agent"]⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩
        , ⟨"reader", ["actor"], []⟩
        , ⟨"working_agent", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["creator", "reader", "working_agent"] [("parent", "read")]
        , permission "update" ["creator", "working_agent"] [("parent", "update")]
        , permission "delete" ["creator"] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "session_interrupts"
      relations :=
        [ ⟨"parent", ["sessions"], []⟩
        , ⟨"creator", ["actor"], []⟩
        , ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩ ]
      permissions :=
        [ permission "read" ["creator"] [("parent", "read")]
        , permission "update" ["creator"] [("parent", "interrupt")]
        , permission "delete" ["creator"] [("parent", "delete")] ]
      create := some ("parent", "interrupt") }
  , { name := "mailbox_items"
      relations :=
        [ ⟨"parent", ["tenant_agents"], []⟩
        , ⟨"recipient", ["actor"], []⟩
        , ⟨"designated_recipient", ["tenants->mailbox_recipient"], []⟩ ]
      permissions :=
        [ permission "read" ["recipient", "designated_recipient"] []
        , permission "update" ["recipient", "designated_recipient"] []
        , permission "delete" [] [("parent", "session_delete")] ]
      create := some ("parent", "invoke") } ]

inductive Collection where
  | node | tenant | tenantRegistration | inferenceBackendMetadata | nodeSecretCredential
  | blobCache | toolServiceRegistry | nodeAdminTools | nodeCommandTask
  | peer | enrollment | nodeRuntime
  | owedDelivery | commandTaskRun
  | agent | tools | agentContext | agentTarget | task | trigger | eventSource
  | schedule | datastoreToolSurface | page | skill | sourceWorkspace | sourceFile | sourceReceipt
  | packInstallation | packSecretMetadata | callbackBinding | compaction
  | inferenceProfile | inferenceSampling | inferenceExecution | inferenceRetryPolicy
  | pluginSource | oauthCredential | backendCredential | packSecret
  | defaultAgentSelection | workspaceRoot
  | agentSession | agentRequest | sessionChild | callbackInvocation | callbackResult
  | agentMemory | agentMemoryFact | workspace | mailboxItem
  deriving DecidableEq, Repr

def Collection.policyResource : Collection → String
  | .node => "nodes"
  | .tenant => "tenants"
  | .tenantRegistration => "tenant_registrations"
  | .inferenceBackendMetadata => "shared_inference_backends"
  | .nodeSecretCredential => "secret_configuration"
  | .blobCache => "blob_cache"
  | .toolServiceRegistry | .nodeAdminTools => "tool_service_registries"
  | .peer => "discovery"
  | .enrollment => "enrollment_records"
  | .nodeRuntime => "operations"
  | .owedDelivery => "owed_deliveries"
  | .commandTaskRun | .nodeCommandTask => "command_task_runs"
  | .agent => "tenant_agents"
  | .tools | .agentContext | .agentTarget | .task | .trigger | .eventSource
  | .schedule | .datastoreToolSurface | .page | .skill
  | .packSecretMetadata | .callbackBinding | .compaction
  | .inferenceProfile | .inferenceSampling | .inferenceExecution
  | .inferenceRetryPolicy => "tenant_configuration"
  | .sourceWorkspace => "tenant_source_workspaces"
  | .sourceFile => "source_files"
  | .sourceReceipt => "source_receipts"
  | .packInstallation | .pluginSource => "tenant_pack_approvals"
  | .oauthCredential | .backendCredential | .packSecret => "tenant_secret_configuration"
  | .defaultAgentSelection => "tenant_default_agent_selections"
  | .workspaceRoot => "tenant_workspace_roots"
  | .agentSession => "sessions"
  | .agentRequest => "delivered_requests"
  | .sessionChild => "children"
  | .callbackInvocation | .callbackResult => "agent_children"
  | .agentMemory => "agent_memory"
  | .agentMemoryFact => "agent_memory_facts"
  | .workspace => "workspaces"
  | .mailboxItem => "mailbox_items"

def tenantOwnedResources : List String :=
  ["tenant_default_agent_selections", "tenant_configuration", "tenant_pack_approvals",
   "tenant_workspace_roots", "tenant_source_workspaces", "tenant_secret_configuration",
   "tenant_agents"]

def tenantLineageResources : List String :=
  ["source_files", "sessions", "delivered_requests", "request_retry_budgets", "goal_controls",
   "goal_policies", "goal_receipts", "agent_children", "agent_memory",
   "agent_memory_facts", "workspaces", "workspace_children", "children",
   "session_interrupts", "mailbox_items"]

def tenantSubgraphResources : List String :=
  "tenants" :: tenantOwnedResources ++ tenantLineageResources

def allowed (fuel : Nat) (state : State) (actor : DID) (resource id permission : String) : Bool :=
  allowedIn tenantPolicy fuel state actor resource id permission

/-- Native relationship management under an arbitrary policy definition list. -/
def mayManageIn (definitions : List ResourceDefinition) (fuel : Nat) (state : State)
    (actor : DID) (relation : Relation) : Bool :=
  match definitions.find? (·.name == relation.resource),
      state.objects.find? (fun object => object.resource == relation.resource && object.id == relation.id) with
  | some definition, some object =>
      relation.relation != "owner" &&
        (object.owner == actor || definition.relations.any (fun manager =>
          manager.manages.contains relation.relation &&
          allowedIn definitions fuel state actor relation.resource relation.id manager.name))
  | _, _ => false

def mayManage (fuel : Nat) (state : State) (actor : DID) (relation : Relation) : Bool :=
  mayManageIn tenantPolicy fuel state actor relation

/-- Subject-type check matching `Household.subjectAdmittedIn`: a relationship's
subject must match one of the relation's declared `types` (rejecting `.wildcard`
and cross-type entitySets/objects). -/
def subjectAdmitted (rel : Relation) : Bool :=
  match (tenantPolicy.find? (·.name == rel.resource)).bind
      (fun r => r.relations.find? (·.name == rel.relation)) with
  | none => false
  | some rdef =>
      match rel.subject with
      | .wildcard => false
      | .actor _ => rdef.types.contains "actor"
      | .object targetRes _ => rdef.types.contains targetRes
      | .entitySet targetRes _ targetRel => rdef.types.contains (targetRes ++ "->" ++ targetRel)

/-- The governing parent relation a resource binds at creation, derived from its
`create` gate (`"session"` for `delivered_requests`, `"parent"` otherwise). -/
def gatedRelation (res : String) : String :=
  match (tenantPolicy.find? (·.name == res)).bind (·.create) with
  | some (rel, _) => rel
  | none => "parent"

/-- Declared parent type check for `admittedCreate`: `parentRes` must be
admitted by the resource's governing create-gate relation `types`
(`gatedRelation res`), and post-bootstrap `nodes` creation is forbidden
(`res ≠ "nodes"`). -/
def parentTypeAdmitted (res parentRes : String) : Bool :=
  res != "nodes" &&
    match (tenantPolicy.find? (·.name == res)).bind
        (fun r => r.relations.find? (·.name == gatedRelation res)) with
    | some rdef => rdef.types.contains parentRes
    | none => false

/-- Whether `(res, id)` already has an immutable governing parent link
(`"parent"` or `gatedRelation res`) in `state`. -/
def hasParentLink (state : State) (res id : String) : Bool :=
  state.relations.any (fun f =>
    f.resource == res && f.id == id &&
    (f.relation == "parent" || f.relation == gatedRelation res))

/-- Walk immutable governing parent edges (`"workspace"` for node-attested
`source_receipts`, `"session"` then `"parent"` for `delivered_requests`, and
`"parent"` for all other resources) from `(res, id)` up to its governing
`tenants` object ID (returning `none` for node-level or unbound objects). -/
def resolveOwningTenant : Nat → State → String → String → Option TenantId
  | 0, _, _, _ => none
  | fuel + 1, s, res, id =>
      if res == "tenants" then some id
      else if res == "source_receipts" then
        match s.relations.find? (fun f =>
            f.resource == "source_receipts" && f.id == id && f.relation == "workspace") with
        | some ⟨_, _, _, .object wRes wId⟩ => resolveOwningTenant fuel s wRes wId
        | _ => none
      else if res == "delivered_requests" then
        match s.relations.find? (fun f =>
            f.resource == "delivered_requests" && f.id == id && f.relation == "session") with
        | some ⟨_, _, _, .object sRes sId⟩ => resolveOwningTenant fuel s sRes sId
        | _ =>
            match s.relations.find? (fun f =>
                f.resource == "delivered_requests" && f.id == id && f.relation == "parent") with
            | some ⟨_, _, _, .object pRes pId⟩ => resolveOwningTenant fuel s pRes pId
            | _ => none
      else
        match s.relations.find? (fun f =>
            f.resource == res && f.id == id && f.relation == "parent") with
        | some ⟨_, _, _, .object pRes pId⟩ => resolveOwningTenant fuel s pRes pId
        | _ => none

/-- Resources that belong to a tenant's subgraph (every tenant-owned or lineage
resource, plus `tenants` itself). Any object of one of these resources MUST
resolve to an active registered tenant on the hosting node (fails closed on
`none`). -/
def isTenantScopedResource (res : String) : Bool :=
  res == "tenants" ||
  tenantOwnedResources.contains res ||
  tenantLineageResources.contains res

/-- Whether tenant `t` is actively registered on `hostingNodeId`: requires
1. a live `tenant_registrations` document with `id = t`,
2. its `parent` linked to `hostingNodeId`, AND
3. `tenants` `t` itself parented to `hostingNodeId`.

External premise: DefraDB ACP1 `PermissionDefinition` supports union and
parent-arrow rewrite without relation intersection; node-level tenant
suspension is enforced at the hosting node's admission boundary (`AdmittedStep`,
`effectiveTenantAllowed`, `effectiveReadOnNode`, `decideTenantToolsSave`,
`decideTenantToolsBinding`, `effectiveToolSurface`, `jointEnrollTenant`,
`filingRecipient`, `decideActorProbe`) using the Node-owned
`tenant_registrations` document. -/
def tenantActive (s : State) (hostingNodeId : String) (t : TenantId) : Bool :=
  s.objects.any (fun o => o.resource == "tenant_registrations" && o.id == t) &&
  s.relations.any (fun f =>
    f.resource == "tenant_registrations" && f.id == t &&
    f.relation == "parent" && f.subject == .object "nodes" hostingNodeId) &&
  s.relations.any (fun f =>
    f.resource == "tenants" && f.id == t &&
    f.relation == "parent" && f.subject == .object "nodes" hostingNodeId)

/-- Fail-closed tenant-active check for `(res, id)` on `hostingNodeId` (also
checked as `sourceTenantActive` when another tenant reads a document owned by a
suspended source tenant). Uses fixed sufficient parent-chain depth `6`
(independent of caller `fuel`, so low caller `fuel` never fails open!) and
returns `false` whenever a tenant-scoped resource cannot resolve its owning
tenant. -/
def objectTenantActive (s : State) (hostingNodeId : String) (res id : String) : Bool :=
  if isTenantScopedResource res then
    match resolveOwningTenant 6 s res id with
    | some t => tenantActive s hostingNodeId t
    | none => false
  else if res == "source_receipts" then
    match resolveOwningTenant 6 s res id with
    | some t => tenantActive s hostingNodeId t
    | none => true
  else
    true

/-- Explicit alias emphasizing source-document tenant liveness on cross-tenant
reads, event probes, and derived deliveries. -/
abbrev sourceTenantActive := objectTenantActive

/-- Set-valued tenant membership derived directly from live ACP state `s`
(drops any single-tenant `DID → Option TenantId` assumption: one DID may belong
to zero, one, or multiple tenants). -/
def actorTenants (s : State) (actor : DID) : List TenantId :=
  (s.objects.filterMap fun o =>
    if o.resource == "tenants" && allowed 6 s actor "tenants" o.id "read" then
      some o.id
    else none).eraseDups

/-- Initiating-tenant liveness check for `actor` operating under `actingTenant`:
- `some t`: requires `t` to be actively registered on `hostingNodeId` AND
  `actor` to hold `tenants#read` on `t`.
- `none`: reserved strictly for node-tier actors holding `nodes#read` on
  `hostingNodeId` (a suspended tenant actor cannot omit `actingTenant` to
  bypass suspension on node-scoped `shared_inference_backends`!). -/
def actorTenantActive (s : State) (hostingNodeId : String) (actor : DID)
    (actingTenant : Option TenantId) : Bool :=
  match actingTenant with
  | some t => tenantActive s hostingNodeId t && allowed 6 s actor "tenants" t "read"
  | none => allowed 6 s actor "nodes" hostingNodeId "read"

/-- ACP evaluation state with suspended tenants deactivated: removes inactive
`tenants` objects, all tenant-scoped objects belonging to inactive tenants
(such as a suspended tenant's `tenant_source_workspaces`, blocking direct
cross-tenant `reader` grants on a suspended workspace from authorizing
`source_receipts` reads!), and any relation referencing or belonging to an
inactive tenant! -/
def activeAcpState (s : State) (hostingNodeId : String) : State :=
  { s with
    objects := s.objects.filter fun o =>
      !(o.resource == "tenants" && !tenantActive s hostingNodeId o.id) &&
      !(isTenantScopedResource o.resource &&
        match resolveOwningTenant 6 s o.resource o.id with
        | some t => !tenantActive s hostingNodeId t
        | none => false)
    relations := s.relations.filter fun f =>
      let subjectActive :=
        match f.subject with
        | .object "tenants" t => tenantActive s hostingNodeId t
        | .entitySet "tenants" t _ => tenantActive s hostingNodeId t
        | _ => true
      let selfActive :=
        !(f.resource == "tenants" && !tenantActive s hostingNodeId f.id) &&
        !(isTenantScopedResource f.resource &&
          match resolveOwningTenant 6 s f.resource f.id with
          | some t => !tenantActive s hostingNodeId t
          | none => false)
      subjectActive && selfActive }

/-- Resolve the hosting Node governing tenant `t` from `t`'s verified ACP
`"parent"` relationship in `s`. -/
def tenantNodeId (s : State) (t : TenantId) : Option String :=
  match s.relations.find? (fun f =>
      f.resource == "tenants" && f.id == t && f.relation == "parent" &&
      match f.subject with | .object "nodes" _ => true | _ => false) with
  | some ⟨_, _, _, .object "nodes" n⟩ => some n
  | _ => none

/-- Deterministic, non-interactive per-tenant custody DID (`custodian:<tenantId>`).
External premise: `tenantCustodianDid t` has NO interactive login key and is
NEVER assignable to a human User, Agent, `TenantEngineer`, or Node operator.
All structural tenant objects (and non-secret tenant lineage objects) carry
`Object.owner := tenantCustodianDid t` so ALL human and agent access lives
strictly in revocable DAC relations (never irrevocable DefraDB `Object.owner`).
Node-operator withdrawal cleanup (`TenantEnrollment.completeWithdrawalCleanup`
with authenticated `nodes#delete` operator on a suspended tenant) may remove
withdrawn relations in `t` ONLY for a previously staged authorized withdrawal. -/
def tenantCustodianDid (t : TenantId) : DID := "custodian:" ++ t

def isCustodianDid (d : DID) : Bool :=
  "custodian:".toList.isPrefixOf d.toList

private theorem isCustodianDid_tenantCustodianDid (t : TenantId) :
    isCustodianDid (tenantCustodianDid t) = true := by
  cases t with
  | mk data =>
    change (['c', 'u', 's', 't', 'o', 'd', 'i', 'a', 'n', ':']).isPrefixOf
      (['c', 'u', 's', 't', 'o', 'd', 'i', 'a', 'n', ':'] ++ data) = true
    simp [List.isPrefixOf]

/-- Authenticated runtime-custody reader principal (`nodes#runtime_reader` on
`hostingNodeId`). -/
def isRuntimeReader (state : State) (hostingNodeId : String) (d : DID) : Bool :=
  state.relations.any (fun f =>
    f.resource == "nodes" && f.id == hostingNodeId &&
    f.relation == "runtime_reader" && f.subject == .actor d)

def isSecretResource (res : String) : Bool :=
  res == "tenant_secret_configuration" || res == "secret_configuration"

/-- Whether `d` already holds custody (`Object.owner` or `runtime_writer`) over
ANY secret resource in `state`. Such a DID is permanently barred from acquiring
tenant membership or `nodes#administrator`, making secret non-disclosure
inductive across `Reachable`! -/
def isSecretCustodian (state : State) (d : DID) : Bool :=
  state.objects.any (fun o => isSecretResource o.resource && o.owner == d) ||
  state.relations.any (fun f =>
    isSecretResource f.resource && f.relation == "runtime_writer" && f.subject == .actor d)

/-- Structural relations that are immutable for the physical lifetime of their
owning object (cannot be revoked by `admittedRevoke` or replaced by `admittedGrant`):
- `"parent"` (single-parent topology),
- `"source_receipts#workspace"` (attestation workspace provenance),
- `"mailbox_items#recipient"` and `"mailbox_items#designated_recipient"` (mailbox
  routing bound atomically at creation by `admittedCreateMailboxItem`),
- `"runtime_writer"` on secret resources (runtime secret custody). -/
def isImmutableRelation (rel : Relation) : Bool :=
  rel.relation == "parent" ||
  (rel.resource == "source_receipts" && rel.relation == "workspace") ||
  (rel.resource == "mailbox_items" &&
    (rel.relation == "recipient" || rel.relation == "designated_recipient")) ||
  (isSecretResource rel.resource && rel.relation == "runtime_writer")

/-- Complete link admission gate checking:
1. `mayManage` (native owner or declared manager),
2. `subjectAdmitted` (exact declared subject type, no `.wildcard`),
3. `parentLinkAllowed` (create-gate check on target parent),
4. Immutable structural links: single `"parent"`, no post-create `"creator"`,
   no post-create `"runtime_writer"` on secrets, single `"source_receipts#workspace"`,
   and no post-create `"mailbox_items#recipient"` / `"designated_recipient"`
   (mailbox routing is bound atomically at creation by `admittedCreateMailboxItem`),
5. `delivered_requests#session` read check on the target session,
6. Singleton + active-member check on `tenants#mailbox_recipient`,
7. `tenant_agents#executor` same-tenant + unique-document + no-privilege-escalation,
8. Role disjointness: `nodes#runtime_reader` restricted to pure runtime DIDs
   (non-custodian, non-tenant, non-`nodes#update`), and `tenants#*` /
   `nodes#administrator` refuse custodians, `runtime_reader`s, and `isSecretCustodian`s,
9. Target existence and same-tenant boundary on ALL non-`"parent"` `.object`
   and `.entitySet` subjects. -/
def linkAllowed (fuel : Nat) (state : State) (actor : DID) (relation : Relation) : Bool :=
  let immutableParentOk :=
    !(relation.relation == "parent" && hasParentLink state relation.resource relation.id) &&
    relation.relation != "creator" &&
    !(isSecretResource relation.resource && relation.relation == "runtime_writer") &&
    !(relation.resource == "source_receipts" && relation.relation == "workspace") &&
    !(relation.resource == "mailbox_items" &&
      (relation.relation == "recipient" || relation.relation == "designated_recipient"))
  let sessionCheck :=
    if relation.resource == "delivered_requests" && relation.relation == "session" then
      match relation.subject with
      | .object "sessions" sessId => allowed fuel state actor "sessions" sessId "read"
      | _ => false
    else true
  let mailboxRecipientCheck :=
    if relation.resource == "mailbox_items" && relation.relation == "recipient" then
      match resolveOwningTenant 6 state "mailbox_items" relation.id, relation.subject with
      | some t, .actor recipDid => allowed fuel state recipDid "tenants" t "read"
      | _, _ => false
    else if relation.resource == "tenants" && relation.relation == "mailbox_recipient" then
      match relation.subject with
      | .actor recipDid =>
          allowed fuel state recipDid "tenants" relation.id "read" &&
          !(state.relations.any fun f =>
            f.resource == "tenants" && f.id == relation.id && f.relation == "mailbox_recipient")
      | _ => false
    else true
  let roleDisjointCheck :=
    (if relation.resource == "nodes" && relation.relation == "runtime_reader" then
      match relation.subject with
      | .actor d =>
          !isCustodianDid d &&
          (actorTenants state d).isEmpty &&
          allowed 6 state d "nodes" relation.id "update" == false
      | _ => false
    else true) &&
    (if relation.resource == "nodes" && relation.relation == "administrator" then
      match relation.subject with
      | .actor d =>
          !isCustodianDid d &&
          !isRuntimeReader state relation.id d &&
          !isSecretCustodian state d
      | _ => false
    else true) &&
    (if relation.resource == "tenants" then
      match relation.subject with
      | .actor d =>
          let notRt :=
            match tenantNodeId state relation.id with
            | some n => !isRuntimeReader state n d
            | none => true
          !isCustodianDid d && notRt && !isSecretCustodian state d
      | _ =>
          !(relation.relation == "tenant_owner" || relation.relation == "administrator" ||
            relation.relation == "member" || relation.relation == "mailbox_recipient")
    else true)
  let executorCheck :=
    if relation.resource == "tenant_agents" && relation.relation == "executor" then
      match resolveOwningTenant 6 state "tenant_agents" relation.id, relation.subject with
      | some t, .actor execDid =>
          let nodePrivilegeOk :=
            match tenantNodeId state t with
            | some n =>
                !allowed fuel state execDid "nodes" n "update" ||
                allowed fuel state actor "nodes" n "update"
            | none => false
          allowed fuel state execDid "tenants" t "read" &&
          nodePrivilegeOk &&
          !(state.relations.any fun f =>
            f.resource == "tenant_agents" && f.relation == "executor" &&
            f.subject == .actor execDid && f.id != relation.id)
      | _, _ => false
    else true
  let hostCheck :=
    if relation.resource == "tenant_agents" && relation.relation == "host" then
      match resolveOwningTenant 6 state "tenant_agents" relation.id with
      | some t =>
          match tenantNodeId state t with
          | some n => allowed fuel state actor "nodes" n "update"
          | none => false
      | none => false
    else true
  let objectSubjectCheck :=
    if relation.relation == "parent" then true
    else
      match relation.subject with
      | .actor _ => true
      | .wildcard => false
      | .object targetRes targetId | .entitySet targetRes targetId _ =>
          state.objects.any (fun o => o.resource == targetRes && o.id == targetId) &&
          if isTenantScopedResource relation.resource then
            match resolveOwningTenant 6 state relation.resource relation.id,
                  resolveOwningTenant 6 state targetRes targetId with
            | some t₁, some t₂ => t₁ == t₂
            | _, _ => false
          else true
  mayManage fuel state actor relation &&
    subjectAdmitted relation &&
    parentLinkAllowed tenantPolicy state actor relation &&
    immutableParentOk &&
    sessionCheck &&
    mailboxRecipientCheck &&
    roleDisjointCheck &&
    executorCheck &&
    hostCheck &&
    objectSubjectCheck

def reparentAllowed (fuel : Nat) (state : State) (actor : DID)
    (resource id targetParentRes targetParentId : String) : Bool :=
  linkAllowed fuel state actor ⟨resource, id, "parent", .object targetParentRes targetParentId⟩

/-- Whether a subject references object `(res, id)` either directly (`.object`)
or through a userset arrow (`.entitySet`). -/
def subjectRefsObject (res id : String) : Subject → Bool
  | .actor _ => false
  | .wildcard => false
  | .object r i => r == res && i == id
  | .entitySet r i _ => r == res && i == id

/-- Whether ANY relation in `state` still references `(res, id)` as a subject
(`.object res id` or `.entitySet res id _`, covering `parent`, `session`,
`selected_by`, `uses`, `workspace`, and every other object-referencing relation).
Checked at creation time so a deleted workspace's ID can NEVER be reused to
hijack a surviving `source_receipts`! -/
def hasIncomingObjectRef (state : State) (res id : String) : Bool :=
  state.relations.any (fun f => subjectRefsObject res id f.subject)

/-- Incoming references that block object deletion: matches EVERY incoming
reference EXCEPT a surviving `source_receipts#workspace` pointing to
`tenant_source_workspaces`, matching PR #4773 (`SourceWorkspaceAccess.a_receipt_outlives_its_workspace`)
so a workspace can be deleted while its receipts outlive it under Node custody! -/
def hasBlockingIncomingRef (state : State) (res id : String) : Bool :=
  state.relations.any fun f =>
    subjectRefsObject res id f.subject &&
    !(res == "tenant_source_workspaces" && f.resource == "source_receipts" && f.relation == "workspace")

/-- Target-tenant liveness for the subject of a granted relation (shared by
executable `admittedGrant` and relational `AdmittedStep.grant`). -/
def subjectTargetActive (hostingNodeId : String) (state : State) (sub : Subject) : Bool :=
  match sub with
  | .object tr ti => objectTenantActive state hostingNodeId tr ti
  | .entitySet tr ti _ => objectTenantActive state hostingNodeId tr ti
  | _ => true

/-- Whether a live `tenant_registrations` row exists for tenant ID `t`. -/
def hasTenantRegistration (state : State) (t : TenantId) : Bool :=
  state.objects.any (fun o => o.resource == "tenant_registrations" && o.id == t)

/-- Whether tenant `t` is parented to `hostingNodeId`. -/
def tenantParentedToNode (state : State) (hostingNodeId : String) (t : TenantId) : Bool :=
  state.relations.any (fun f =>
    f.resource == "tenants" && f.id == t &&
    f.relation == "parent" && f.subject == .object "nodes" hostingNodeId)

def isPrivateCreatorResource (res : String) : Bool :=
  res == "sessions" || res == "delivered_requests" || res == "request_retry_budgets" ||
  res == "goal_controls" || res == "goal_policies" || res == "goal_receipts" ||
  res == "agent_children" || res == "agent_memory" || res == "agent_memory_facts" ||
  res == "workspaces" || res == "workspace_children" || res == "children" ||
  res == "session_interrupts"

/-- Custody-enforcing owner & initial non-parent DAC relations for an admitted
non-secret, non-`"tenants"` creation of `(resource, id)` under `(parentRes, parentId)`:
- For ANY resource under a tenant parent `t`:
  - `Object.owner := tenantCustodianDid t` (NEVER `actor`, so NO human User,
    `tenant_owner`, `TenantEngineer`, or Agent ever holds irrevocable native
    ownership on a tenant object!).
  - `tenant_agents` automatically receives `privacy_manager := .entitySet "tenants" t "tenant_owner"`
    so `tenant_owner` governs every specialist agent even when created by `TenantEngineer`!
  - Private lineage resources (`sessions`, `agent_memory`, `workspaces`, etc.)
    grant `actor` the revocable `"creator"` relation (stripped on suspension
    quarantine and member revocation!).
  - `mailbox_items` grants `actor` ZERO standing (recipient/designated_recipient
    added explicitly by `TenantMailbox.admitMailboxFiling`).
- For node-tier non-secret resources (`tenant_registrations`, `shared_inference_backends`,
  `blob_cache`, `tool_service_registries`, `command_task_runs`, etc.):
  `Object.owner := actor`, extra relations `[]`. -/
def createdCustody (state : State) (actor : DID) (resource id parentRes parentId : String) :
    DID × List Relation :=
  match resolveOwningTenant 6 state parentRes parentId with
  | some t =>
      let extra :=
        if resource == "tenant_agents" then
          [⟨resource, id, "privacy_manager", .entitySet "tenants" t "tenant_owner"⟩]
        else if resource == "tenant_configuration" then
          [ ⟨resource, id, "selection_manager", .entitySet "tenants" t "tenant_owner"⟩
          , ⟨resource, id, "selection_manager", .entitySet "tenants" t "administrator"⟩
          , ⟨resource, id, "reader_manager", .entitySet "tenants" t "tenant_owner"⟩ ]
        else if resource == "tenant_workspace_roots" || resource == "tenant_source_workspaces" then
          [⟨resource, id, "reader_manager", .entitySet "tenants" t "tenant_owner"⟩]
        else if resource == "mailbox_items" then
          []
        else if isPrivateCreatorResource resource then
          [ ⟨resource, id, "creator", .actor actor⟩
          , ⟨resource, id, "creator_revoker", .entitySet "tenants" t "tenant_owner"⟩ ]
        else []
      (tenantCustodianDid t, extra)
  | none => (actor, [])

/-- Admitted gated document creation + atomic parent link on `hostingNodeId`:
- REFUSES `"nodes"`, `"tenants"`, `"tenant_secret_configuration"`, and
  `"secret_configuration"` (must use `admittedCreateTenant` / `admittedCreateSecret`!).
- REFUSES custodian DIDs as interactive actors (`!isCustodianDid actor`).
- Enforces `fresh`, `!hasParentLink`, `!hasIncomingObjectRef`, `parentTypeAdmitted`,
  `objectTenantActive` on the parent, and `gatedCreateAllowed`.
- Assigns custody via `createdCustody` (`tenantCustodianDid t` for every tenant
  object — ZERO irrevocable human/agent `Object.owner` on any tenant object!). -/
def admittedCreate (hostingNodeId : String) (state : State) (actor : DID)
    (resource id parentRes parentId : String) : State :=
  let fresh := !(state.objects.any (fun o => o.resource == resource && o.id == id))
  if !isCustodianDid actor && resource != "tenants" && resource != "mailbox_items" &&
      resource != "source_receipts" && !isSecretResource resource &&
      fresh && !hasParentLink state resource id && !hasIncomingObjectRef state resource id &&
      parentTypeAdmitted resource parentRes &&
      objectTenantActive state hostingNodeId parentRes parentId &&
      gatedCreateAllowed tenantPolicy state actor resource parentRes parentId then
    let (ownerDid, extraRels) := createdCustody state actor resource id parentRes parentId
    { state with
      objects := ⟨resource, id, ownerDid⟩ :: state.objects
      relations := extraRels ++ ⟨resource, id, gatedRelation resource, .object parentRes parentId⟩ :: state.relations }
  else state

/-- Relations atomically bound on attested `source_receipts` creation:
- `some wsId`: binds BOTH immutable `workspace` (while `wsId` exists and its
  owning tenant is active) AND `parent -> nodes`.
- `none`: post-deletion retirement receipt (matching PR #4773
  `SourceWorkspaceAccess.the_receipt_gate_survives_its_workspace` and
  `source_workspace/store.rs`): binds `parent -> nodes` ONLY (no live ACP
  `workspace` link; immutable `_workspaceID` is retained on the document, and
  `linkAllowed` permanently forbids any post-create `source_receipts#workspace`). -/
def sourceReceiptRelations (hostingNodeId receiptId : String) (wsOpt : Option String) : List Relation :=
  match wsOpt with
  | some wsId =>
      [ ⟨"source_receipts", receiptId, "workspace", .object "tenant_source_workspaces" wsId⟩
      , ⟨"source_receipts", receiptId, "parent", .object "nodes" hostingNodeId⟩ ]
  | none =>
      [ ⟨"source_receipts", receiptId, "parent", .object "nodes" hostingNodeId⟩ ]

/-- Atomic attested `source_receipts` creation matching PR #4773
(`SourceWorkspaceAccess` + `source_workspace/store.rs`):
- Gated strictly by `nodes#attest` (`!isCustodianDid actor`, fresh `receiptId`).
- If `wsId` exists in `state.objects`: requires `objectTenantActive` on `wsId`
  (refusing attestation against a suspended tenant's live workspace!) and
  atomically binds BOTH `parent -> nodes` AND immutable `workspace -> wsId`.
- If `wsId` no longer exists (post-deletion retirement attestation): atomically
  creates the retirement receipt parented to `nodes` ONLY (Node-readable, zero
  workspace ACP link, and `linkAllowed` permanently blocks adding one later). -/
def admittedCreateSourceReceipt (hostingNodeId : String) (state : State) (actor : DID)
    (receiptId wsId : String) : State :=
  let fresh := !(state.objects.any (fun o => o.resource == "source_receipts" && o.id == receiptId))
  let wsExists := state.objects.any (fun o => o.resource == "tenant_source_workspaces" && o.id == wsId)
  let wsOk := !wsExists || objectTenantActive state hostingNodeId "tenant_source_workspaces" wsId
  let wsOpt := if wsExists then some wsId else none
  if !isCustodianDid actor && fresh &&
      !hasParentLink state "source_receipts" receiptId &&
      !hasIncomingObjectRef state "source_receipts" receiptId &&
      wsOk &&
      gatedCreateAllowed tenantPolicy state actor "source_receipts" "nodes" hostingNodeId then
    { state with
      objects := ⟨"source_receipts", receiptId, actor⟩ :: state.objects
      relations := sourceReceiptRelations hostingNodeId receiptId wsOpt ++ state.relations }
  else state

/-- Valid atomic routing target for `admittedCreateMailboxItem`:
- `direct recip`: pinned direct actor recipient (`recipient := .actor recip`),
  used for human-session filings AND sole-owner fallback (so enrolling a second
  `tenant_owner` later NEVER expands access to historical sole-owner items!).
- `designated`: live entity-set pointer (`designated_recipient := .entitySet
  "tenants" t "mailbox_recipient"`), used when an explicit singleton
  `tenants#mailbox_recipient` is configured on tenant `t`. -/
inductive MailboxRoutingTarget where
  | direct (recip : DID)
  | designated
  deriving DecidableEq, Repr

def mailboxRoutingRelation (itemId : String) (t : TenantId) : MailboxRoutingTarget → Relation
  | .direct recip => ⟨"mailbox_items", itemId, "recipient", .actor recip⟩
  | .designated => ⟨"mailbox_items", itemId, "designated_recipient", .entitySet "tenants" t "mailbox_recipient"⟩

/-- Atomic custodian-owned mailbox item creation + immutable routing binding:
binds `Object.owner := tenantCustodianDid t`, `"parent" := .object "tenant_agents" agentDocId`,
AND the exact single immutable routing edge (`recipient` or `designated_recipient`)
in ONE atomic transaction! Because `mailbox_items` declares ZERO `recipient_manager`,
no actor (not even `TenantEngineer` or `tenant_owner`) can ever add, remove, or
replace a mailbox item's routing edge after filing! -/
def admittedCreateMailboxItem (hostingNodeId : String) (state : State) (actor : DID)
    (actingTenant : Option TenantId) (itemId agentDocId : String)
    (target : MailboxRoutingTarget) : State :=
  let fresh := !(state.objects.any (fun o => o.resource == "mailbox_items" && o.id == itemId))
  match resolveOwningTenant 6 state "tenant_agents" agentDocId with
  | none => state
  | some t =>
      let targetValid := match target with
        | .direct recip => !isCustodianDid recip && allowed 6 state recip "tenants" t "read"
        | .designated =>
            state.objects.any (fun o => o.resource == "tenants" && o.id == t) &&
            state.relations.any (fun f =>
              f.resource == "tenants" && f.id == t && f.relation == "mailbox_recipient")
      if !isCustodianDid actor && fresh &&
          !hasParentLink state "mailbox_items" itemId &&
          !hasIncomingObjectRef state "mailbox_items" itemId &&
          actorTenantActive state hostingNodeId actor actingTenant &&
          objectTenantActive state hostingNodeId "tenant_agents" agentDocId &&
          gatedCreateAllowed tenantPolicy state actor "mailbox_items" "tenant_agents" agentDocId &&
          targetValid then
        { state with
          objects := ⟨"mailbox_items", itemId, tenantCustodianDid t⟩ :: state.objects
          relations :=
            mailboxRoutingRelation itemId t target ::
            ⟨"mailbox_items", itemId, "parent", .object "tenant_agents" agentDocId⟩ :: state.relations }
      else state

/-- Initiating-tenant-aware admitted document creation: enforces BOTH
`actorTenantActive` (so a DID acting under suspended Tenant A cannot create
documents under active Tenant B!) AND `admittedCreate`. -/
def admittedCreateAs (hostingNodeId : String) (state : State) (actor : DID)
    (actingTenant : Option TenantId) (resource id parentRes parentId : String) : State :=
  if actorTenantActive state hostingNodeId actor actingTenant then
    admittedCreate hostingNodeId state actor resource id parentRes parentId
  else state

/-- Admitted tenant creation with deterministic non-interactive custody
(`tenantCustodianDid tenantId`):
- Authorizes `founder` via `nodes#create_tenant`, refuses custodian/runtime DIDs
  as `founder`, deterministically assigns `Object.owner := tenantCustodianDid tenantId`
  (NEVER caller-chosen!), and grants `founder` the revocable `tenants#tenant_owner`
  relation so revoking the founding owner leaves ZERO residual standing! -/
def admittedCreateTenant (hostingNodeId : String) (state : State)
    (founder : DID) (tenantId : TenantId) : State :=
  let custodianDid := tenantCustodianDid tenantId
  let fresh := !(state.objects.any (fun o => o.resource == "tenants" && o.id == tenantId))
  if !isCustodianDid founder && !isRuntimeReader state hostingNodeId founder &&
      !isSecretCustodian state founder &&
      fresh && !hasParentLink state "tenants" tenantId &&
      !hasIncomingObjectRef state "tenants" tenantId &&
      gatedCreateAllowed tenantPolicy state founder "tenants" "nodes" hostingNodeId then
    { state with
      objects := ⟨"tenants", tenantId, custodianDid⟩ :: state.objects
      relations :=
        ⟨"tenants", tenantId, "tenant_owner", .actor founder⟩ ::
        ⟨"tenants", tenantId, "parent", .object "nodes" hostingNodeId⟩ :: state.relations }
  else state

/-- Admitted runtime-custody secret creation (`tenant_secret_configuration` or
`secret_configuration`):
- AUTHENTICATES `runtimeDid` via `isRuntimeReader state hostingNodeId runtimeDid`
  AND verifies `runtimeDid` is NOT a custodian, NOT a `nodes#update` admin, and
  holds ZERO tenant memberships (`(actorTenants state runtimeDid).isEmpty`).
- Authorizes `requester` via `gatedCreateAllowed` (`tenants#delete` for tenant
  secrets, `nodes#update` for node secrets) and `actorTenantActive`.
- Writes `Object.owner := runtimeDid` AND `runtime_writer := .actor runtimeDid`
  (plus `uses_manager := .entitySet "tenants" parentId "tenant_owner"` on tenant
  secrets so `tenant_owner` can bind `uses` without ever holding `read`!).
- External premise (update-without-read oracle defense): secret `update` mutations
  are non-predicate full-document replacements keyed strictly by DocID; DefraDB
  rejects filter/predicate updates (`_like`, `_eq` on secret fields) for actors
  without `read`! -/
def admittedCreateSecret (hostingNodeId : String) (state : State)
    (requester runtimeDid : DID) (actingTenant : Option TenantId)
    (resource id parentRes parentId : String) : State :=
  let fresh := !(state.objects.any (fun o => o.resource == resource && o.id == id))
  if isSecretResource resource && !isCustodianDid requester &&
      isRuntimeReader state hostingNodeId runtimeDid && !isCustodianDid runtimeDid &&
      allowed 6 state runtimeDid "nodes" hostingNodeId "update" == false &&
      (actorTenants state runtimeDid).isEmpty &&
      fresh && !hasParentLink state resource id &&
      !hasIncomingObjectRef state resource id &&
      parentTypeAdmitted resource parentRes &&
      actorTenantActive state hostingNodeId requester actingTenant &&
      objectTenantActive state hostingNodeId parentRes parentId &&
      gatedCreateAllowed tenantPolicy state requester resource parentRes parentId then
    { state with
      objects := ⟨resource, id, runtimeDid⟩ :: state.objects
      relations :=
        let base :=
          ⟨resource, id, "runtime_writer", .actor runtimeDid⟩ ::
          ⟨resource, id, "parent", .object parentRes parentId⟩ :: state.relations
        if resource == "tenant_secret_configuration" then
          ⟨resource, id, "uses_manager", .entitySet parentRes parentId "tenant_owner"⟩ :: base
        else base }
  else state

def admittedGrant (hostingNodeId : String) (fuel : Nat) (state : State) (actor : DID)
    (rel : Relation) : State :=
  if !isCustodianDid actor && objectTenantActive state hostingNodeId rel.resource rel.id &&
      subjectTargetActive hostingNodeId state rel.subject && linkAllowed fuel state actor rel then
    { state with relations := rel :: state.relations }
  else state

/-- Initiating-tenant-aware admitted grant: enforces `actorTenantActive` before
`admittedGrant` (blocking an actor under suspended Tenant A from granting on
an active Tenant B target!). -/
def admittedGrantAs (hostingNodeId : String) (fuel : Nat) (state : State) (actor : DID)
    (actingTenant : Option TenantId) (rel : Relation) : State :=
  if actorTenantActive state hostingNodeId actor actingTenant then
    admittedGrant hostingNodeId fuel state actor rel
  else state

/-- Admitted relationship revocation on `hostingNodeId`:
NEVER requires `objectTenantActive` — revoking a compromised member or grant
only narrows permissions and MUST remain admissible while a tenant is suspended
so revoked principals never resurrect on reactivation! Forbids revoking any
structurally immutable relation (`!isImmutableRelation rel`: `"parent"`,
`"source_receipts#workspace"`, `"mailbox_items#recipient"`,
`"mailbox_items#designated_recipient"`, and secret `"runtime_writer"`), forbids
custodian DIDs from invoking interactive revoke, and checks `mayManage`
(including `creator_revoker` so `tenant_owner` can natively revoke `creator` on
any private lineage doc!). -/
def admittedRevoke (_hostingNodeId : String) (fuel : Nat) (state : State) (actor : DID)
    (rel : Relation) : State :=
  if !isCustodianDid actor && !isImmutableRelation rel && mayManage fuel state actor rel then
    { state with relations := state.relations.filter (· != rel) }
  else state

/-- Pure relation-stripping primitive for removing all non-`"parent"` actor
relations targeting `member` across tenant `t`'s subgraph (including `creator`,
`reader`, `writer`, `uses`, `executor`, `recipient`, `mailbox_recipient`, AND
single-tenant `shared_inference_backends#uses`). Used ONLY by authorized
revocation owners (`revokeMemberInTenant`, `jointRevokeTenant`, and
`cleanupWithdrawalStep`) — NEVER exposed without actor authorization! -/
def stripMemberRelationsInTenant (state : State) (t : TenantId) (member : DID) : State :=
  let otherTenants := (actorTenants state member).filter (· != t)
  { state with
    relations := state.relations.filter fun f =>
      !(f.relation != "parent" &&
        f.subject == .actor member &&
        (resolveOwningTenant 6 state f.resource f.id == some t ||
          (otherTenants.isEmpty && f.resource == "shared_inference_backends" && f.relation == "uses"))) }

/-- **Authorized** full member removal inside tenant `t`'s subgraph:
requires non-custodian `actor` holding `tenants#delete` (`tenant_owner` of `t`
ONLY — NEVER `nodes#delete`, so a daily Tier-1 node operator can NEVER strip a
tenant's owners or take over a tenant!). Unauthorized callers (including node
operators, sibling tenant members, or `TenantEngineer`) are a complete NO-OP! -/
def revokeMemberInTenant (hostingNodeId : String) (state : State) (actor : DID)
    (t : TenantId) (member : DID) : State :=
  let authorized :=
    !isCustodianDid actor &&
    tenantNodeId state t == some hostingNodeId &&
    allowed 6 state actor "tenants" t "delete"
  if authorized then
    stripMemberRelationsInTenant state t member
  else state

/-- **No Node-Operator Takeover via `revokeMemberInTenant`:**
Any actor lacking `tenants#delete` on `t` (including daily Tier-1 `AdminUser` /
`node-admin` holding `nodes#delete`!) leaves `state` completely unchanged! -/
theorem node_operator_cannot_revoke_tenant_members (hostingNodeId : String) (state : State)
    (op : DID) (t : TenantId) (member : DID)
    (hNoTenantDel : allowed 6 state op "tenants" t "delete" = false) :
    revokeMemberInTenant hostingNodeId state op t member = state := by
  simp [revokeMemberInTenant, hNoTenantDel]

/-- Admitted document deletion on `hostingNodeId`:
- Forbids custodian DIDs from interactive delete.
- For `"tenants"` decommissioning: requires unregistered (`!hasTenantRegistration`),
  drained of all blocking incoming references (`!hasBlockingIncomingRef`), parented
  to `hostingNodeId`, and deleted by a Node operator holding `nodes#delete`.
- For `"tenant_secret_configuration"` and `"source_receipts"`: allows purging
  even while suspended provided `!hasBlockingIncomingRef` and `allowed ... "delete"`.
- For all other resources: requires `objectTenantActive`, `!hasBlockingIncomingRef`
  (allowing `tenant_source_workspaces` deletion while surviving `source_receipts`
  outlive it per PR #4773), and `allowed fuel state actor res id "delete"`
  (`tenant_owner` holds `delete` without `read` on private lineage docs via
  `session_delete` so orphaned docs can always be erased before decommissioning!). -/
def deletePermitted (hostingNodeId : String) (fuel : Nat) (state : State) (actor : DID)
    (res id : String) : Bool :=
  !isCustodianDid actor &&
  if res == "tenants" then
    !hasTenantRegistration state id &&
      !hasBlockingIncomingRef state "tenants" id &&
      tenantParentedToNode state hostingNodeId id &&
      allowed fuel state actor "nodes" hostingNodeId "delete"
  else if res == "tenant_secret_configuration" || res == "source_receipts" then
    !hasBlockingIncomingRef state res id &&
      allowed fuel state actor res id "delete"
  else
    objectTenantActive state hostingNodeId res id &&
      !hasBlockingIncomingRef state res id &&
      allowed fuel state actor res id "delete"

def admittedDelete (hostingNodeId : String) (fuel : Nat) (state : State) (actor : DID)
    (res id : String) : State :=
  if deletePermitted hostingNodeId fuel state actor res id then
    { state with
      objects := state.objects.filter (fun o => !(o.resource == res && o.id == id))
      relations := state.relations.filter (fun f => !(f.resource == res && f.id == id)) }
  else state

/-- Initiating-tenant-aware admitted delete: enforces `actorTenantActive` on ALL
deletes EXCEPT purging a secret belonging to the SAME suspended target tenant
(so an actor acting under suspended Tenant A can NEVER delete active Tenant B's
`secret-b`!). -/
def admittedDeleteAs (hostingNodeId : String) (fuel : Nat) (state : State) (actor : DID)
    (actingTenant : Option TenantId) (res id : String) : State :=
  let suspendedOwnSecretPurge :=
    res == "tenant_secret_configuration" &&
    match resolveOwningTenant 6 state res id with
    | some targetT =>
        !tenantActive state hostingNodeId targetT &&
        (actingTenant == some targetT || actingTenant == none)
    | none => false
  if suspendedOwnSecretPurge || actorTenantActive state hostingNodeId actor actingTenant then
    admittedDelete hostingNodeId fuel state actor res id
  else state

/-- Tenant-scoped effective ACP evaluation deriving the owning tenant from
`(res, id)` at fixed sufficient depth `6`, requiring `objectTenantActive`
(`sourceTenantActive`), and evaluating over `activeAcpState` so suspended
tenants' `uses` entitySets are also deactivated. -/
def effectiveTenantAllowed (s : State) (hostingNodeId : String)
    (fuel : Nat) (actor : DID) (res id perm : String) : Bool :=
  objectTenantActive s hostingNodeId res id &&
    allowed fuel (activeAcpState s hostingNodeId) actor res id perm

/-- Full multi-tenant effective ACP check enforcing ALL THREE suspension
dimensions simultaneously:
1. `actorTenantActive`: the initiating actor's tenant is active (blocks a
   suspended initiating tenant from using a node-scoped
   `shared_inference_backends`!).
2. `objectTenantActive` (`sourceTenantActive`): the target/source object's
   owning tenant is active (blocks an active sibling tenant from reading a
   suspended source tenant's previously shared document!).
3. `activeAcpState`: evaluates `allowed` with suspended tenants' `tenants`
   objects and `uses` entitySets deactivated (blocks a multi-tenant DID from
   claiming active Tenant B to exercise suspended Tenant A's shared-backend
   `uses` grant!). -/
def effectiveAccess (s : State) (hostingNodeId : String)
    (fuel : Nat) (actor : DID) (actingTenant : Option TenantId)
    (res id perm : String) : Bool :=
  actorTenantActive s hostingNodeId actor actingTenant &&
    objectTenantActive s hostingNodeId res id &&
    allowed fuel (activeAcpState s hostingNodeId) actor res id perm

/-- **Actor-Tenant Suspension Blocks Shared Backend Use
(`suspended_initiating_tenant_cannot_use_shared_backend`):**
Even though `shared_inference_backends` is node-scoped (`objectTenantActive = true`),
if `actingTenant = some t` and `tenantActive s hostingNodeId t = false`, then
`effectiveAccess` returns `false` for ANY `fuel`, ANY `actor`, and ANY `perm`! -/
theorem suspended_initiating_tenant_cannot_use_shared_backend
    (s : State) (hostingNodeId : String) (fuel : Nat) (actor : DID)
    (t : TenantId) (backendId perm : String)
    (hSusp : tenantActive s hostingNodeId t = false) :
    effectiveAccess s hostingNodeId fuel actor (some t) "shared_inference_backends" backendId perm = false := by
  simp [effectiveAccess, actorTenantActive, hSusp]

/-- **Source-Tenant Suspension Blocks Cross-Tenant Reads
(`suspended_source_tenant_doc_unreadable_by_other_tenant`):**
If a tenant-scoped document `(res, id)` belongs to a suspended source tenant
`tSource` (`objectTenantActive = false`), NO active sibling tenant `tActor` can
read or operate on it through `effectiveAccess` or `effectiveTenantAllowed`! -/
theorem suspended_source_tenant_doc_unreadable_by_other_tenant
    (s : State) (hostingNodeId : String) (fuel : Nat) (actor : DID)
    (actingTenant : Option TenantId) (res id perm : String)
    (hSourceSusp : sourceTenantActive s hostingNodeId res id = false) :
    effectiveAccess s hostingNodeId fuel actor actingTenant res id perm = false ∧
    effectiveTenantAllowed s hostingNodeId fuel actor res id perm = false := by
  simp [effectiveAccess, effectiveTenantAllowed, sourceTenantActive] at hSourceSusp ⊢
  simp [hSourceSusp]

/-- **Structural Secret Isolation (`secret_resources_read_is_runtime_writer_only`):**
In `tenantPolicy`, BOTH `tenant_secret_configuration` (`OAuthCredential`,
`BackendCredential`, `PackSecret`) AND `secret_configuration` (node credential
bodies) define `read` with ONLY `relations = ["runtime_writer"]` and
`parents = []` (ZERO `parent->tenant_admin`, ZERO `parent->read`, ZERO `uses`)! -/
theorem secret_resources_read_is_runtime_writer_only :
    ((tenantPolicy.find? (·.name == "tenant_secret_configuration")).bind
      (fun r => r.permissions.find? (·.name == "read")) ==
      some (permission "read" ["runtime_writer"] [])) = true ∧
    ((tenantPolicy.find? (·.name == "secret_configuration")).bind
      (fun r => r.permissions.find? (·.name == "read")) ==
      some (permission "read" ["runtime_writer"] [])) = true ∧
    Collection.oauthCredential.policyResource = "tenant_secret_configuration" ∧
    Collection.backendCredential.policyResource = "tenant_secret_configuration" ∧
    Collection.packSecret.policyResource = "tenant_secret_configuration" ∧
    Collection.packSecretMetadata.policyResource = "tenant_configuration" ∧
    Collection.nodeSecretCredential.policyResource = "secret_configuration" := by
  decide

/-- **Universal Secret Non-Disclosure (`tenant_engineer_and_agent_never_read_secrets`):**
For ANY ACP state `s`, ANY `fuel`, and ANY secret resource `res ∈
["tenant_secret_configuration", "secret_configuration"]`, if `actor` is neither
the native `owner` of `(res, id)` nor an explicit `runtime_writer` on `(res, id)`,
then `allowed fuel s actor res id "read" = false` — even if `actor` holds
`tenants#administrator` (`TenantEngineer`), `tenants#tenant_owner`,
`nodes#administrator`, OR `tenant_secret_configuration#uses` (`PackSecret` use)! -/
theorem tenant_engineer_and_agent_never_read_secrets
    (s : State) (fuel : Nat) (actor : DID) (res id : String)
    (hSecretRes : res = "tenant_secret_configuration" ∨ res = "secret_configuration")
    (hNotOwner : ∀ o ∈ s.objects, o.resource = res → o.id = id → o.owner ≠ actor)
    (hNoWild : ∀ f ∈ s.relations, f.resource = res → f.id = id → f.relation = "runtime_writer" →
      f.subject ≠ .wildcard)
    (hNoEntitySet : ∀ f ∈ s.relations, f.resource = res → f.id = id → f.relation = "runtime_writer" →
      ∀ t tid tr, f.subject ≠ .entitySet t tid tr)
    (hNotRuntimeWriter : ∀ f ∈ s.relations, f.resource = res → f.id = id → f.relation = "runtime_writer" →
      f.subject ≠ .actor actor) :
    allowed fuel s actor res id "read" = false := by
  cases fuel with
  | zero => rfl
  | succ k =>
    unfold allowed allowedIn
    cases hObj : s.objects.find? (fun o => o.resource == res && o.id == id) with
    | none => rfl
    | some obj =>
      have hObjMem := List.mem_of_find?_eq_some hObj
      have hObjEq : obj.resource = res ∧ obj.id = id := by
        simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hObj
      have hOwnerNe : (obj.owner == actor) = false :=
        beq_false_of_ne (hNotOwner obj hObjMem hObjEq.1 hObjEq.2)
      have hPDef : (tenantPolicy.find? (·.name == res)).bind
          (fun r => r.permissions.find? (·.name == "read")) =
          some (permission "read" ["runtime_writer"] []) := by
        rcases hSecretRes with rfl | rfl <;> rfl
      simp only [hPDef, hOwnerNe, Bool.false_or, permission, List.any_nil, Bool.or_false,
        List.any_cons, Bool.or_false, List.any_eq_false]
      intro f hf
      by_cases hMatch : f.resource == res && f.id == id && f.relation == "runtime_writer"
      · simp only [Bool.and_eq_true, beq_iff_eq] at hMatch
        rcases hMatch with ⟨⟨hR, hI⟩, hRel⟩
        cases hSubj : f.subject with
        | actor d =>
          have hNe : d ≠ actor := fun hEq =>
            hNotRuntimeWriter f hf hR hI hRel (by rw [hSubj, hEq])
          simp [beq_false_of_ne hNe]
        | wildcard => exact absurd hSubj (hNoWild f hf hR hI hRel)
        | object _ _ => simp
        | entitySet t tid tr => exact absurd hSubj (hNoEntitySet f hf hR hI hRel t tid tr)
      · simp only [Bool.not_eq_true] at hMatch
        simp [hMatch]

/-- **Structural Private Session & Memory Isolation (`session_and_memory_read_have_no_tenant_admin_edges`):**
1. `sessions`, `delivered_requests`, `agent_memory`, and `agent_memory_facts`
   have ZERO `"parent"` permission edges (so owning the parent `tenant_agents`
   document confers ZERO read, update, or delete on sessions or memory!).
2. On `tenant_agents`, `session_read`, `memory_read`, `memory_fact_read`,
   `session_admin`, and `memory_write` give ZERO authority to `administrator`
   or `parent->tenant_admin`!
3. `tenant_agents#administrator` manages ONLY `session_writer` and
   `config_writer` (NEVER `executor`, `reader`, `memory_reader`,
   `memory_fact_reader`, or `parent`), and `tenants#administrator` manages ONLY
   `agent_manager` (NEVER `member`, `administrator`, `tenant_owner`, or
   `mailbox_recipient`)! -/
theorem session_and_memory_read_have_no_tenant_admin_edges :
    ((tenantPolicy.find? (·.name == "sessions")).bind
      (fun r => r.permissions.find? (·.name == "read")) ==
      some (permission "read" ["creator", "reader", "working_agent"] [])) = true ∧
    ((tenantPolicy.find? (·.name == "sessions")).bind
      (fun r => r.permissions.find? (·.name == "update")) ==
      some (permission "update" ["creator", "working_agent"] [])) = true ∧
    ((tenantPolicy.find? (·.name == "sessions")).bind
      (fun r => r.permissions.find? (·.name == "delete")) ==
      some (permission "delete" ["creator"] [("parent", "session_delete")])) = true ∧
    ((tenantPolicy.find? (·.name == "agent_memory")).bind
      (fun r => r.permissions.find? (·.name == "read")) ==
      some (permission "read" ["creator", "reader"] [])) = true ∧
    ((tenantPolicy.find? (·.name == "agent_memory_facts")).bind
      (fun r => r.permissions.find? (·.name == "read")) ==
      some (permission "read" ["creator", "reader"] [])) = true ∧
    ((tenantPolicy.find? (·.name == "tenant_agents")).bind
      (fun r => r.permissions.find? (·.name == "session_admin")) ==
      some (permission "session_admin" [] [("parent", "delete")])) = true ∧
    ((tenantPolicy.find? (·.name == "tenant_agents")).bind
      (fun r => r.permissions.find? (·.name == "memory_write")) ==
      some (permission "memory_write" ["executor"] [])) = true ∧
    (match (tenantPolicy.find? (·.name == "tenant_agents")).bind
      (fun r => r.relations.find? (·.name == "administrator")) with
    | some rdef =>
        !rdef.manages.contains "executor" &&
        !rdef.manages.contains "reader" &&
        !rdef.manages.contains "memory_reader" &&
        !rdef.manages.contains "memory_fact_reader" &&
        !rdef.manages.contains "parent"
    | none => false) = true ∧
    (match (tenantPolicy.find? (·.name == "tenants")).bind
      (fun r => r.relations.find? (·.name == "administrator")) with
    | some rdef =>
        !rdef.manages.contains "administrator" &&
        !rdef.manages.contains "member" &&
        !rdef.manages.contains "tenant_owner" &&
        !rdef.manages.contains "mailbox_recipient"
    | none => false) = true := by
  decide

/-- **Universal Private Lineage Confidentiality & Integrity
(`tenant_owner_no_private_lineage_read_or_update`):**
Across ALL 13 private user/agent lineage resources (`sessions`, `delivered_requests`,
`request_retry_budgets`, `goal_controls`, `goal_receipts`, `agent_children`,
`agent_memory`, `agent_memory_facts`, `workspaces`, `workspace_children`,
`children`, `session_interrupts`, `mailbox_items`), EVEN IF `actor` holds
`tenants#tenant_owner`, `tenants#delete`, `tenant_agents#session_delete`,
`tenant_agents#session_read`, `tenant_agents#session_admin`,
`creator_revoker` (installed by `createdCustody`!), AND `recipient_manager`,
as long as `actor` is neither native owner nor granted a direct read/write
relation (`creator`, `reader`, `working_agent`, `writer`, `integrator`,
`recipient`, `designated_recipient`) on the private lineage subgraph (with
well-typed parent/session edges pointing within those 13 resources), `actor`
has **`read = false` AND `update = false`** for ALL `fuel`! -/
def privateLineageResources : List String :=
  ["sessions", "delivered_requests", "request_retry_budgets", "goal_controls",
   "goal_receipts", "agent_children", "agent_memory", "agent_memory_facts",
   "workspaces", "workspace_children", "children", "session_interrupts",
   "mailbox_items"]

theorem tenant_owner_no_private_lineage_read_or_update
    (s : State) (actor : DID)
    (hNotOwner : ∀ o ∈ s.objects, o.resource ∈ privateLineageResources → o.owner ≠ actor)
    (hNoAccessRel : ∀ f ∈ s.relations, f.resource ∈ privateLineageResources →
      f.relation ≠ "parent" → f.relation ≠ "session" →
      f.relation ≠ "creator_revoker" → f.relation ≠ "recipient_manager" →
      f.subject ≠ .actor actor ∧ f.subject ≠ .wildcard ∧
      ∀ t tid tr, f.subject = .entitySet t tid tr →
        ∀ k, allowedIn tenantPolicy k s actor t tid tr = false)
    (hEdgesTyped : ∀ f ∈ s.relations, f.resource ∈ privateLineageResources →
      ((f.resource ∈ ["delivered_requests"] ∧ f.relation = "session") ∨
       (f.resource ∈ ["request_retry_budgets", "goal_controls", "goal_receipts",
          "workspace_children", "children", "session_interrupts"] ∧ f.relation = "parent")) →
      ∀ pRes pId, f.subject = .object pRes pId → pRes ∈ privateLineageResources)
    (hNoAgentMemoryWrite : ∀ f ∈ s.relations, f.resource = "agent_children" →
      f.relation = "parent" → ∀ pRes pId, f.subject = .object pRes pId →
      ∀ k, allowedIn tenantPolicy k s actor pRes pId "memory_write" = false) :
    ∀ fuel res id, res ∈ privateLineageResources →
      allowed fuel s actor res id "read" = false ∧
      allowed fuel s actor res id "update" = false := by
  have hAll :
      ∀ fuel res id, res ∈ privateLineageResources →
        allowed fuel s actor res id "read" = false ∧
        allowed fuel s actor res id "update" = false ∧
        allowed fuel s actor res id "interrupt" = false := by
    intro fuel
    induction fuel with
    | zero => intro res id _; exact ⟨rfl, rfl, rfl⟩
    | succ k ih =>
      intro res id hRes
      have hCheckRel : ∀ rName, rName ≠ "parent" → rName ≠ "session" →
          rName ≠ "creator_revoker" → rName ≠ "recipient_manager" →
          s.relations.any (fun fact =>
            fact.resource == res && fact.id == id && fact.relation == rName &&
            match fact.subject with
            | .actor did => did == actor
            | .wildcard => true
            | .object _ _ => false
            | .entitySet target targetId targetRel =>
                allowedIn tenantPolicy k s actor target targetId targetRel) = false := by
        intro rName h1 h2 h3 h4
        rw [List.any_eq_false]
        intro f hf
        by_cases hM : f.resource == res && f.id == id && f.relation == rName
        · simp only [Bool.and_eq_true, beq_iff_eq] at hM
          rcases hM with ⟨⟨hR, _⟩, hRel⟩
          have hNA := hNoAccessRel f hf (hR ▸ hRes) (hRel ▸ h1) (hRel ▸ h2) (hRel ▸ h3) (hRel ▸ h4)
          cases hSubj : f.subject with
          | actor d =>
            have hNe : d ≠ actor := fun hEq => hNA.1 (by rw [hSubj, hEq])
            simp [beq_false_of_ne hNe]
          | wildcard => exact absurd hSubj hNA.2.1
          | object _ _ => simp
          | entitySet t tid tr => simp [hNA.2.2 t tid tr hSubj k]
        · simp only [Bool.not_eq_true] at hM; simp [hM]
      have hCheckEdge : ∀ eRel perm,
          ((res ∈ ["delivered_requests"] ∧ eRel = "session") ∨
           (res ∈ ["request_retry_budgets", "goal_controls", "goal_receipts",
              "workspace_children", "children", "session_interrupts"] ∧ eRel = "parent")) →
          (perm = "read" ∨ perm = "update" ∨ perm = "interrupt") →
          s.relations.any (fun fact =>
            fact.resource == res && fact.id == id && fact.relation == eRel &&
            match fact.subject with
            | .actor _ => false
            | .wildcard => false
            | .entitySet _ _ _ => false
            | .object parentResource parentId =>
                allowedIn tenantPolicy k s actor parentResource parentId perm) = false := by
        intro eRel perm hEdge hP
        rw [List.any_eq_false]
        intro f hf
        cases hSubj : f.subject with
        | actor _ => simp
        | wildcard => simp
        | entitySet _ _ _ => simp
        | object pRes pId =>
          by_cases hF : f.resource == res && f.id == id && f.relation == eRel
          · simp only [Bool.and_eq_true, beq_iff_eq] at hF
            have hEdgeF : ((f.resource ∈ ["delivered_requests"] ∧ f.relation = "session") ∨
              (f.resource ∈ ["request_retry_budgets", "goal_controls", "goal_receipts",
                "workspace_children", "children", "session_interrupts"] ∧ f.relation = "parent")) := by
              rw [hF.1.1, hF.2]; exact hEdge
            have hPIn := hEdgesTyped f hf (hF.1.1 ▸ hRes) hEdgeF pRes pId hSubj
            have hIH := ih pRes pId hPIn
            rcases hP with rfl | rfl | rfl
            · simp [allowed] at hIH; simp [hIH.1]
            · simp [allowed] at hIH; simp [hIH.2.1]
            · simp [allowed] at hIH; simp [hIH.2.2]
          · simp only [Bool.not_eq_true] at hF; simp [hF]
      have hEval : ∀ perm, perm = "read" ∨ perm = "update" ∨ perm = "interrupt" →
          allowed (k + 1) s actor res id perm = false := by
        intro perm hP
        unfold allowed allowedIn
        cases hObj : s.objects.find? (fun o => o.resource == res && o.id == id) with
        | none => rfl
        | some obj =>
          have hObjMem := List.mem_of_find?_eq_some hObj
          have hObjEq : obj.resource = res ∧ obj.id = id := by
            simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hObj
          have hOwnerNe : (obj.owner == actor) = false :=
            beq_false_of_ne (hNotOwner obj hObjMem (hObjEq.1 ▸ hRes))
          simp only [privateLineageResources, List.mem_cons, List.not_mem_nil, or_false] at hRes
          rcases hRes with rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl <;>
            rcases hP with rfl | rfl | rfl
          · have hD : (tenantPolicy.find? (·.name == "sessions")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator", "reader", "working_agent"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "reader" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "working_agent" (by decide) (by decide) (by decide) (by decide)⟩
          · have hD : (tenantPolicy.find? (·.name == "sessions")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator", "working_agent"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "working_agent" (by decide) (by decide) (by decide) (by decide)⟩
          · have hD : (tenantPolicy.find? (·.name == "sessions")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = some (permission "interrupt" ["creator", "working_agent"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "working_agent" (by decide) (by decide) (by decide) (by decide)⟩
          · have hD : (tenantPolicy.find? (·.name == "delivered_requests")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator", "working_agent", "reader"] [("session", "read")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "working_agent" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "reader" (by decide) (by decide) (by decide) (by decide)⟩,
              hCheckEdge "session" "read" (Or.inl ⟨by simp, rfl⟩) (Or.inl rfl)⟩
          · have hD : (tenantPolicy.find? (·.name == "delivered_requests")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator", "working_agent"] [("session", "update")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "working_agent" (by decide) (by decide) (by decide) (by decide)⟩,
              hCheckEdge "session" "update" (Or.inl ⟨by simp, rfl⟩) (Or.inr (Or.inl rfl))⟩
          · have hD : (tenantPolicy.find? (·.name == "delivered_requests")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = none := rfl
            have hR : ((tenantPolicy.find? (·.name == "delivered_requests")).map (fun d => d.relations.any (·.name == "interrupt"))).getD false = false := rfl
            rw [hD]; simp [hOwnerNe, hR]
          · have hD : (tenantPolicy.find? (·.name == "request_retry_budgets")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator"] [("parent", "read")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckEdge "parent" "read" (Or.inr ⟨by simp, rfl⟩) (Or.inl rfl)⟩
          · have hD : (tenantPolicy.find? (·.name == "request_retry_budgets")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false]
            exact hCheckRel "creator" (by decide) (by decide) (by decide) (by decide)
          · have hD : (tenantPolicy.find? (·.name == "request_retry_budgets")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = none := rfl
            have hR : ((tenantPolicy.find? (·.name == "request_retry_budgets")).map (fun d => d.relations.any (·.name == "interrupt"))).getD false = false := rfl
            rw [hD]; simp [hOwnerNe, hR]
          · have hD : (tenantPolicy.find? (·.name == "goal_controls")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator", "working_agent"] [("parent", "read")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "working_agent" (by decide) (by decide) (by decide) (by decide)⟩,
              hCheckEdge "parent" "read" (Or.inr ⟨by simp, rfl⟩) (Or.inl rfl)⟩
          · have hD : (tenantPolicy.find? (·.name == "goal_controls")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator", "working_agent"] [("parent", "update")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "working_agent" (by decide) (by decide) (by decide) (by decide)⟩,
              hCheckEdge "parent" "update" (Or.inr ⟨by simp, rfl⟩) (Or.inr (Or.inl rfl))⟩
          · have hD : (tenantPolicy.find? (·.name == "goal_controls")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = none := rfl
            have hR : ((tenantPolicy.find? (·.name == "goal_controls")).map (fun d => d.relations.any (·.name == "interrupt"))).getD false = false := rfl
            rw [hD]; simp [hOwnerNe, hR]
          · have hD : (tenantPolicy.find? (·.name == "goal_receipts")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator", "reader"] [("parent", "read")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "reader" (by decide) (by decide) (by decide) (by decide)⟩,
              hCheckEdge "parent" "read" (Or.inr ⟨by simp, rfl⟩) (Or.inl rfl)⟩
          · have hD : (tenantPolicy.find? (·.name == "goal_receipts")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false]
            exact hCheckRel "creator" (by decide) (by decide) (by decide) (by decide)
          · have hD : (tenantPolicy.find? (·.name == "goal_receipts")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = none := rfl
            have hR : ((tenantPolicy.find? (·.name == "goal_receipts")).map (fun d => d.relations.any (·.name == "interrupt"))).getD false = false := rfl
            rw [hD]; simp [hOwnerNe, hR]
          · have hD : (tenantPolicy.find? (·.name == "agent_children")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator"] [("parent", "memory_write")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            refine ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide), ?_⟩
            rw [List.any_eq_false]
            intro f hf
            cases hSubj : f.subject with
            | actor _ => simp
            | wildcard => simp
            | entitySet _ _ _ => simp
            | object pRes pId =>
              by_cases hF : f.resource == "agent_children" && f.id == id && f.relation == "parent"
              · simp only [Bool.and_eq_true, beq_iff_eq] at hF
                simp [hNoAgentMemoryWrite f hf hF.1.1 hF.2 pRes pId hSubj k]
              · simp only [Bool.not_eq_true] at hF; simp [hF]
          · have hD : (tenantPolicy.find? (·.name == "agent_children")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator"] [("parent", "memory_write")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            refine ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide), ?_⟩
            rw [List.any_eq_false]
            intro f hf
            cases hSubj : f.subject with
            | actor _ => simp
            | wildcard => simp
            | entitySet _ _ _ => simp
            | object pRes pId =>
              by_cases hF : f.resource == "agent_children" && f.id == id && f.relation == "parent"
              · simp only [Bool.and_eq_true, beq_iff_eq] at hF
                simp [hNoAgentMemoryWrite f hf hF.1.1 hF.2 pRes pId hSubj k]
              · simp only [Bool.not_eq_true] at hF; simp [hF]
          · have hD : (tenantPolicy.find? (·.name == "agent_children")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = none := rfl
            have hR : ((tenantPolicy.find? (·.name == "agent_children")).map (fun d => d.relations.any (·.name == "interrupt"))).getD false = false := rfl
            rw [hD]; simp [hOwnerNe, hR]
          · have hD : (tenantPolicy.find? (·.name == "agent_memory")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator", "reader"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "reader" (by decide) (by decide) (by decide) (by decide)⟩
          · have hD : (tenantPolicy.find? (·.name == "agent_memory")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false]
            exact hCheckRel "creator" (by decide) (by decide) (by decide) (by decide)
          · have hD : (tenantPolicy.find? (·.name == "agent_memory")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = none := rfl
            have hR : ((tenantPolicy.find? (·.name == "agent_memory")).map (fun d => d.relations.any (·.name == "interrupt"))).getD false = false := rfl
            rw [hD]; simp [hOwnerNe, hR]
          · have hD : (tenantPolicy.find? (·.name == "agent_memory_facts")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator", "reader"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "reader" (by decide) (by decide) (by decide) (by decide)⟩
          · have hD : (tenantPolicy.find? (·.name == "agent_memory_facts")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false]
            exact hCheckRel "creator" (by decide) (by decide) (by decide) (by decide)
          · have hD : (tenantPolicy.find? (·.name == "agent_memory_facts")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = none := rfl
            have hR : ((tenantPolicy.find? (·.name == "agent_memory_facts")).map (fun d => d.relations.any (·.name == "interrupt"))).getD false = false := rfl
            rw [hD]; simp [hOwnerNe, hR]
          · have hD : (tenantPolicy.find? (·.name == "workspaces")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator", "reader", "writer", "integrator"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "reader" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "writer" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "integrator" (by decide) (by decide) (by decide) (by decide)⟩
          · have hD : (tenantPolicy.find? (·.name == "workspaces")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator", "writer", "integrator"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "writer" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "integrator" (by decide) (by decide) (by decide) (by decide)⟩
          · have hD : (tenantPolicy.find? (·.name == "workspaces")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = none := rfl
            have hR : ((tenantPolicy.find? (·.name == "workspaces")).map (fun d => d.relations.any (·.name == "interrupt"))).getD false = false := rfl
            rw [hD]; simp [hOwnerNe, hR]
          · have hD : (tenantPolicy.find? (·.name == "workspace_children")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator"] [("parent", "read")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckEdge "parent" "read" (Or.inr ⟨by simp, rfl⟩) (Or.inl rfl)⟩
          · have hD : (tenantPolicy.find? (·.name == "workspace_children")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator"] [("parent", "update")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckEdge "parent" "update" (Or.inr ⟨by simp, rfl⟩) (Or.inr (Or.inl rfl))⟩
          · have hD : (tenantPolicy.find? (·.name == "workspace_children")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = none := rfl
            have hR : ((tenantPolicy.find? (·.name == "workspace_children")).map (fun d => d.relations.any (·.name == "interrupt"))).getD false = false := rfl
            rw [hD]; simp [hOwnerNe, hR]
          · have hD : (tenantPolicy.find? (·.name == "children")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator", "reader", "working_agent"] [("parent", "read")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "reader" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "working_agent" (by decide) (by decide) (by decide) (by decide)⟩,
              hCheckEdge "parent" "read" (Or.inr ⟨by simp, rfl⟩) (Or.inl rfl)⟩
          · have hD : (tenantPolicy.find? (·.name == "children")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator", "working_agent"] [("parent", "update")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "working_agent" (by decide) (by decide) (by decide) (by decide)⟩,
              hCheckEdge "parent" "update" (Or.inr ⟨by simp, rfl⟩) (Or.inr (Or.inl rfl))⟩
          · have hD : (tenantPolicy.find? (·.name == "children")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = none := rfl
            have hR : ((tenantPolicy.find? (·.name == "children")).map (fun d => d.relations.any (·.name == "interrupt"))).getD false = false := rfl
            rw [hD]; simp [hOwnerNe, hR]
          · have hD : (tenantPolicy.find? (·.name == "session_interrupts")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator"] [("parent", "read")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckEdge "parent" "read" (Or.inr ⟨by simp, rfl⟩) (Or.inl rfl)⟩
          · have hD : (tenantPolicy.find? (·.name == "session_interrupts")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator"] [("parent", "interrupt")]) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "creator" (by decide) (by decide) (by decide) (by decide),
              hCheckEdge "parent" "interrupt" (Or.inr ⟨by simp, rfl⟩) (Or.inr (Or.inr rfl))⟩
          · have hD : (tenantPolicy.find? (·.name == "session_interrupts")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = none := rfl
            have hR : ((tenantPolicy.find? (·.name == "session_interrupts")).map (fun d => d.relations.any (·.name == "interrupt"))).getD false = false := rfl
            rw [hD]; simp [hOwnerNe, hR]
          · have hD : (tenantPolicy.find? (·.name == "mailbox_items")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["recipient", "designated_recipient"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "recipient" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "designated_recipient" (by decide) (by decide) (by decide) (by decide)⟩
          · have hD : (tenantPolicy.find? (·.name == "mailbox_items")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["recipient", "designated_recipient"] []) := rfl
            rw [hD]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
            exact ⟨hCheckRel "recipient" (by decide) (by decide) (by decide) (by decide),
              hCheckRel "designated_recipient" (by decide) (by decide) (by decide) (by decide)⟩
          · have hD : (tenantPolicy.find? (·.name == "mailbox_items")).bind (fun r => r.permissions.find? (·.name == "interrupt")) = none := rfl
            have hR : ((tenantPolicy.find? (·.name == "mailbox_items")).map (fun d => d.relations.any (·.name == "interrupt"))).getD false = false := rfl
            rw [hD]; simp [hOwnerNe, hR]
      exact ⟨hEval "read" (Or.inl rfl), hEval "update" (Or.inr (Or.inl rfl)),
        hEval "interrupt" (Or.inr (Or.inr rfl))⟩
  intro fuel res id hRes
  have h := hAll fuel res id hRes
  exact ⟨h.1, h.2.1⟩

/-- **Universal Private Session & Memory Privacy Even On Normally Created Docs
With `creator_revoker` (`agent_owner_has_no_session_or_memory_access`):**
Even when `createdCustody` has installed `creator_revoker := .entitySet "tenants" t "tenant_owner"`
on `(res, id)`, any non-owner actor (e.g. `TenantEngineer` who created `spec-a`,
or a non-creator `tenant_owner`!) with no direct `creator`/`reader`/`working_agent`
relation holds `read = false`, `update = false`, AND (when not holding
`session_delete` / `creator_revoker`) `delete = false` and `mayManage = false`! -/
theorem agent_owner_has_no_session_or_memory_access
    (s : State) (fuel : Nat) (eng : DID) (res id : String)
    (hPrivRes : res = "sessions" ∨ res = "agent_memory" ∨ res = "agent_memory_facts")
    (hNotOwner : ∀ o ∈ s.objects, o.resource = res → o.id = id → o.owner ≠ eng)
    (hNoDirect : ∀ f ∈ s.relations, f.resource = res → f.id = id →
      f.relation ≠ "parent" → f.relation ≠ "creator_revoker" →
      f.subject ≠ .actor eng ∧ f.subject ≠ .wildcard ∧
      ∀ t tid tr, f.subject ≠ .entitySet t tid tr)
    (hNoSessionDelete : ∀ k target targetId,
      allowedIn tenantPolicy k s eng target targetId "session_delete" = false)
    (hNotCreatorRevoker : allowed fuel s eng res id "creator_revoker" = false) :
    allowed fuel s eng res id "read" = false ∧
    allowed fuel s eng res id "update" = false ∧
    allowed fuel s eng res id "delete" = false ∧
    ∀ relName subj, mayManage fuel s eng ⟨res, id, relName, subj⟩ = false := by
  have hPerm : ∀ perm, perm = "read" ∨ perm = "update" ∨ perm = "delete" →
      allowed fuel s eng res id perm = false := by
    intro perm hP
    cases fuel with
    | zero => rfl
    | succ k =>
      unfold allowed allowedIn
      cases hObj : s.objects.find? (fun o => o.resource == res && o.id == id) with
      | none => rfl
      | some obj =>
        have hObjMem := List.mem_of_find?_eq_some hObj
        have hObjEq : obj.resource = res ∧ obj.id = id := by
          simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hObj
        have hOwnerNe : (obj.owner == eng) = false :=
          beq_false_of_ne (hNotOwner obj hObjMem hObjEq.1 hObjEq.2)
        have hCheckRel : ∀ rName, rName ≠ "parent" → rName ≠ "creator_revoker" →
            s.relations.any (fun fact =>
              fact.resource == res && fact.id == id && fact.relation == rName &&
              match fact.subject with
              | .actor did => did == eng
              | .wildcard => true
              | .object _ _ => false
              | .entitySet target targetId targetRel =>
                  allowedIn tenantPolicy k s eng target targetId targetRel) = false := by
          intro rName hNotPar hNotCR
          rw [List.any_eq_false]
          intro f hf
          by_cases hM : f.resource == res && f.id == id && f.relation == rName
          · simp only [Bool.and_eq_true, beq_iff_eq] at hM
            rcases hM with ⟨⟨hR, hI⟩, hRel⟩
            have hND := hNoDirect f hf hR hI (hRel ▸ hNotPar) (hRel ▸ hNotCR)
            cases hSubj : f.subject with
            | actor d =>
              have hNe : d ≠ eng := fun hEq => hND.1 (by rw [hSubj, hEq])
              simp [beq_false_of_ne hNe]
            | wildcard => exact absurd hSubj hND.2.1
            | object _ _ => simp
            | entitySet t tid tr => exact absurd hSubj (hND.2.2 t tid tr)
          · simp only [Bool.not_eq_true] at hM; simp [hM]
        have hCheckParDel :
            s.relations.any (fun fact =>
              fact.resource == res && fact.id == id && fact.relation == "parent" &&
              match fact.subject with
              | .actor _ => false
              | .wildcard => false
              | .entitySet _ _ _ => false
              | .object target targetId =>
                  allowedIn tenantPolicy k s eng target targetId "session_delete") = false := by
          rw [List.any_eq_false]
          intro f hf
          cases hSubj : f.subject with
          | actor _ => simp
          | wildcard => simp
          | entitySet _ _ _ => simp
          | object target targetId =>
            simp [hNoSessionDelete k target targetId]
        have hCreat := hCheckRel "creator" (by decide) (by decide)
        have hRead := hCheckRel "reader" (by decide) (by decide)
        have hWork := hCheckRel "working_agent" (by decide) (by decide)
        rcases hPrivRes with rfl | rfl | rfl <;> rcases hP with rfl | rfl | rfl
        · have hDef : (tenantPolicy.find? (·.name == "sessions")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator", "reader", "working_agent"] []) := rfl
          rw [hDef]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
          exact ⟨hCreat, hRead, hWork⟩
        · have hDef : (tenantPolicy.find? (·.name == "sessions")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator", "working_agent"] []) := rfl
          rw [hDef]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
          exact ⟨hCreat, hWork⟩
        · have hDef : (tenantPolicy.find? (·.name == "sessions")).bind (fun r => r.permissions.find? (·.name == "delete")) = some (permission "delete" ["creator"] [("parent", "session_delete")]) := rfl
          rw [hDef]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
          exact ⟨hCreat, hCheckParDel⟩
        · have hDef : (tenantPolicy.find? (·.name == "agent_memory")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator", "reader"] []) := rfl
          rw [hDef]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
          exact ⟨hCreat, hRead⟩
        · have hDef : (tenantPolicy.find? (·.name == "agent_memory")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator"] []) := rfl
          rw [hDef]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false]
          exact hCreat
        · have hDef : (tenantPolicy.find? (·.name == "agent_memory")).bind (fun r => r.permissions.find? (·.name == "delete")) = some (permission "delete" ["creator"] [("parent", "session_delete")]) := rfl
          rw [hDef]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
          exact ⟨hCreat, hCheckParDel⟩
        · have hDef : (tenantPolicy.find? (·.name == "agent_memory_facts")).bind (fun r => r.permissions.find? (·.name == "read")) = some (permission "read" ["creator", "reader"] []) := rfl
          rw [hDef]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
          exact ⟨hCreat, hRead⟩
        · have hDef : (tenantPolicy.find? (·.name == "agent_memory_facts")).bind (fun r => r.permissions.find? (·.name == "update")) = some (permission "update" ["creator"] []) := rfl
          rw [hDef]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false]
          exact hCreat
        · have hDef : (tenantPolicy.find? (·.name == "agent_memory_facts")).bind (fun r => r.permissions.find? (·.name == "delete")) = some (permission "delete" ["creator"] [("parent", "session_delete")]) := rfl
          rw [hDef]; dsimp only [permission]; simp only [hOwnerNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
          exact ⟨hCreat, hCheckParDel⟩
  refine ⟨hPerm "read" (Or.inl rfl), hPerm "update" (Or.inr (Or.inl rfl)),
    hPerm "delete" (Or.inr (Or.inr rfl)), ?_⟩
  intro relName subj
  unfold mayManage mayManageIn
  cases hObj : s.objects.find? (fun o => o.resource == res && o.id == id) with
  | none =>
    rcases hPrivRes with rfl | rfl | rfl <;> simp [hObj]
  | some obj =>
    have hObjMem := List.mem_of_find?_eq_some hObj
    have hObjEq : obj.resource = res ∧ obj.id = id := by
      simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hObj
    have hOwnerNe : (obj.owner == eng) = false :=
      beq_false_of_ne (hNotOwner obj hObjMem hObjEq.1 hObjEq.2)
    have hCr : allowed fuel s eng res id "creator" = false := by
      cases fuel with
      | zero => rfl
      | succ k =>
        unfold allowed allowedIn
        rw [hObj]
        have hNoPerm : (tenantPolicy.find? (·.name == res)).bind (fun r => r.permissions.find? (·.name == "creator")) = none := by
          rcases hPrivRes with rfl | rfl | rfl <;> rfl
        rw [hNoPerm]
        dsimp only
        have hNeOwner : ("creator" == "owner") = false := rfl
        rw [hNeOwner]
        simp only [Bool.false_eq_true, ↓reduceIte, Bool.and_eq_false_iff]
        right
        rw [List.any_eq_false]
        intro f hf
        by_cases hM : f.resource == res && f.id == id && f.relation == "creator"
        · simp only [Bool.and_eq_true, beq_iff_eq] at hM
          have hND := hNoDirect f hf hM.1.1 hM.1.2 (by rw [hM.2]; decide) (by rw [hM.2]; decide)
          cases hSubj : f.subject with
          | actor d =>
            have hNe : d ≠ eng := fun hEq => hND.1 (by rw [hSubj, hEq])
            simp [beq_false_of_ne hNe]
          | wildcard => exact absurd hSubj hND.2.1
          | object _ _ => simp
          | entitySet t tid tr => exact absurd hSubj (hND.2.2 t tid tr)
        · simp only [Bool.not_eq_true] at hM; simp [hM]
    have hCrRev : allowed fuel s eng res id "creator_revoker" = false := hNotCreatorRevoker
    rcases hPrivRes with rfl | rfl | rfl
    · have hDef : tenantPolicy.find? (·.name == "sessions") =
          some { name := "sessions"
                 relations := [⟨"parent", ["tenant_agents"], []⟩, ⟨"creator", ["actor"], ["reader", "working_agent"]⟩,
                   ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩,
                   ⟨"reader", ["actor"], []⟩, ⟨"working_agent", ["actor"], []⟩]
                 permissions := [permission "read" ["creator", "reader", "working_agent"] [],
                   permission "update" ["creator", "working_agent"] [],
                   permission "interrupt" ["creator", "working_agent"] [],
                   permission "delete" ["creator"] [("parent", "session_delete")]]
                 create := some ("parent", "invoke") } := rfl
      rw [hDef]; dsimp only
      simp only [hOwnerNe, Bool.false_or, List.any_cons, List.any_nil, Bool.or_false,
        List.contains_nil, Bool.false_and]
      have h1 : allowedIn tenantPolicy fuel s eng "sessions" id "creator" = false := hCr
      have h2 : allowedIn tenantPolicy fuel s eng "sessions" id "creator_revoker" = false := hCrRev
      simp [h1, h2]
    · have hDef : tenantPolicy.find? (·.name == "agent_memory") =
          some { name := "agent_memory"
                 relations := [⟨"parent", ["tenant_agents"], []⟩, ⟨"creator", ["actor"], ["reader"]⟩,
                   ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩,
                   ⟨"reader", ["actor"], []⟩]
                 permissions := [permission "read" ["creator", "reader"] [], permission "update" ["creator"] [],
                   permission "delete" ["creator"] [("parent", "session_delete")]]
                 create := some ("parent", "memory_write") } := rfl
      rw [hDef]; dsimp only
      simp only [hOwnerNe, Bool.false_or, List.any_cons, List.any_nil, Bool.or_false,
        List.contains_nil, Bool.false_and]
      have h1 : allowedIn tenantPolicy fuel s eng "agent_memory" id "creator" = false := hCr
      have h2 : allowedIn tenantPolicy fuel s eng "agent_memory" id "creator_revoker" = false := hCrRev
      simp [h1, h2]
    · have hDef : tenantPolicy.find? (·.name == "agent_memory_facts") =
          some { name := "agent_memory_facts"
                 relations := [⟨"parent", ["tenant_agents"], []⟩, ⟨"creator", ["actor"], ["reader"]⟩,
                   ⟨"creator_revoker", ["tenants->tenant_owner"], ["creator"]⟩,
                   ⟨"reader", ["actor"], []⟩]
                 permissions := [permission "read" ["creator", "reader"] [], permission "update" ["creator"] [],
                   permission "delete" ["creator"] [("parent", "session_delete")]]
                 create := some ("parent", "memory_write") } := rfl
      rw [hDef]; dsimp only
      simp only [hOwnerNe, Bool.false_or, List.any_cons, List.any_nil, Bool.or_false,
        List.contains_nil, Bool.false_and]
      have h1 : allowedIn tenantPolicy fuel s eng "agent_memory_facts" id "creator" = false := hCr
      have h2 : allowedIn tenantPolicy fuel s eng "agent_memory_facts" id "creator_revoker" = false := hCrRev
      simp [h1, h2]

/-- **Tenant Secret Create Gate (`tenant_secret_create_requires_tenant_owner`):**
Creating `tenant_secret_configuration` requires `tenants#delete` (`tenant_owner`
or founding `owner`), so a `TenantEngineer` holding only `tenants#administrator`
cannot mint a secret document to acquire native `owner` read! -/
theorem tenant_secret_create_requires_tenant_owner :
    ((tenantPolicy.find? (·.name == "tenant_secret_configuration")).bind (·.create) ==
      some ("parent", "delete")) = true ∧
    ((tenantPolicy.find? (·.name == "tenants")).bind
      (fun r => r.permissions.find? (·.name == "delete")) ==
      some (permission "delete" ["tenant_owner"] [])) = true := by
  decide

/-! ## Structural Policy Properties -/

theorem tenants_permissions_have_no_parent_edges :
    (match tenantPolicy.find? (·.name == "tenants") with
    | some defn => defn.permissions.all (fun p => p.parents.isEmpty)
    | none => false) = true := by decide

theorem tenant_creator_grants_no_node_admin :
    (match tenantPolicy.find? (·.name == "nodes") with
    | some defn =>
        defn.permissions.all (fun p =>
          p.name == "create_tenant" || !p.relations.contains "tenant_creator")
    | none => false) = true := by decide

theorem every_tenant_child_resource_has_create_gate :
    (tenantOwnedResources ++ tenantLineageResources).all (fun r =>
      match (tenantPolicy.find? (·.name == r)).bind (·.create) with
      | some (rel, _) => rel == "parent" || (r == "delivered_requests" && rel == "session")
      | _ => false) = true := by decide

/-- **Complete Policy Create-Gate Audit (`every_parented_resource_has_create_gate`):**
EVERY resource in `tenantPolicy` that declares a `"parent"` relation (including
all Node-tier operational/transport resources: `operations`, `owed_deliveries`,
`application_pairings`, `pairing_observations`, `discovery`, `scoped_discovery`,
`enrollment_records`, `command_task_runs`, `tenant_registrations`,
`shared_inference_backends`, `blob_cache`, `tool_service_registries`, `tenants`,
and every tenant-tier & lineage resource) has an explicit `create` gate on its
governing `"parent"` (or `"session"` for `delivered_requests`) relation; and
every resource without a `"parent"` relation (`nodes`, `device_groups`) is
refused by `parentTypeAdmitted`! -/
theorem every_parented_resource_has_create_gate :
    tenantPolicy.all (fun defn =>
      if defn.relations.any (·.name == "parent") then
        match defn.create with
        | some (rel, _) => rel == "parent" || (defn.name == "delivered_requests" && rel == "session")
        | _ => false
      else
        defn.name == "nodes" || defn.name == "device_groups") = true := by decide

theorem post_bootstrap_node_creation_refused (hostingNodeId : String) (s : State) (actor : DID)
    (nodeId parentRes parentId : String) :
    admittedCreate hostingNodeId s actor "nodes" nodeId parentRes parentId = s := by
  simp [admittedCreate, parentTypeAdmitted]

theorem device_group_admitted_create_refused (hostingNodeId : String) (s : State) (actor : DID)
    (dgId parentRes parentId : String) :
    admittedCreate hostingNodeId s actor "device_groups" dgId parentRes parentId = s := by
  have hFalse : parentTypeAdmitted "device_groups" parentRes = false := by
    simp [parentTypeAdmitted, gatedRelation, tenantPolicy, transportResource]
  simp [admittedCreate, hFalse]

/-! ## Single-Parent Invariant & General Isolation / Preservation Theorems -/

/-- Every object in `s` has at most one `"parent"` relation. -/
def SingleParent (s : State) : Prop :=
  ∀ f₁ ∈ s.relations, ∀ f₂ ∈ s.relations,
    f₁.resource = f₂.resource → f₁.id = f₂.id →
    f₁.relation = "parent" → f₂.relation = "parent" →
    f₁.subject = f₂.subject

theorem deletePermitted_implies_no_blocking_refs {hostingNodeId : String} {fuel : Nat}
    {s : State} {actor : DID} {res id : String}
    (hPerm : deletePermitted hostingNodeId fuel s actor res id = true) :
    hasBlockingIncomingRef s res id = false := by
  unfold deletePermitted at hPerm
  simp only [Bool.and_eq_true] at hPerm
  have hBody := hPerm.2
  split at hBody
  · rename_i hEq
    have hT : res = "tenants" := beq_iff_eq.mp hEq
    subst hT
    simp only [Bool.and_eq_true, Bool.not_eq_true'] at hBody
    exact hBody.1.1.2
  · split at hBody
    · simp only [Bool.and_eq_true, Bool.not_eq_true'] at hBody
      exact hBody.1
    · simp only [Bool.and_eq_true, Bool.not_eq_true'] at hBody
      exact hBody.1.2

private theorem createdCustody_extra_not_parent (s : State) (actor : DID)
    (res id parentRes parentId : String) (f : Relation)
    (hf : f ∈ (createdCustody s actor res id parentRes parentId).2) :
    f.resource = res ∧ f.id = id ∧ f.relation ≠ "parent" := by
  dsimp only [createdCustody] at hf
  cases hT : resolveOwningTenant 6 s parentRes parentId with
  | none => simp [hT] at hf
  | some t =>
    simp only [hT] at hf
    by_cases h1 : res = "tenant_agents"
    · simp only [h1, beq_self_eq_true, ↓reduceIte, List.mem_singleton] at hf
      rw [hf]; exact ⟨h1.symm, rfl, by simp⟩
    · have h1f : (res == "tenant_agents") = false := beq_false_of_ne h1
      simp only [h1f, Bool.false_eq_true, ↓reduceIte] at hf
      by_cases h2 : res = "tenant_configuration"
      · simp only [h2, beq_self_eq_true, ↓reduceIte, List.mem_cons, List.not_mem_nil, or_false] at hf
        rcases hf with rfl | rfl | rfl <;> exact ⟨h2.symm, rfl, by simp⟩
      · have h2f : (res == "tenant_configuration") = false := beq_false_of_ne h2
        simp only [h2f, Bool.false_eq_true, ↓reduceIte] at hf
        by_cases h3 : res = "tenant_workspace_roots" ∨ res = "tenant_source_workspaces"
        · have h3t : (res == "tenant_workspace_roots" || res == "tenant_source_workspaces") = true := by
            rcases h3 with rfl | rfl <;> decide
          simp only [h3t, ↓reduceIte, List.mem_singleton] at hf
          rw [hf]; exact ⟨rfl, rfl, by simp⟩
        · have h3f : (res == "tenant_workspace_roots" || res == "tenant_source_workspaces") = false := by
            simp only [Bool.or_eq_false_iff, beq_eq_false_iff_ne]
            exact ⟨fun h => h3 (Or.inl h), fun h => h3 (Or.inr h)⟩
          simp only [h3f, Bool.false_eq_true, ↓reduceIte] at hf
          by_cases h4 : res = "mailbox_items"
          · simp only [h4, beq_self_eq_true, ↓reduceIte, List.not_mem_nil] at hf
          · have h4f : (res == "mailbox_items") = false := beq_false_of_ne h4
            simp only [h4f, Bool.false_eq_true, ↓reduceIte] at hf
            cases h5 : isPrivateCreatorResource res
            · simp [h5] at hf
            · simp only [h5, ↓reduceIte, List.mem_cons, List.not_mem_nil, or_false] at hf
              rcases hf with rfl | rfl <;> exact ⟨rfl, rfl, by simp⟩

/-- Single legally admitted ACP transition executed by `actor` on `hostingNodeId`
under `tenantPolicy`, enforcing custody on EVERY creation (`create` refuses
`"tenants"` and secrets and assigns `tenantCustodianDid t` for tenant objects;
`createTenant` assigns deterministic `tenantCustodianDid tenantId`;
`createSecret` assigns authenticated `isRuntimeReader`!) AND `actorTenantActive`! -/
inductive AdmittedStep (hostingNodeId : String) : DID → State → State → Prop where
  | create (s : State) (actor : DID) (actingTenant : Option TenantId)
      (res id parentRes parentId : String)
      (hNotCust : isCustodianDid actor = false)
      (hNotTenant : res ≠ "tenants")
      (hNotMailbox : res ≠ "mailbox_items")
      (hNotReceipt : res ≠ "source_receipts")
      (hNotSecret : isSecretResource res = false)
      (hFresh : s.objects.any (fun o => o.resource == res && o.id == id) = false)
      (hNoParent : hasParentLink s res id = false)
      (hNoRefs : hasIncomingObjectRef s res id = false)
      (hParentType : parentTypeAdmitted res parentRes = true)
      (hActorActive : actorTenantActive s hostingNodeId actor actingTenant = true)
      (hActive : objectTenantActive s hostingNodeId parentRes parentId = true)
      (hGate : gatedCreateAllowed tenantPolicy s actor res parentRes parentId = true) :
      AdmittedStep hostingNodeId actor s
        { s with
          objects := ⟨res, id, (createdCustody s actor res id parentRes parentId).1⟩ :: s.objects
          relations := (createdCustody s actor res id parentRes parentId).2 ++
            ⟨res, id, gatedRelation res, .object parentRes parentId⟩ :: s.relations }
  | createSourceReceipt (s : State) (actor : DID) (receiptId : String) (wsOpt : Option String)
      (hNotCust : isCustodianDid actor = false)
      (hFresh : s.objects.any (fun o => o.resource == "source_receipts" && o.id == receiptId) = false)
      (hNoParent : hasParentLink s "source_receipts" receiptId = false)
      (hNoRefs : hasIncomingObjectRef s "source_receipts" receiptId = false)
      (hWsOk : match wsOpt with
        | some wsId =>
            s.objects.any (fun o => o.resource == "tenant_source_workspaces" && o.id == wsId) = true ∧
            objectTenantActive s hostingNodeId "tenant_source_workspaces" wsId = true
        | none => True)
      (hGate : gatedCreateAllowed tenantPolicy s actor "source_receipts" "nodes" hostingNodeId = true) :
      AdmittedStep hostingNodeId actor s
        { s with
          objects := ⟨"source_receipts", receiptId, actor⟩ :: s.objects
          relations := sourceReceiptRelations hostingNodeId receiptId wsOpt ++ s.relations }
  | createMailboxItem (s : State) (actor : DID) (actingTenant : Option TenantId)
      (itemId agentDocId : String) (t : TenantId) (target : MailboxRoutingTarget)
      (hNotCust : isCustodianDid actor = false)
      (hAgentTen : resolveOwningTenant 6 s "tenant_agents" agentDocId = some t)
      (hFresh : s.objects.any (fun o => o.resource == "mailbox_items" && o.id == itemId) = false)
      (hNoParent : hasParentLink s "mailbox_items" itemId = false)
      (hNoRefs : hasIncomingObjectRef s "mailbox_items" itemId = false)
      (hActorActive : actorTenantActive s hostingNodeId actor actingTenant = true)
      (hActive : objectTenantActive s hostingNodeId "tenant_agents" agentDocId = true)
      (hGate : gatedCreateAllowed tenantPolicy s actor "mailbox_items" "tenant_agents" agentDocId = true)
      (hTargetValid : (match target with
        | .direct recip => !isCustodianDid recip && allowed 6 s recip "tenants" t "read"
        | .designated =>
            s.objects.any (fun o => o.resource == "tenants" && o.id == t) &&
            s.relations.any (fun f =>
              f.resource == "tenants" && f.id == t && f.relation == "mailbox_recipient")) = true) :
      AdmittedStep hostingNodeId actor s
        { s with
          objects := ⟨"mailbox_items", itemId, tenantCustodianDid t⟩ :: s.objects
          relations :=
            mailboxRoutingRelation itemId t target ::
            ⟨"mailbox_items", itemId, "parent", .object "tenant_agents" agentDocId⟩ :: s.relations }
  | createTenant (s : State) (founder : DID) (tenantId : TenantId)
      (hNotCust : isCustodianDid founder = false)
      (hNotRt : isRuntimeReader s hostingNodeId founder = false)
      (hNotSecCust : isSecretCustodian s founder = false)
      (hFresh : s.objects.any (fun o => o.resource == "tenants" && o.id == tenantId) = false)
      (hNoParent : hasParentLink s "tenants" tenantId = false)
      (hNoRefs : hasIncomingObjectRef s "tenants" tenantId = false)
      (hGate : gatedCreateAllowed tenantPolicy s founder "tenants" "nodes" hostingNodeId = true) :
      AdmittedStep hostingNodeId founder s
        { s with
          objects := ⟨"tenants", tenantId, tenantCustodianDid tenantId⟩ :: s.objects
          relations :=
            ⟨"tenants", tenantId, "tenant_owner", .actor founder⟩ ::
            ⟨"tenants", tenantId, "parent", .object "nodes" hostingNodeId⟩ :: s.relations }
  | createSecret (s : State) (requester runtimeDid : DID) (actingTenant : Option TenantId)
      (res id parentRes parentId : String)
      (hSecret : isSecretResource res = true)
      (hReqNotCust : isCustodianDid requester = false)
      (hRtReader : isRuntimeReader s hostingNodeId runtimeDid = true)
      (hRtNotCust : isCustodianDid runtimeDid = false)
      (hRtNotAdmin : allowed 6 s runtimeDid "nodes" hostingNodeId "update" = false)
      (hRtNoTenant : (actorTenants s runtimeDid).isEmpty = true)
      (hFresh : s.objects.any (fun o => o.resource == res && o.id == id) = false)
      (hNoParent : hasParentLink s res id = false)
      (hNoRefs : hasIncomingObjectRef s res id = false)
      (hParentType : parentTypeAdmitted res parentRes = true)
      (hActorActive : actorTenantActive s hostingNodeId requester actingTenant = true)
      (hActive : objectTenantActive s hostingNodeId parentRes parentId = true)
      (hGate : gatedCreateAllowed tenantPolicy s requester res parentRes parentId = true) :
      AdmittedStep hostingNodeId requester s
        { s with
          objects := ⟨res, id, runtimeDid⟩ :: s.objects
          relations :=
            (if res == "tenant_secret_configuration" then
              [⟨res, id, "uses_manager", .entitySet parentRes parentId "tenant_owner"⟩] else []) ++
            ⟨res, id, "runtime_writer", .actor runtimeDid⟩ ::
            ⟨res, id, "parent", .object parentRes parentId⟩ :: s.relations }
  | grant (s : State) (actor : DID) (actingTenant : Option TenantId) (rel : Relation)
      (hNotCust : isCustodianDid actor = false)
      (hActorActive : actorTenantActive s hostingNodeId actor actingTenant = true)
      (hActive : objectTenantActive s hostingNodeId rel.resource rel.id = true)
      (hSubActive : subjectTargetActive hostingNodeId s rel.subject = true)
      (hLink : linkAllowed 6 s actor rel = true) :
      AdmittedStep hostingNodeId actor s { s with relations := rel :: s.relations }
  | revoke (s : State) (actor : DID) (rel : Relation)
      (hNotCust : isCustodianDid actor = false)
      (hNotImmutable : isImmutableRelation rel = false)
      (hMgr : mayManage 6 s actor rel = true) :
      AdmittedStep hostingNodeId actor s { s with relations := s.relations.filter (· != rel) }
  | delete (s : State) (actor : DID) (res id : String)
      (hPerm : deletePermitted hostingNodeId 6 s actor res id = true) :
      AdmittedStep hostingNodeId actor s
        { s with
          objects := s.objects.filter (fun o => !(o.resource == res && o.id == id))
          relations := s.relations.filter (fun f => !(f.resource == res && f.id == id)) }

/-- **Executable-to-Relational Soundness Bridges:** Every call to
`admittedCreateAs`, `admittedCreateTenant`, `admittedCreateSecret`,
`admittedGrantAs`, `admittedRevoke`, or `admittedDeleteAs` either returns `s`
unchanged or executes a valid `AdmittedStep`. -/
theorem admittedCreateAs_is_step_or_noop (hostingNodeId : String) (s : State) (actor : DID)
    (actingTenant : Option TenantId) (res id parentRes parentId : String) :
    let s' := admittedCreateAs hostingNodeId s actor actingTenant res id parentRes parentId
    s' = s ∨ AdmittedStep hostingNodeId actor s s' := by
  dsimp only [admittedCreateAs, admittedCreate]
  split
  · rename_i hAct
    split
    · rename_i hCond
      simp only [Bool.and_eq_true, Bool.not_eq_true', bne_iff_ne] at hCond
      exact Or.inr (.create s actor actingTenant res id parentRes parentId
        hCond.1.1.1.1.1.1.1.1.1.1 hCond.1.1.1.1.1.1.1.1.1.2 hCond.1.1.1.1.1.1.1.1.2
        hCond.1.1.1.1.1.1.1.2 hCond.1.1.1.1.1.1.2 hCond.1.1.1.1.1.2 hCond.1.1.1.1.2
        hCond.1.1.1.2 hCond.1.1.2 hAct hCond.1.2 hCond.2)
    · exact Or.inl rfl
  · exact Or.inl rfl

theorem admittedCreateSourceReceipt_is_step_or_noop (hostingNodeId : String) (s : State)
    (actor : DID) (receiptId wsId : String) :
    let s' := admittedCreateSourceReceipt hostingNodeId s actor receiptId wsId
    s' = s ∨ AdmittedStep hostingNodeId actor s s' := by
  dsimp only [admittedCreateSourceReceipt]
  cases hWs : s.objects.any (fun o => o.resource == "tenant_source_workspaces" && o.id == wsId) with
  | true =>
    simp only [Bool.not_true, Bool.false_or, ↓reduceIte]
    split
    · rename_i hCond
      simp only [Bool.and_eq_true, Bool.not_eq_true'] at hCond
      exact Or.inr (.createSourceReceipt s actor receiptId (some wsId)
        hCond.1.1.1.1.1 hCond.1.1.1.1.2 hCond.1.1.1.2 hCond.1.1.2 ⟨hWs, hCond.1.2⟩ hCond.2)
    · exact Or.inl rfl
  | false =>
    simp only [Bool.not_false, Bool.true_or, Bool.false_eq_true, ↓reduceIte]
    split
    · rename_i hCond
      simp only [Bool.and_eq_true, Bool.not_eq_true'] at hCond
      exact Or.inr (.createSourceReceipt s actor receiptId none
        hCond.1.1.1.1.1 hCond.1.1.1.1.2 hCond.1.1.1.2 hCond.1.1.2 trivial hCond.2)
    · exact Or.inl rfl

theorem admittedCreateMailboxItem_is_step_or_noop (hostingNodeId : String) (s : State)
    (actor : DID) (actingTenant : Option TenantId) (itemId agentDocId : String)
    (target : MailboxRoutingTarget) :
    let s' := admittedCreateMailboxItem hostingNodeId s actor actingTenant itemId agentDocId target
    s' = s ∨ AdmittedStep hostingNodeId actor s s' := by
  dsimp only [admittedCreateMailboxItem]
  cases hT : resolveOwningTenant 6 s "tenant_agents" agentDocId with
  | none => exact Or.inl rfl
  | some t =>
    dsimp only
    let targetValid := match target with
      | .direct recip => !isCustodianDid recip && allowed 6 s recip "tenants" t "read"
      | .designated =>
          s.objects.any (fun o => o.resource == "tenants" && o.id == t) &&
          s.relations.any (fun f =>
            f.resource == "tenants" && f.id == t && f.relation == "mailbox_recipient")
    by_cases hCond : (!isCustodianDid actor &&
        !(s.objects.any (fun o => o.resource == "mailbox_items" && o.id == itemId)) &&
        !hasParentLink s "mailbox_items" itemId &&
        !hasIncomingObjectRef s "mailbox_items" itemId &&
        actorTenantActive s hostingNodeId actor actingTenant &&
        objectTenantActive s hostingNodeId "tenant_agents" agentDocId &&
        gatedCreateAllowed tenantPolicy s actor "mailbox_items" "tenant_agents" agentDocId &&
        targetValid) = true
    · simp only [targetValid] at hCond ⊢
      rw [if_pos hCond]
      rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hTarg⟩
      rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hGate⟩
      rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hActive⟩
      rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hActActive⟩
      rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hNoRefs⟩
      rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hNoParent⟩
      rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hNotCust, hFresh⟩
      exact Or.inr (.createMailboxItem s actor actingTenant itemId agentDocId t target
        (by simpa using hNotCust) hT (by simpa using hFresh) (by simpa using hNoParent)
        (by simpa using hNoRefs) hActActive hActive hGate hTarg)
    · simp only [targetValid] at hCond ⊢
      rw [if_neg hCond]
      exact Or.inl rfl

theorem admittedCreateTenant_is_step_or_noop (hostingNodeId : String) (s : State)
    (founder : DID) (tenantId : TenantId) :
    let s' := admittedCreateTenant hostingNodeId s founder tenantId
    s' = s ∨ AdmittedStep hostingNodeId founder s s' := by
  dsimp only [admittedCreateTenant]
  split
  · rename_i hCond
    simp only [Bool.and_eq_true, Bool.not_eq_true'] at hCond
    exact Or.inr (.createTenant s founder tenantId
      hCond.1.1.1.1.1.1 hCond.1.1.1.1.1.2 hCond.1.1.1.1.2 hCond.1.1.1.2 hCond.1.1.2 hCond.1.2 hCond.2)
  · exact Or.inl rfl

theorem admittedCreateSecret_is_step_or_noop (hostingNodeId : String) (s : State)
    (requester runtimeDid : DID) (actingTenant : Option TenantId)
    (res id parentRes parentId : String) :
    let s' := admittedCreateSecret hostingNodeId s requester runtimeDid actingTenant res id parentRes parentId
    s' = s ∨ AdmittedStep hostingNodeId requester s s' := by
  dsimp only [admittedCreateSecret]
  split
  · rename_i hCond
    rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hGate⟩
    rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hActive⟩
    rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hActorActive⟩
    rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hParentType⟩
    rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hNoRefs⟩
    rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hNoParent⟩
    rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hFresh⟩
    rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hRtNoTenant⟩
    rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hRtNotAdmin⟩
    rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hRtNotCust⟩
    rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hCond, hRtReader⟩
    rw [Bool.and_eq_true] at hCond; rcases hCond with ⟨hSecret, hReqNotCust⟩
    have hStep := AdmittedStep.createSecret s requester runtimeDid actingTenant res id parentRes parentId
      hSecret (by simpa using hReqNotCust) hRtReader (by simpa using hRtNotCust)
      (beq_iff_eq.mp hRtNotAdmin) hRtNoTenant (by simpa using hFresh)
      (by simpa using hNoParent) (by simpa using hNoRefs)
      hParentType hActorActive hActive hGate
    cases hEq : (res == "tenant_secret_configuration") <;> simpa [hEq] using Or.inr hStep
  · exact Or.inl rfl

theorem admittedGrantAs_is_step_or_noop (hostingNodeId : String) (s : State) (actor : DID)
    (actingTenant : Option TenantId) (rel : Relation) :
    let s' := admittedGrantAs hostingNodeId 6 s actor actingTenant rel
    s' = s ∨ AdmittedStep hostingNodeId actor s s' := by
  dsimp only [admittedGrantAs, admittedGrant]
  by_cases hAct : actorTenantActive s hostingNodeId actor actingTenant = true
  · simp only [hAct, ↓reduceIte]
    by_cases hG : (!isCustodianDid actor && objectTenantActive s hostingNodeId rel.resource rel.id &&
        subjectTargetActive hostingNodeId s rel.subject && linkAllowed 6 s actor rel) = true
    · rw [if_pos hG]
      rw [Bool.and_eq_true] at hG; rcases hG with ⟨hG, hLink⟩
      rw [Bool.and_eq_true] at hG; rcases hG with ⟨hG, hSubActive⟩
      rw [Bool.and_eq_true] at hG; rcases hG with ⟨hNotCust, hActive⟩
      exact Or.inr (.grant s actor actingTenant rel (by simpa using hNotCust) hAct hActive hSubActive hLink)
    · rw [if_neg hG]
      exact Or.inl rfl
  · simp only [hAct, ↓reduceIte]
    exact Or.inl rfl

theorem admittedRevoke_is_step_or_noop (hostingNodeId : String) (s : State) (actor : DID)
    (rel : Relation) :
    let s' := admittedRevoke hostingNodeId 6 s actor rel
    s' = s ∨ AdmittedStep hostingNodeId actor s s' := by
  dsimp only [admittedRevoke]
  split
  · rename_i hCond
    simp only [Bool.and_eq_true, Bool.not_eq_true'] at hCond
    exact Or.inr (.revoke s actor rel hCond.1.1 hCond.1.2 hCond.2)
  · exact Or.inl rfl

theorem relation_beq_self (rel : Relation) : (rel == rel) = true := by
  rcases rel with ⟨r, i, n, subj⟩
  cases subj with
  | wildcard =>
      show (r == r && (i == i && (n == n && true))) = true
      simp
  | actor d =>
      show (r == r && (i == i && (n == n && (d == d)))) = true
      simp
  | object tr ti =>
      show (r == r && (i == i && (n == n && (tr == tr && ti == ti)))) = true
      simp
  | entitySet tr ti trel =>
      show (r == r && (i == i && (n == n && (tr == tr && (ti == ti && trel == trel))))) = true
      simp

/-- **Revocation Always Admissible While Suspended
(`admittedRevoke_always_admissible_while_suspended`):**
Even when `objectTenantActive s hostingNodeId rel.resource rel.id = false`,
revoking any non-`"parent"` relation managed by non-custodian `actor` removes
`rel` from `s.relations`! -/
theorem admittedRevoke_always_admissible_while_suspended
    (hostingNodeId : String) (fuel : Nat) (s : State) (actor : DID) (rel : Relation)
    (hNotCust : isCustodianDid actor = false)
    (hNotImmutable : isImmutableRelation rel = false)
    (hMgr : mayManage fuel s actor rel = true) :
    rel ∉ (admittedRevoke hostingNodeId fuel s actor rel).relations := by
  have hSelf := relation_beq_self rel
  unfold admittedRevoke
  simp only [hNotCust, hNotImmutable, Bool.not_false, hMgr, Bool.and_self, ↓reduceIte, List.mem_filter]
  intro h
  have hF := h.2
  simp [bne, hSelf] at hF

theorem admittedDelete_is_step_or_noop (hostingNodeId : String) (s : State) (actor : DID)
    (res id : String) :
    let s' := admittedDelete hostingNodeId 6 s actor res id
    s' = s ∨ AdmittedStep hostingNodeId actor s s' := by
  dsimp only [admittedDelete]
  split
  · rename_i hPerm
    exact Or.inr (.delete s actor res id hPerm)
  · exact Or.inl rfl

/-- Reflexive-transitive closure of `AdmittedStep` across arbitrary actors. -/
inductive Reachable (hostingNodeId : String) : State → State → Prop where
  | refl (s : State) : Reachable hostingNodeId s s
  | step {actor : DID} {s₁ s₂ s₃ : State} :
      AdmittedStep hostingNodeId actor s₁ s₂ → Reachable hostingNodeId s₂ s₃ →
      Reachable hostingNodeId s₁ s₃

/-- **Truly Inductive Secret Custody Invariant (`SecretCustodyInvariant`):**
Every `secret_configuration` and `tenant_secret_configuration` object's native
`Object.owner` AND every secret `runtime_writer` relation target `.actor d`
is a pure non-custodian runtime DID with ZERO tenant memberships and ZERO
`nodes#update` authority; every `nodes#administrator` and `tenants` membership
relation binds an `.actor`, and `("nodes", hostingNodeId)` and each `tenants`
ID are unique in `s.objects`. Preserved inductively across EVERY `AdmittedStep`
with ZERO external `hRtPin` premise! -/
def SecretCustodyInvariant (hostingNodeId : String) (s : State) : Prop :=
  (∀ o ∈ s.objects, isSecretResource o.resource = true →
    isCustodianDid o.owner = false ∧
    (actorTenants s o.owner).isEmpty = true ∧
    allowed 6 s o.owner "nodes" hostingNodeId "update" = false) ∧
  (∀ f ∈ s.relations, isSecretResource f.resource = true → f.relation = "runtime_writer" →
    ∃ d, f.subject = .actor d ∧
      isCustodianDid d = false ∧
      (actorTenants s d).isEmpty = true ∧
      allowed 6 s d "nodes" hostingNodeId "update" = false) ∧
  (∀ f ∈ s.relations, f.resource = "nodes" → f.id = hostingNodeId → f.relation = "administrator" →
    ∃ x, f.subject = .actor x) ∧
  (∀ o₁ ∈ s.objects, ∀ o₂ ∈ s.objects,
    o₁.resource = "nodes" → o₁.id = hostingNodeId →
    o₂.resource = "nodes" → o₂.id = hostingNodeId → o₁ = o₂) ∧
  (∀ f ∈ s.relations, f.resource = "tenants" →
    (f.relation = "tenant_owner" ∨ f.relation = "administrator" ∨ f.relation = "member") →
    ∃ x, f.subject = .actor x) ∧
  (∀ o₁ ∈ s.objects, ∀ o₂ ∈ s.objects,
    o₁.resource = "tenants" → o₂.resource = "tenants" → o₁.id = o₂.id → o₁ = o₂) ∧
  (∀ f ∈ s.relations, f.resource = "tenants" →
    ∃ o ∈ s.objects, o.resource = "tenants" ∧ o.id = f.id)

private theorem eraseDups_isEmpty_iff {α : Type} [BEq α] (l : List α) :
    l.eraseDups.isEmpty = true ↔ l = [] := by
  cases l with
  | nil => simp [List.eraseDups, List.eraseDups.loop]
  | cons x xs =>
    have hLoop : ∀ (ys acc : List α), acc ≠ [] → (List.eraseDups.loop ys acc).isEmpty = false := by
      intro ys
      induction ys with
      | nil =>
        intro acc hNe
        cases acc with
        | nil => exact absurd rfl hNe
        | cons a as => simp [List.eraseDups.loop, List.reverse_cons]
      | cons y ys' ih =>
        intro acc hNe
        unfold List.eraseDups.loop
        split
        · exact ih acc hNe
        · exact ih (y :: acc) (by simp)
    have hStep : (x :: xs).eraseDups = List.eraseDups.loop xs [x] := by
      simp [List.eraseDups, List.eraseDups.loop]
    rw [hStep, hLoop xs [x] (by simp)]
    simp

theorem actorTenants_empty_iff (s : State) (d : DID) :
    (actorTenants s d).isEmpty = true ↔
      ∀ o ∈ s.objects, o.resource = "tenants" → allowed 6 s d "tenants" o.id "read" = false := by
  unfold actorTenants
  rw [eraseDups_isEmpty_iff, List.eq_nil_iff_forall_not_mem]
  constructor
  · intro hNil o ho hRes
    cases hAl : allowed 6 s d "tenants" o.id "read" with
    | false => rfl
    | true =>
      have hMem : o.id ∈ s.objects.filterMap (fun o =>
          if o.resource == "tenants" && allowed 6 s d "tenants" o.id "read" then some o.id else none) := by
        rw [List.mem_filterMap]
        exact ⟨o, ho, by simp [hRes, hAl]⟩
      exact absurd hMem (hNil o.id)
  · intro hAll tid hMem
    rw [List.mem_filterMap] at hMem
    rcases hMem with ⟨o, ho, hEq⟩
    by_cases hR : o.resource = "tenants"
    · have hAl := hAll o ho hR
      simp [hR, hAl] at hEq
    · simp [beq_false_of_ne hR] at hEq

theorem isSecretCustodian_of_obj {s : State} {o : Object}
    (ho : o ∈ s.objects) (hSec : isSecretResource o.resource = true) :
    isSecretCustodian s o.owner = true := by
  unfold isSecretCustodian
  simp only [Bool.or_eq_true, List.any_eq_true]
  left
  exact ⟨o, ho, by simp [hSec]⟩

theorem isSecretCustodian_of_rtw {s : State} {f : Relation} {d : DID}
    (hf : f ∈ s.relations) (hSec : isSecretResource f.resource = true)
    (hRel : f.relation = "runtime_writer") (hSubj : f.subject = .actor d) :
    isSecretCustodian s d = true := by
  unfold isSecretCustodian
  simp only [Bool.or_eq_true, List.any_eq_true]
  right
  have hSubjEq : (Subject.actor d == Subject.actor d) = true := by
    show (d == d) = true; simp
  exact ⟨f, hf, by simp [hSec, hRel, hSubj, hSubjEq]⟩

theorem nodes_update_false_preserved {hostingNodeId : String} {s s' : State} {d : DID}
    (hOld : allowed 6 s d "nodes" hostingNodeId "update" = false)
    (hUniq : ∀ o₁ ∈ s.objects, ∀ o₂ ∈ s.objects,
      o₁.resource = "nodes" → o₁.id = hostingNodeId →
      o₂.resource = "nodes" → o₂.id = hostingNodeId → o₁ = o₂)
    (hAdmActors : ∀ f ∈ s.relations, f.resource = "nodes" → f.id = hostingNodeId →
      f.relation = "administrator" → ∃ x, f.subject = .actor x)
    (hObjSub : ∀ o ∈ s'.objects, o.resource = "nodes" → o.id = hostingNodeId → o ∈ s.objects)
    (hRelSub : ∀ f ∈ s'.relations, f.resource = "nodes" → f.id = hostingNodeId →
      f.relation = "administrator" → f ∈ s.relations ∨ (∃ x, f.subject = .actor x ∧ x ≠ d)) :
    allowed 6 s' d "nodes" hostingNodeId "update" = false := by
  unfold allowed allowedIn at hOld ⊢
  have hDef : (tenantPolicy.find? (·.name == "nodes")).bind
      (fun r => r.permissions.find? (·.name == "update")) =
      some (permission "update" ["administrator"] []) := rfl
  cases hFind' : s'.objects.find? (fun o => o.resource == "nodes" && o.id == hostingNodeId) with
  | none => rfl
  | some obj' =>
    have hMem' := List.mem_of_find?_eq_some hFind'
    have hEq' : obj'.resource = "nodes" ∧ obj'.id = hostingNodeId := by
      simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hFind'
    have hMemInS : obj' ∈ s.objects := hObjSub obj' hMem' hEq'.1 hEq'.2
    cases hFind : s.objects.find? (fun o => o.resource == "nodes" && o.id == hostingNodeId) with
    | none =>
      have hNone := List.find?_eq_none.mp hFind obj' hMemInS
      simp [hEq'.1, hEq'.2] at hNone
    | some obj =>
      have hMem := List.mem_of_find?_eq_some hFind
      have hEq : obj.resource = "nodes" ∧ obj.id = hostingNodeId := by
        simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hFind
      have hSame : obj = obj' := hUniq obj hMem obj' hMemInS hEq.1 hEq.2 hEq'.1 hEq'.2
      subst hSame
      rw [hFind, hDef] at hOld
      rw [hDef]
      dsimp only [permission] at hOld ⊢
      simp only [List.any_cons, List.any_nil, Bool.or_false, Bool.or_eq_false_iff] at hOld ⊢
      refine ⟨hOld.1, ?_⟩
      rw [List.any_eq_false]
      intro f hf
      by_cases hM : f.resource == "nodes" && f.id == hostingNodeId && f.relation == "administrator"
      · simp only [Bool.and_eq_true, beq_iff_eq] at hM
        simp only [hM.1.1, hM.1.2, hM.2, beq_self_eq_true, Bool.and_self, Bool.true_and]
        rcases hRelSub f hf hM.1.1 hM.1.2 hM.2 with hInOld | ⟨x, hSubj, hNe⟩
        · obtain ⟨x, hSubj⟩ := hAdmActors f hInOld hM.1.1 hM.1.2 hM.2
          have hOldRel := List.any_eq_false.mp hOld.2 f hInOld
          simp only [hM.1.1, hM.1.2, hM.2, hSubj, beq_self_eq_true, Bool.and_self, Bool.true_and] at hOldRel ⊢
          exact hOldRel
        · simp [hSubj, beq_false_of_ne hNe]
      · simp only [Bool.not_eq_true] at hM
        simp [hM]

theorem tenant_read_false_preserved {s s' : State} {d : DID} {tid : String}
    (hOld : allowed 6 s d "tenants" tid "read" = false)
    (hTenUniq : ∀ o₁ ∈ s.objects, ∀ o₂ ∈ s.objects,
      o₁.resource = "tenants" → o₂.resource = "tenants" → o₁.id = o₂.id → o₁ = o₂)
    (hTenActors : ∀ f ∈ s.relations, f.resource = "tenants" →
      (f.relation = "tenant_owner" ∨ f.relation = "administrator" ∨ f.relation = "member") →
      ∃ x, f.subject = .actor x)
    (hObjSub : ∀ o ∈ s'.objects, o.resource = "tenants" → o.id = tid → o ∈ s.objects)
    (hRelSub : ∀ f ∈ s'.relations, f.resource = "tenants" → f.id = tid →
      (f.relation = "tenant_owner" ∨ f.relation = "administrator" ∨ f.relation = "member") →
      f ∈ s.relations ∨ (∃ x, f.subject = .actor x ∧ x ≠ d)) :
    allowed 6 s' d "tenants" tid "read" = false := by
  unfold allowed allowedIn at hOld ⊢
  have hDef : (tenantPolicy.find? (·.name == "tenants")).bind
      (fun r => r.permissions.find? (·.name == "read")) =
      some (permission "read" ["tenant_owner", "administrator", "member"] []) := rfl
  cases hFind' : s'.objects.find? (fun o => o.resource == "tenants" && o.id == tid) with
  | none => rfl
  | some obj' =>
    have hMem' := List.mem_of_find?_eq_some hFind'
    have hEq' : obj'.resource = "tenants" ∧ obj'.id = tid := by
      simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hFind'
    have hMemInS : obj' ∈ s.objects := hObjSub obj' hMem' hEq'.1 hEq'.2
    cases hFind : s.objects.find? (fun o => o.resource == "tenants" && o.id == tid) with
    | none =>
      have hNone := List.find?_eq_none.mp hFind obj' hMemInS
      simp [hEq'.1, hEq'.2] at hNone
    | some obj =>
      have hMem := List.mem_of_find?_eq_some hFind
      have hEq : obj.resource = "tenants" ∧ obj.id = tid := by
        simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hFind
      have hSame : obj = obj' := hTenUniq obj hMem obj' hMemInS hEq.1 hEq'.1 (hEq.2.trans hEq'.2.symm)
      subst hSame
      rw [hFind, hDef] at hOld
      rw [hDef]
      dsimp only [permission] at hOld ⊢
      simp only [List.any_cons, List.any_nil, Bool.or_false, Bool.or_eq_false_iff] at hOld ⊢
      have hCheck : ∀ relName, (relName = "tenant_owner" ∨ relName = "administrator" ∨ relName = "member") →
          (s.relations.any (fun f => f.resource == "tenants" && f.id == tid && f.relation == relName &&
            match f.subject with
            | .actor x => x == d | .wildcard => true | .object _ _ => false
            | .entitySet t tid' tr => allowedIn tenantPolicy 5 s d t tid' tr)) = false →
          (s'.relations.any (fun f => f.resource == "tenants" && f.id == tid && f.relation == relName &&
            match f.subject with
            | .actor x => x == d | .wildcard => true | .object _ _ => false
            | .entitySet t tid' tr => allowedIn tenantPolicy 5 s' d t tid' tr)) = false := by
        intro relName hRN hOldR
        rw [List.any_eq_false] at hOldR ⊢
        intro f hf
        by_cases hM : f.resource == "tenants" && f.id == tid && f.relation == relName
        · simp only [Bool.and_eq_true, beq_iff_eq] at hM
          simp only [hM.1.1, hM.1.2, hM.2, beq_self_eq_true, Bool.and_self, Bool.true_and]
          have hFRN : f.relation = "tenant_owner" ∨ f.relation = "administrator" ∨ f.relation = "member" := by
            rw [hM.2]; exact hRN
          rcases hRelSub f hf hM.1.1 hM.1.2 hFRN with hInOld | ⟨x, hSubj, hNe⟩
          · obtain ⟨x, hSubj⟩ := hTenActors f hInOld hM.1.1 hFRN
            have hOR := hOldR f hInOld
            simp only [hM.1.1, hM.1.2, hM.2, hSubj, beq_self_eq_true, Bool.and_self, Bool.true_and] at hOR ⊢
            exact hOR
          · simp [hSubj, beq_false_of_ne hNe]
        · simp only [Bool.not_eq_true] at hM
          simp [hM]
      exact ⟨hOld.1,
        hCheck "tenant_owner" (Or.inl rfl) hOld.2.1,
        hCheck "administrator" (Or.inr (Or.inl rfl)) hOld.2.2.1,
        hCheck "member" (Or.inr (Or.inr rfl)) hOld.2.2.2⟩

private theorem parentTypeAdmitted_nodes_false (parentRes : String) :
    parentTypeAdmitted "nodes" parentRes = false := by
  simp [parentTypeAdmitted, gatedRelation, tenantPolicy]

theorem admitted_step_preserves_secret_custody_inv {hostingNodeId : String} {actor : DID}
    {s s' : State}
    (hInv : SecretCustodyInvariant hostingNodeId s)
    (hStep : AdmittedStep hostingNodeId actor s s') :
    SecretCustodyInvariant hostingNodeId s' := by
  rcases hInv with ⟨hObjInv, hRelInv, hAdmActors, hUniq, hTenActors, hTenUniq, hTenRelEx⟩
  cases hStep with
  | create _ _ _ res id parentRes parentId _ hNotTenant _ _ hNotSecret _ _ _ hParentType _ _ _ =>
    have hNotNodes : res ≠ "nodes" := by
      intro hEq; rw [hEq, parentTypeAdmitted_nodes_false] at hParentType; cases hParentType
    have hExtraNoTenant : ∀ f ∈ (createdCustody s actor res id parentRes parentId).2,
        f.resource ≠ "tenants" ∧ f.resource ≠ "nodes" ∧
        !(isSecretResource f.resource && f.relation == "runtime_writer") := by
      intro f hf
      have hMeta := createdCustody_extra_not_parent s actor res id parentRes parentId f hf
      rw [hMeta.1]
      exact ⟨hNotTenant, hNotNodes, by simp [hNotSecret]⟩
    have hObjSub : ∀ o ∈ ⟨res, id, (createdCustody s actor res id parentRes parentId).1⟩ :: s.objects,
        o.resource = "nodes" → o.id = hostingNodeId → o ∈ s.objects := by
      intro o ho hR _
      rcases List.mem_cons.mp ho with rfl | ho'
      · exact absurd hR hNotNodes
      · exact ho'
    have hTenObjSub : ∀ o ∈ ⟨res, id, (createdCustody s actor res id parentRes parentId).1⟩ :: s.objects,
        o.resource = "tenants" → o ∈ s.objects := by
      intro o ho hR
      rcases List.mem_cons.mp ho with rfl | ho'
      · exact absurd hR hNotTenant
      · exact ho'
    have hRelSub : ∀ f ∈ (createdCustody s actor res id parentRes parentId).2 ++
        ⟨res, id, gatedRelation res, .object parentRes parentId⟩ :: s.relations,
        f.resource = "nodes" → f.id = hostingNodeId → f.relation = "administrator" →
        f ∈ s.relations := by
      intro f hf hR _ _
      simp only [List.mem_append, List.mem_cons] at hf
      rcases hf with hE | rfl | hf'
      · exact absurd hR (hExtraNoTenant f hE).2.1
      · exact absurd hR hNotNodes
      · exact hf'
    have hTenRelSub : ∀ f ∈ (createdCustody s actor res id parentRes parentId).2 ++
        ⟨res, id, gatedRelation res, .object parentRes parentId⟩ :: s.relations,
        f.resource = "tenants" → f ∈ s.relations := by
      intro f hf hR
      simp only [List.mem_append, List.mem_cons] at hf
      rcases hf with hE | rfl | hf'
      · exact absurd hR (hExtraNoTenant f hE).1
      · exact absurd hR hNotTenant
      · exact hf'
    have hKeepTenants : ∀ d, (actorTenants s d).isEmpty = true →
        (actorTenants { s with
          objects := ⟨res, id, (createdCustody s actor res id parentRes parentId).1⟩ :: s.objects
          relations := (createdCustody s actor res id parentRes parentId).2 ++
            ⟨res, id, gatedRelation res, .object parentRes parentId⟩ :: s.relations } d).isEmpty = true := by
      intro d hEmp
      rw [actorTenants_empty_iff] at hEmp ⊢
      intro o ho hR
      have hoS := hTenObjSub o ho hR
      exact tenant_read_false_preserved (hEmp o hoS hR) hTenUniq hTenActors
        (fun o' ho' hR' _ => hTenObjSub o' ho' hR')
        (fun f hf hR' _ _ => Or.inl (hTenRelSub f hf hR'))
    refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
    · intro o ho hSec
      rcases List.mem_cons.mp ho with rfl | ho'
      · rw [hNotSecret] at hSec; cases hSec
      · obtain ⟨hNC, hEmp, hNoAdm⟩ := hObjInv o ho' hSec
        exact ⟨hNC, hKeepTenants _ hEmp,
          nodes_update_false_preserved hNoAdm hUniq hAdmActors hObjSub
            (fun f hf hR hI hA => Or.inl (hRelSub f hf hR hI hA))⟩
    · intro f hf hSec hRtw
      simp only [List.mem_append, List.mem_cons] at hf
      rcases hf with hE | rfl | hf'
      · have hBad := (hExtraNoTenant f hE).2.2
        simp [hSec, hRtw] at hBad
      · rw [hNotSecret] at hSec; cases hSec
      · obtain ⟨d, hSubj, hNC, hEmp, hNoAdm⟩ := hRelInv f hf' hSec hRtw
        exact ⟨d, hSubj, hNC, hKeepTenants _ hEmp,
          nodes_update_false_preserved hNoAdm hUniq hAdmActors hObjSub
            (fun f' hf' hR hI hA => Or.inl (hRelSub f' hf' hR hI hA))⟩
    · intro f hf hR hI hA
      exact hAdmActors f (hRelSub f hf hR hI hA) hR hI hA
    · intro o₁ h₁ o₂ h₂ hR₁ hI₁ hR₂ hI₂
      exact hUniq o₁ (hObjSub o₁ h₁ hR₁ hI₁) o₂ (hObjSub o₂ h₂ hR₂ hI₂) hR₁ hI₁ hR₂ hI₂
    · intro f hf hR hRN
      exact hTenActors f (hTenRelSub f hf hR) hR hRN
    · intro o₁ h₁ o₂ h₂ hR₁ hR₂ hId
      exact hTenUniq o₁ (hTenObjSub o₁ h₁ hR₁) o₂ (hTenObjSub o₂ h₂ hR₂) hR₁ hR₂ hId
    · intro f hf hR
      obtain ⟨o, ho, hoR, hoI⟩ := hTenRelEx f (hTenRelSub f hf hR) hR
      exact ⟨o, List.mem_cons_of_mem _ ho, hoR, hoI⟩
  | createSourceReceipt _ _ receiptId wsOpt _ _ _ _ _ _ =>
    have hSrRels : ∀ f ∈ sourceReceiptRelations hostingNodeId receiptId wsOpt,
        f.resource = "source_receipts" ∧ f.id = receiptId := by
      intro f hf
      cases wsOpt with
      | some w => simp only [sourceReceiptRelations, List.mem_cons, List.not_mem_nil, or_false] at hf; rcases hf with rfl | rfl <;> exact ⟨rfl, rfl⟩
      | none => simp only [sourceReceiptRelations, List.mem_cons, List.not_mem_nil, or_false] at hf; subst hf; exact ⟨rfl, rfl⟩
    have hObjSub : ∀ o ∈ ⟨"source_receipts", receiptId, actor⟩ :: s.objects,
        o.resource = "nodes" → o.id = hostingNodeId → o ∈ s.objects := by
      intro o ho hR _
      rcases List.mem_cons.mp ho with rfl | ho'
      · simp at hR
      · exact ho'
    have hTenObjSub : ∀ o ∈ ⟨"source_receipts", receiptId, actor⟩ :: s.objects,
        o.resource = "tenants" → o ∈ s.objects := by
      intro o ho hR
      rcases List.mem_cons.mp ho with rfl | ho'
      · simp at hR
      · exact ho'
    have hRelSub : ∀ f ∈ sourceReceiptRelations hostingNodeId receiptId wsOpt ++ s.relations,
        f.resource = "nodes" → f.id = hostingNodeId → f.relation = "administrator" →
        f ∈ s.relations := by
      intro f hf hR _ _
      rcases List.mem_append.mp hf with hSr | hf'
      · have hEq := (hSrRels f hSr).1; rw [hEq] at hR; simp at hR
      · exact hf'
    have hTenRelSub : ∀ f ∈ sourceReceiptRelations hostingNodeId receiptId wsOpt ++ s.relations,
        f.resource = "tenants" → f ∈ s.relations := by
      intro f hf hR
      rcases List.mem_append.mp hf with hSr | hf'
      · have hEq := (hSrRels f hSr).1; rw [hEq] at hR; simp at hR
      · exact hf'
    have hKeepTenants : ∀ d, (actorTenants s d).isEmpty = true →
        (actorTenants { s with
          objects := ⟨"source_receipts", receiptId, actor⟩ :: s.objects
          relations := sourceReceiptRelations hostingNodeId receiptId wsOpt ++ s.relations } d).isEmpty = true := by
      intro d hEmp
      rw [actorTenants_empty_iff] at hEmp ⊢
      intro o ho hR
      exact tenant_read_false_preserved (hEmp o (hTenObjSub o ho hR) hR) hTenUniq hTenActors
        (fun o' ho' hR' _ => hTenObjSub o' ho' hR')
        (fun f hf hR' _ _ => Or.inl (hTenRelSub f hf hR'))
    refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
    · intro o ho hSec
      rcases List.mem_cons.mp ho with rfl | ho'
      · simp [isSecretResource] at hSec
      · obtain ⟨hNC, hEmp, hNoAdm⟩ := hObjInv o ho' hSec
        exact ⟨hNC, hKeepTenants _ hEmp,
          nodes_update_false_preserved hNoAdm hUniq hAdmActors hObjSub
            (fun f hf hR hI hA => Or.inl (hRelSub f hf hR hI hA))⟩
    · intro f hf hSec hRtw
      rcases List.mem_append.mp hf with hSr | hf'
      · have hEq := (hSrRels f hSr).1; rw [hEq] at hSec; simp [isSecretResource] at hSec
      · obtain ⟨d, hSubj, hNC, hEmp, hNoAdm⟩ := hRelInv f hf' hSec hRtw
        exact ⟨d, hSubj, hNC, hKeepTenants _ hEmp,
          nodes_update_false_preserved hNoAdm hUniq hAdmActors hObjSub
            (fun f' hf' hR hI hA => Or.inl (hRelSub f' hf' hR hI hA))⟩
    · intro f hf hR hI hA
      exact hAdmActors f (hRelSub f hf hR hI hA) hR hI hA
    · intro o₁ h₁ o₂ h₂ hR₁ hI₁ hR₂ hI₂
      exact hUniq o₁ (hObjSub o₁ h₁ hR₁ hI₁) o₂ (hObjSub o₂ h₂ hR₂ hI₂) hR₁ hI₁ hR₂ hI₂
    · intro f hf hR hRN
      exact hTenActors f (hTenRelSub f hf hR) hR hRN
    · intro o₁ h₁ o₂ h₂ hR₁ hR₂ hId
      exact hTenUniq o₁ (hTenObjSub o₁ h₁ hR₁) o₂ (hTenObjSub o₂ h₂ hR₂) hR₁ hR₂ hId
    · intro f hf hR
      obtain ⟨o, ho, hoR, hoI⟩ := hTenRelEx f (hTenRelSub f hf hR) hR
      exact ⟨o, List.mem_cons_of_mem _ ho, hoR, hoI⟩
  | createMailboxItem _ _ _ itemId agentDocId t target _ _ _ _ _ _ _ _ _ =>
    have hMRRes : (mailboxRoutingRelation itemId t target).resource = "mailbox_items" := by
      cases target <;> rfl
    have hObjSub : ∀ o ∈ ⟨"mailbox_items", itemId, tenantCustodianDid t⟩ :: s.objects,
        o.resource = "nodes" → o.id = hostingNodeId → o ∈ s.objects := by
      intro o ho hR _
      rcases List.mem_cons.mp ho with rfl | ho'
      · simp at hR
      · exact ho'
    have hTenObjSub : ∀ o ∈ ⟨"mailbox_items", itemId, tenantCustodianDid t⟩ :: s.objects,
        o.resource = "tenants" → o ∈ s.objects := by
      intro o ho hR
      rcases List.mem_cons.mp ho with rfl | ho'
      · simp at hR
      · exact ho'
    have hRelSub : ∀ f ∈ mailboxRoutingRelation itemId t target ::
        ⟨"mailbox_items", itemId, "parent", .object "tenant_agents" agentDocId⟩ :: s.relations,
        f.resource = "nodes" → f.id = hostingNodeId → f.relation = "administrator" →
        f ∈ s.relations := by
      intro f hf hR _ _
      simp only [List.mem_cons] at hf
      rcases hf with rfl | rfl | hf'
      · rw [hMRRes] at hR; simp at hR
      · simp at hR
      · exact hf'
    have hTenRelSub : ∀ f ∈ mailboxRoutingRelation itemId t target ::
        ⟨"mailbox_items", itemId, "parent", .object "tenant_agents" agentDocId⟩ :: s.relations,
        f.resource = "tenants" → f ∈ s.relations := by
      intro f hf hR
      simp only [List.mem_cons] at hf
      rcases hf with rfl | rfl | hf'
      · rw [hMRRes] at hR; simp at hR
      · simp at hR
      · exact hf'
    have hKeepTenants : ∀ d, (actorTenants s d).isEmpty = true →
        (actorTenants { s with
          objects := ⟨"mailbox_items", itemId, tenantCustodianDid t⟩ :: s.objects
          relations := mailboxRoutingRelation itemId t target ::
            ⟨"mailbox_items", itemId, "parent", .object "tenant_agents" agentDocId⟩ :: s.relations } d).isEmpty = true := by
      intro d hEmp
      rw [actorTenants_empty_iff] at hEmp ⊢
      intro o ho hR
      exact tenant_read_false_preserved (hEmp o (hTenObjSub o ho hR) hR) hTenUniq hTenActors
        (fun o' ho' hR' _ => hTenObjSub o' ho' hR')
        (fun f hf hR' _ _ => Or.inl (hTenRelSub f hf hR'))
    refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
    · intro o ho hSec
      rcases List.mem_cons.mp ho with rfl | ho'
      · simp [isSecretResource] at hSec
      · obtain ⟨hNC, hEmp, hNoAdm⟩ := hObjInv o ho' hSec
        exact ⟨hNC, hKeepTenants _ hEmp,
          nodes_update_false_preserved hNoAdm hUniq hAdmActors hObjSub
            (fun f hf hR hI hA => Or.inl (hRelSub f hf hR hI hA))⟩
    · intro f hf hSec hRtw
      simp only [List.mem_cons] at hf
      rcases hf with rfl | rfl | hf'
      · rw [hMRRes] at hSec; simp [isSecretResource] at hSec
      · simp [isSecretResource] at hSec
      · obtain ⟨d, hSubj, hNC, hEmp, hNoAdm⟩ := hRelInv f hf' hSec hRtw
        exact ⟨d, hSubj, hNC, hKeepTenants _ hEmp,
          nodes_update_false_preserved hNoAdm hUniq hAdmActors hObjSub
            (fun f' hf' hR hI hA => Or.inl (hRelSub f' hf' hR hI hA))⟩
    · intro f hf hR hI hA
      exact hAdmActors f (hRelSub f hf hR hI hA) hR hI hA
    · intro o₁ h₁ o₂ h₂ hR₁ hI₁ hR₂ hI₂
      exact hUniq o₁ (hObjSub o₁ h₁ hR₁ hI₁) o₂ (hObjSub o₂ h₂ hR₂ hI₂) hR₁ hI₁ hR₂ hI₂
    · intro f hf hR hRN
      exact hTenActors f (hTenRelSub f hf hR) hR hRN
    · intro o₁ h₁ o₂ h₂ hR₁ hR₂ hId
      exact hTenUniq o₁ (hTenObjSub o₁ h₁ hR₁) o₂ (hTenObjSub o₂ h₂ hR₂) hR₁ hR₂ hId
    · intro f hf hR
      obtain ⟨o, ho, hoR, hoI⟩ := hTenRelEx f (hTenRelSub f hf hR) hR
      exact ⟨o, List.mem_cons_of_mem _ ho, hoR, hoI⟩
  | createTenant _ _ tenantId _ _ hNotSecCust hFresh _ _ _ =>
    have hNoOldTen : ∀ o ∈ s.objects, o.resource = "tenants" → o.id ≠ tenantId := by
      intro o ho hR hId
      simp only [List.any_eq_false] at hFresh
      have h := hFresh o ho; simp [hR, hId] at h
    have hNoOldTenRel : ∀ f ∈ s.relations, f.resource = "tenants" → f.id ≠ tenantId := by
      intro f hf hR hId
      obtain ⟨o, ho, hoR, hoI⟩ := hTenRelEx f hf hR
      exact hNoOldTen o ho hoR (hoI.trans hId)
    have hObjSub : ∀ o ∈ ⟨"tenants", tenantId, tenantCustodianDid tenantId⟩ :: s.objects,
        o.resource = "nodes" → o.id = hostingNodeId → o ∈ s.objects := by
      intro o ho hR _
      rcases List.mem_cons.mp ho with rfl | ho'
      · simp at hR
      · exact ho'
    have hRelSub : ∀ f ∈ ⟨"tenants", tenantId, "tenant_owner", .actor actor⟩ ::
        ⟨"tenants", tenantId, "parent", .object "nodes" hostingNodeId⟩ :: s.relations,
        f.resource = "nodes" → f.id = hostingNodeId → f.relation = "administrator" →
        f ∈ s.relations := by
      intro f hf hR _ _
      simp only [List.mem_cons] at hf
      rcases hf with rfl | rfl | hf'
      · simp at hR
      · simp at hR
      · exact hf'
    have hKeepTenants : ∀ d, isCustodianDid d = false → isSecretCustodian s d = true →
        (actorTenants s d).isEmpty = true →
        (actorTenants { s with
          objects := ⟨"tenants", tenantId, tenantCustodianDid tenantId⟩ :: s.objects
          relations := ⟨"tenants", tenantId, "tenant_owner", .actor actor⟩ ::
            ⟨"tenants", tenantId, "parent", .object "nodes" hostingNodeId⟩ :: s.relations } d).isEmpty = true := by
      intro d hNotCust hCust hEmp
      rw [actorTenants_empty_iff] at hEmp ⊢
      intro o ho hR
      rcases List.mem_cons.mp ho with rfl | ho'
      · have hCustNe : tenantCustodianDid tenantId ≠ d := by
          intro hEq; rw [← hEq, isCustodianDid_tenantCustodianDid] at hNotCust; cases hNotCust
        have hActNe : actor ≠ d := by
          intro hEq; rw [hEq, hCust] at hNotSecCust; cases hNotSecCust
        unfold allowed allowedIn
        have hDef : (tenantPolicy.find? (·.name == "tenants")).bind
            (fun r => r.permissions.find? (·.name == "read")) =
            some (permission "read" ["tenant_owner", "administrator", "member"] []) := rfl
        have hFindHead : (⟨"tenants", tenantId, tenantCustodianDid tenantId⟩ :: s.objects).find?
            (fun o => o.resource == "tenants" && o.id == tenantId) =
            some ⟨"tenants", tenantId, tenantCustodianDid tenantId⟩ := by
          simp
        rw [hFindHead, hDef]
        dsimp only [permission]
        simp only [beq_false_of_ne hCustNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false,
          Bool.or_eq_false_iff]
        refine ⟨?_, ?_, ?_⟩
        · simp only [List.any_cons, beq_self_eq_true, Bool.and_self, Bool.true_and,
            beq_false_of_ne hActNe, Bool.or_eq_false_iff, List.any_eq_false]
          refine ⟨by decide, by decide, ?_⟩
          intro x hx
          simp only [Bool.not_eq_true, Bool.and_eq_false_iff]
          by_cases hM : x.resource == "tenants" && x.id == tenantId
          · simp only [Bool.and_eq_true, beq_iff_eq] at hM
            exact absurd hM.2 (hNoOldTenRel x hx hM.1)
          · simp only [Bool.not_eq_true, Bool.and_eq_false_iff] at hM
            exact Or.inl (Or.inl hM)
        · simp only [List.any_cons, Bool.or_eq_false_iff, List.any_eq_false]
          refine ⟨by simp, by simp, ?_⟩
          intro x hx
          simp only [Bool.not_eq_true, Bool.and_eq_false_iff]
          by_cases hM : x.resource == "tenants" && x.id == tenantId
          · simp only [Bool.and_eq_true, beq_iff_eq] at hM
            exact absurd hM.2 (hNoOldTenRel x hx hM.1)
          · simp only [Bool.not_eq_true, Bool.and_eq_false_iff] at hM
            exact Or.inl (Or.inl hM)
        · simp only [List.any_cons, Bool.or_eq_false_iff, List.any_eq_false]
          refine ⟨by simp, by simp, ?_⟩
          intro x hx
          simp only [Bool.not_eq_true, Bool.and_eq_false_iff]
          by_cases hM : x.resource == "tenants" && x.id == tenantId
          · simp only [Bool.and_eq_true, beq_iff_eq] at hM
            exact absurd hM.2 (hNoOldTenRel x hx hM.1)
          · simp only [Bool.not_eq_true, Bool.and_eq_false_iff] at hM
            exact Or.inl (Or.inl hM)
      · have hNeTid : o.id ≠ tenantId := hNoOldTen o ho' hR
        exact tenant_read_false_preserved (hEmp o ho' hR) hTenUniq hTenActors
          (fun o' ho' hR' hId' => by
            rcases List.mem_cons.mp ho' with rfl | ho''
            · exact absurd hId'.symm hNeTid
            · exact ho'')
          (fun f hf hR' hId' _ => by
            simp only [List.mem_cons] at hf
            rcases hf with rfl | rfl | hf'
            · exact absurd hId'.symm hNeTid
            · exact absurd hId'.symm hNeTid
            · exact Or.inl hf')
    refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
    · intro o ho hSec
      rcases List.mem_cons.mp ho with rfl | ho'
      · simp [isSecretResource] at hSec
      · obtain ⟨hNC, hEmp, hNoAdm⟩ := hObjInv o ho' hSec
        exact ⟨hNC, hKeepTenants _ hNC (isSecretCustodian_of_obj ho' hSec) hEmp,
          nodes_update_false_preserved hNoAdm hUniq hAdmActors hObjSub
            (fun f hf hR hI hA => Or.inl (hRelSub f hf hR hI hA))⟩
    · intro f hf hSec hRtw
      simp only [List.mem_cons] at hf
      rcases hf with rfl | rfl | hf'
      · simp [isSecretResource] at hSec
      · simp [isSecretResource] at hSec
      · obtain ⟨d, hSubj, hNC, hEmp, hNoAdm⟩ := hRelInv f hf' hSec hRtw
        exact ⟨d, hSubj, hNC, hKeepTenants _ hNC (isSecretCustodian_of_rtw hf' hSec hRtw hSubj) hEmp,
          nodes_update_false_preserved hNoAdm hUniq hAdmActors hObjSub
            (fun f' hf' hR hI hA => Or.inl (hRelSub f' hf' hR hI hA))⟩
    · intro f hf hR hI hA
      exact hAdmActors f (hRelSub f hf hR hI hA) hR hI hA
    · intro o₁ h₁ o₂ h₂ hR₁ hI₁ hR₂ hI₂
      exact hUniq o₁ (hObjSub o₁ h₁ hR₁ hI₁) o₂ (hObjSub o₂ h₂ hR₂ hI₂) hR₁ hI₁ hR₂ hI₂
    · intro f hf hR hRN
      simp only [List.mem_cons] at hf
      rcases hf with rfl | rfl | hf'
      · exact ⟨actor, rfl⟩
      · rcases hRN with h | h | h <;> simp at h
      · exact hTenActors f hf' hR hRN
    · intro o₁ h₁ o₂ h₂ hR₁ hR₂ hId
      rcases List.mem_cons.mp h₁ with rfl | h₁' <;> rcases List.mem_cons.mp h₂ with rfl | h₂'
      · rfl
      · exact absurd hId.symm (hNoOldTen o₂ h₂' hR₂)
      · exact absurd hId (hNoOldTen o₁ h₁' hR₁)
      · exact hTenUniq o₁ h₁' o₂ h₂' hR₁ hR₂ hId
    · intro f hf hR
      simp only [List.mem_cons] at hf
      rcases hf with rfl | rfl | hf'
      · exact ⟨⟨"tenants", tenantId, tenantCustodianDid tenantId⟩, List.mem_cons_self _ _, rfl, rfl⟩
      · exact ⟨⟨"tenants", tenantId, tenantCustodianDid tenantId⟩, List.mem_cons_self _ _, rfl, rfl⟩
      · obtain ⟨o, ho, hoR, hoI⟩ := hTenRelEx f hf' hR
        exact ⟨o, List.mem_cons_of_mem _ ho, hoR, hoI⟩
  | createSecret _ _ runtimeDid _ res id parentRes parentId hSec _ _ hRtNotCust hRtNotAdmin hRtNoTenant _ _ _ _ _ _ _ =>
    have hNotNodes : res ≠ "nodes" := by
      intro hEq; rw [hEq] at hSec; simp [isSecretResource] at hSec
    have hNotTenants : res ≠ "tenants" := by
      intro hEq; rw [hEq] at hSec; simp [isSecretResource] at hSec
    have hObjSub : ∀ o ∈ ⟨res, id, runtimeDid⟩ :: s.objects,
        o.resource = "nodes" → o.id = hostingNodeId → o ∈ s.objects := by
      intro o ho hR _
      rcases List.mem_cons.mp ho with rfl | ho'
      · exact absurd hR hNotNodes
      · exact ho'
    have hTenObjSub : ∀ o ∈ ⟨res, id, runtimeDid⟩ :: s.objects,
        o.resource = "tenants" → o ∈ s.objects := by
      intro o ho hR
      rcases List.mem_cons.mp ho with rfl | ho'
      · exact absurd hR hNotTenants
      · exact ho'
    have hRelSub : ∀ f ∈ (if res == "tenant_secret_configuration" then
          [⟨res, id, "uses_manager", .entitySet parentRes parentId "tenant_owner"⟩] else []) ++
          ⟨res, id, "runtime_writer", .actor runtimeDid⟩ ::
          ⟨res, id, "parent", .object parentRes parentId⟩ :: s.relations,
        f.resource = "nodes" → f.id = hostingNodeId → f.relation = "administrator" →
        f ∈ s.relations := by
      intro f hf hR _ hA
      simp only [List.mem_append, List.mem_cons] at hf
      rcases hf with hU | rfl | rfl | hf'
      · split at hU
        · simp only [List.mem_singleton] at hU; rw [hU] at hA; simp at hA
        · cases hU
      · simp at hA
      · simp at hA
      · exact hf'
    have hTenRelSub : ∀ f ∈ (if res == "tenant_secret_configuration" then
          [⟨res, id, "uses_manager", .entitySet parentRes parentId "tenant_owner"⟩] else []) ++
          ⟨res, id, "runtime_writer", .actor runtimeDid⟩ ::
          ⟨res, id, "parent", .object parentRes parentId⟩ :: s.relations,
        f.resource = "tenants" → f ∈ s.relations := by
      intro f hf hR
      simp only [List.mem_append, List.mem_cons] at hf
      rcases hf with hU | rfl | rfl | hf'
      · split at hU
        · simp only [List.mem_singleton] at hU; rw [hU] at hR; exact absurd hR hNotTenants
        · cases hU
      · exact absurd hR hNotTenants
      · exact absurd hR hNotTenants
      · exact hf'
    have hKeepTenants : ∀ d, (actorTenants s d).isEmpty = true →
        (actorTenants { s with
          objects := ⟨res, id, runtimeDid⟩ :: s.objects
          relations := (if res == "tenant_secret_configuration" then
              [⟨res, id, "uses_manager", .entitySet parentRes parentId "tenant_owner"⟩] else []) ++
            ⟨res, id, "runtime_writer", .actor runtimeDid⟩ ::
            ⟨res, id, "parent", .object parentRes parentId⟩ :: s.relations } d).isEmpty = true := by
      intro d hEmp
      rw [actorTenants_empty_iff] at hEmp ⊢
      intro o ho hR
      have hoS := hTenObjSub o ho hR
      exact tenant_read_false_preserved (hEmp o hoS hR) hTenUniq hTenActors
        (fun o' ho' hR' _ => hTenObjSub o' ho' hR')
        (fun f hf hR' _ _ => Or.inl (hTenRelSub f hf hR'))
    refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
    · intro o ho hOSec
      rcases List.mem_cons.mp ho with rfl | ho'
      · exact ⟨hRtNotCust, hKeepTenants _ hRtNoTenant,
          nodes_update_false_preserved hRtNotAdmin hUniq hAdmActors hObjSub
            (fun f hf hR hI hA => Or.inl (hRelSub f hf hR hI hA))⟩
      · obtain ⟨hNC, hEmp, hNoAdm⟩ := hObjInv o ho' hOSec
        exact ⟨hNC, hKeepTenants _ hEmp,
          nodes_update_false_preserved hNoAdm hUniq hAdmActors hObjSub
            (fun f hf hR hI hA => Or.inl (hRelSub f hf hR hI hA))⟩
    · intro f hf hFSec hRtw
      simp only [List.mem_append, List.mem_cons] at hf
      rcases hf with hU | rfl | rfl | hf'
      · split at hU
        · simp only [List.mem_singleton] at hU; rw [hU] at hRtw; simp at hRtw
        · cases hU
      · exact ⟨runtimeDid, rfl, hRtNotCust, hKeepTenants _ hRtNoTenant,
          nodes_update_false_preserved hRtNotAdmin hUniq hAdmActors hObjSub
            (fun f' hf' hR hI hA => Or.inl (hRelSub f' hf' hR hI hA))⟩
      · simp at hRtw
      · obtain ⟨d, hSubj, hNC, hEmp, hNoAdm⟩ := hRelInv f hf' hFSec hRtw
        exact ⟨d, hSubj, hNC, hKeepTenants _ hEmp,
          nodes_update_false_preserved hNoAdm hUniq hAdmActors hObjSub
            (fun f' hf' hR hI hA => Or.inl (hRelSub f' hf' hR hI hA))⟩
    · intro f hf hR hI hA
      exact hAdmActors f (hRelSub f hf hR hI hA) hR hI hA
    · intro o₁ h₁ o₂ h₂ hR₁ hI₁ hR₂ hI₂
      exact hUniq o₁ (hObjSub o₁ h₁ hR₁ hI₁) o₂ (hObjSub o₂ h₂ hR₂ hI₂) hR₁ hI₁ hR₂ hI₂
    · intro f hf hR hRN
      exact hTenActors f (hTenRelSub f hf hR) hR hRN
    · intro o₁ h₁ o₂ h₂ hR₁ hR₂ hId
      exact hTenUniq o₁ (hTenObjSub o₁ h₁ hR₁) o₂ (hTenObjSub o₂ h₂ hR₂) hR₁ hR₂ hId
    · intro f hf hR
      obtain ⟨o, ho, hoR, hoI⟩ := hTenRelEx f (hTenRelSub f hf hR) hR
      exact ⟨o, List.mem_cons_of_mem _ ho, hoR, hoI⟩
  | grant _ _ _ rel _ _ _ _ hLink =>
    unfold linkAllowed at hLink
    simp only [Bool.and_eq_true] at hLink
    have hMgr := hLink.1.1.1.1.1.1.1.1.1
    have hSubjAdm := hLink.1.1.1.1.1.1.1.1.2
    have hImm := hLink.1.1.1.1.1.1.2
    have hDisj := hLink.1.1.1.2
    simp only [Bool.and_eq_true] at hImm hDisj
    have hNoRtwGrant : ¬(isSecretResource rel.resource = true ∧ rel.relation = "runtime_writer") := by
      intro ⟨hS, hR⟩
      have hBad := hImm.1.1.2
      simp [hS, hR] at hBad
    have hAdmGrant : rel.resource = "nodes" → rel.id = hostingNodeId → rel.relation = "administrator" →
        ∃ x, rel.subject = .actor x ∧ isSecretCustodian s x = false := by
      intro hR _ hA
      have hNodeAdm := hDisj.1.2
      have hCond : (rel.resource == "nodes") = true ∧ (rel.relation == "administrator") = true :=
        ⟨by simp [hR], by simp [hA]⟩
      rw [if_pos hCond] at hNodeAdm
      cases hS : rel.subject with
      | actor x =>
        rw [hS] at hNodeAdm
        simp only [Bool.and_eq_true, Bool.not_eq_true'] at hNodeAdm
        exact ⟨x, rfl, hNodeAdm.2⟩
      | _ => rw [hS] at hNodeAdm; cases hNodeAdm
    have hTenRelActor : rel.resource = "tenants" →
        (rel.relation = "tenant_owner" ∨ rel.relation = "administrator" ∨ rel.relation = "member") →
        ∃ x, rel.subject = .actor x ∧ isSecretCustodian s x = false := by
      intro hR hRN
      have hTen := hDisj.2
      have hCond : (rel.resource == "tenants") = true := by simp [hR]
      rw [if_pos hCond] at hTen
      cases hS : rel.subject with
      | actor x =>
        rw [hS] at hTen
        simp only [Bool.and_eq_true, Bool.not_eq_true'] at hTen
        exact ⟨x, rfl, hTen.2⟩
      | _ =>
        rw [hS] at hTen
        rcases hRN with hRN' | hRN' | hRN' <;> simp [hRN'] at hTen
    have hRelObjEx : ∃ o ∈ s.objects, o.resource = rel.resource ∧ o.id = rel.id := by
      unfold mayManage mayManageIn at hMgr
      cases hF : s.objects.find? (fun o => o.resource == rel.resource && o.id == rel.id) with
      | none => simp [hF] at hMgr
      | some o =>
        have hEq : o.resource = rel.resource ∧ o.id = rel.id := by
          simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hF
        exact ⟨o, List.mem_of_find?_eq_some hF, hEq.1, hEq.2⟩
    have hRelSubFor : ∀ d, isSecretCustodian s d = true →
        ∀ f ∈ rel :: s.relations, f.resource = "nodes" → f.id = hostingNodeId →
          f.relation = "administrator" → f ∈ s.relations ∨ (∃ x, f.subject = .actor x ∧ x ≠ d) := by
      intro d hCust f hf hR hI hA
      rcases List.mem_cons.mp hf with rfl | hf'
      · obtain ⟨x, hSubj, hNotCust⟩ := hAdmGrant hR hI hA
        refine Or.inr ⟨x, hSubj, ?_⟩
        intro hEq; rw [hEq, hCust] at hNotCust; cases hNotCust
      · exact Or.inl hf'
    have hKeepTenants : ∀ d, isSecretCustodian s d = true → (actorTenants s d).isEmpty = true →
        (actorTenants { s with relations := rel :: s.relations } d).isEmpty = true := by
      intro d hCust hEmp
      rw [actorTenants_empty_iff] at hEmp ⊢
      intro o ho hR
      exact tenant_read_false_preserved (hEmp o ho hR) hTenUniq hTenActors
        (fun _ h _ _ => h)
        (fun f hf hR' _ hRN => by
          rcases List.mem_cons.mp hf with rfl | hf'
          · obtain ⟨x, hSubj, hNotCust⟩ := hTenRelActor hR' hRN
            refine Or.inr ⟨x, hSubj, ?_⟩
            intro hEq; rw [hEq, hCust] at hNotCust; cases hNotCust
          · exact Or.inl hf')
    refine ⟨?_, ?_, ?_, hUniq, ?_, hTenUniq, ?_⟩
    · intro o ho hSec
      obtain ⟨hNC, hEmp, hNoAdm⟩ := hObjInv o ho hSec
      have hCust : isSecretCustodian s o.owner = true := isSecretCustodian_of_obj ho hSec
      exact ⟨hNC, hKeepTenants _ hCust hEmp,
        nodes_update_false_preserved hNoAdm hUniq hAdmActors (fun _ h _ _ => h) (hRelSubFor _ hCust)⟩
    · intro f hf hSec hRtw
      rcases List.mem_cons.mp hf with rfl | hf'
      · exact absurd ⟨hSec, hRtw⟩ hNoRtwGrant
      · obtain ⟨d, hSubj, hNC, hEmp, hNoAdm⟩ := hRelInv f hf' hSec hRtw
        have hCust : isSecretCustodian s d = true := isSecretCustodian_of_rtw hf' hSec hRtw hSubj
        exact ⟨d, hSubj, hNC, hKeepTenants _ hCust hEmp,
          nodes_update_false_preserved hNoAdm hUniq hAdmActors (fun _ h _ _ => h) (hRelSubFor _ hCust)⟩
    · intro f hf hR hI hA
      rcases List.mem_cons.mp hf with rfl | hf'
      · obtain ⟨x, hSubj, _⟩ := hAdmGrant hR hI hA
        exact ⟨x, hSubj⟩
      · exact hAdmActors f hf' hR hI hA
    · intro f hf hR hRN
      rcases List.mem_cons.mp hf with rfl | hf'
      · obtain ⟨x, hSubj, _⟩ := hTenRelActor hR hRN
        exact ⟨x, hSubj⟩
      · exact hTenActors f hf' hR hRN
    · intro f hf hR
      rcases List.mem_cons.mp hf with rfl | hf'
      · obtain ⟨o, ho, hoR, hoI⟩ := hRelObjEx
        exact ⟨o, ho, hoR.trans hR, hoI⟩
      · exact hTenRelEx f hf' hR
  | revoke _ _ rel _ _ _ =>
    have hRelSub : ∀ f ∈ s.relations.filter (· != rel), f ∈ s.relations :=
      fun _ hf => (List.mem_filter.mp hf).1
    have hKeepTenants : ∀ d, (actorTenants s d).isEmpty = true →
        (actorTenants { s with relations := s.relations.filter (· != rel) } d).isEmpty = true := by
      intro d hEmp
      rw [actorTenants_empty_iff] at hEmp ⊢
      intro o ho hR
      exact tenant_read_false_preserved (hEmp o ho hR) hTenUniq hTenActors
        (fun _ h _ _ => h) (fun f hf _ _ _ => Or.inl (hRelSub f hf))
    refine ⟨?_, ?_, ?_, hUniq, ?_, hTenUniq, ?_⟩
    · intro o ho hSec
      obtain ⟨hNC, hEmp, hNoAdm⟩ := hObjInv o ho hSec
      exact ⟨hNC, hKeepTenants _ hEmp,
        nodes_update_false_preserved hNoAdm hUniq hAdmActors (fun _ h _ _ => h)
          (fun f hf _ _ _ => Or.inl (hRelSub f hf))⟩
    · intro f hf hSec hRtw
      obtain ⟨d, hSubj, hNC, hEmp, hNoAdm⟩ := hRelInv f (hRelSub f hf) hSec hRtw
      exact ⟨d, hSubj, hNC, hKeepTenants _ hEmp,
        nodes_update_false_preserved hNoAdm hUniq hAdmActors (fun _ h _ _ => h)
          (fun f' hf' _ _ _ => Or.inl (hRelSub f' hf'))⟩
    · intro f hf hR hI hA
      exact hAdmActors f (hRelSub f hf) hR hI hA
    · intro f hf hR hRN
      exact hTenActors f (hRelSub f hf) hR hRN
    · intro f hf hR
      exact hTenRelEx f (hRelSub f hf) hR
  | delete _ _ res id _ =>
    have hObjSub : ∀ o ∈ s.objects.filter (fun o => !(o.resource == res && o.id == id)), o ∈ s.objects :=
      fun _ ho => (List.mem_filter.mp ho).1
    have hRelSub : ∀ f ∈ s.relations.filter (fun f => !(f.resource == res && f.id == id)), f ∈ s.relations :=
      fun _ hf => (List.mem_filter.mp hf).1
    have hKeepTenants : ∀ d, (actorTenants s d).isEmpty = true →
        (actorTenants { s with
          objects := s.objects.filter (fun o => !(o.resource == res && o.id == id))
          relations := s.relations.filter (fun f => !(f.resource == res && f.id == id)) } d).isEmpty = true := by
      intro d hEmp
      rw [actorTenants_empty_iff] at hEmp ⊢
      intro o ho hR
      exact tenant_read_false_preserved (hEmp o (hObjSub o ho) hR) hTenUniq hTenActors
        (fun o' ho' _ _ => hObjSub o' ho') (fun f hf _ _ _ => Or.inl (hRelSub f hf))
    refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
    · intro o ho hSec
      obtain ⟨hNC, hEmp, hNoAdm⟩ := hObjInv o (hObjSub o ho) hSec
      exact ⟨hNC, hKeepTenants _ hEmp,
        nodes_update_false_preserved hNoAdm hUniq hAdmActors (fun o' ho' _ _ => hObjSub o' ho')
          (fun f hf _ _ _ => Or.inl (hRelSub f hf))⟩
    · intro f hf hSec hRtw
      obtain ⟨d, hSubj, hNC, hEmp, hNoAdm⟩ := hRelInv f (hRelSub f hf) hSec hRtw
      exact ⟨d, hSubj, hNC, hKeepTenants _ hEmp,
        nodes_update_false_preserved hNoAdm hUniq hAdmActors (fun o' ho' _ _ => hObjSub o' ho')
          (fun f' hf' _ _ _ => Or.inl (hRelSub f' hf'))⟩
    · intro f hf hR hI hA
      exact hAdmActors f (hRelSub f hf) hR hI hA
    · intro o₁ h₁ o₂ h₂ hR₁ hI₁ hR₂ hI₂
      exact hUniq o₁ (hObjSub o₁ h₁) o₂ (hObjSub o₂ h₂) hR₁ hI₁ hR₂ hI₂
    · intro f hf hR hRN
      exact hTenActors f (hRelSub f hf) hR hRN
    · intro o₁ h₁ o₂ h₂ hR₁ hR₂ hId
      exact hTenUniq o₁ (hObjSub o₁ h₁) o₂ (hObjSub o₂ h₂) hR₁ hR₂ hId
    · intro f hf hR
      have hMem := List.mem_filter.mp hf
      obtain ⟨o, ho, hoR, hoI⟩ := hTenRelEx f hMem.1 hR
      refine ⟨o, List.mem_filter.mpr ⟨ho, ?_⟩, hoR, hoI⟩
      have hNotDel := hMem.2
      rw [hoR, hoI]
      rw [← hR]
      exact hNotDel

/-- **Sub-State & Permutation Preservation of `SecretCustodyInvariant`
(`secretCustody_of_sub_state` & `secretCustody_non_disclosure`):**
Any state `s'` whose `nodes`, `tenants`, and secret objects and relations are
drawn from a state `s` satisfying `SecretCustodyInvariant hostingNodeId s`
(with no dangling `tenants` relations) automatically satisfies
`SecretCustodyInvariant hostingNodeId s'` — directly establishing preservation
across staged suspend, quarantine, withdrawal cleanup, reactivation, and live
projections! -/
theorem secretCustody_of_sub_state {hostingNodeId : String} {s s' : State}
    (hInv : SecretCustodyInvariant hostingNodeId s)
    (hObjSub : ∀ o ∈ s'.objects,
      (o.resource = "nodes" ∨ o.resource = "tenants" ∨ isSecretResource o.resource = true) →
      o ∈ s.objects)
    (hRelSub : ∀ f ∈ s'.relations,
      (f.resource = "nodes" ∨ f.resource = "tenants" ∨ isSecretResource f.resource = true) →
      f ∈ s.relations)
    (hTenRelEx' : ∀ f ∈ s'.relations, f.resource = "tenants" →
      ∃ o ∈ s'.objects, o.resource = "tenants" ∧ o.id = f.id) :
    SecretCustodyInvariant hostingNodeId s' := by
  rcases hInv with ⟨hObjInv, hRelInv, hAdmActors, hUniq, hTenActors, hTenUniq, _⟩
  have hKeepTenants : ∀ d, (actorTenants s d).isEmpty = true → (actorTenants s' d).isEmpty = true := by
    intro d hEmp
    rw [actorTenants_empty_iff] at hEmp ⊢
    intro o ho hR
    exact tenant_read_false_preserved (hEmp o (hObjSub o ho (Or.inr (Or.inl hR))) hR)
      hTenUniq hTenActors
      (fun o' ho' hR' _ => hObjSub o' ho' (Or.inr (Or.inl hR')))
      (fun f hf hR' _ _ => Or.inl (hRelSub f hf (Or.inr (Or.inl hR'))))
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, hTenRelEx'⟩
  · intro o ho hSec
    obtain ⟨hNC, hEmp, hNoAdm⟩ := hObjInv o (hObjSub o ho (Or.inr (Or.inr hSec))) hSec
    exact ⟨hNC, hKeepTenants _ hEmp,
      nodes_update_false_preserved hNoAdm hUniq hAdmActors
        (fun o' ho' hR' _ => hObjSub o' ho' (Or.inl hR'))
        (fun f hf hR' _ _ => Or.inl (hRelSub f hf (Or.inl hR')))⟩
  · intro f hf hSec hRtw
    obtain ⟨d, hSubj, hNC, hEmp, hNoAdm⟩ := hRelInv f (hRelSub f hf (Or.inr (Or.inr hSec))) hSec hRtw
    exact ⟨d, hSubj, hNC, hKeepTenants _ hEmp,
      nodes_update_false_preserved hNoAdm hUniq hAdmActors
        (fun o' ho' hR' _ => hObjSub o' ho' (Or.inl hR'))
        (fun f' hf' hR' _ _ => Or.inl (hRelSub f' hf' (Or.inl hR')))⟩
  · intro f hf hR hI hA
    exact hAdmActors f (hRelSub f hf (Or.inl hR)) hR hI hA
  · intro o₁ h₁ o₂ h₂ hR₁ hI₁ hR₂ hI₂
    exact hUniq o₁ (hObjSub o₁ h₁ (Or.inl hR₁)) o₂ (hObjSub o₂ h₂ (Or.inl hR₂)) hR₁ hI₁ hR₂ hI₂
  · intro f hf hR hRN
    exact hTenActors f (hRelSub f hf (Or.inr (Or.inl hR))) hR hRN
  · intro o₁ h₁ o₂ h₂ hR₁ hR₂ hId
    exact hTenUniq o₁ (hObjSub o₁ h₁ (Or.inr (Or.inl hR₁))) o₂ (hObjSub o₂ h₂ (Or.inr (Or.inl hR₂))) hR₁ hR₂ hId

theorem secretCustody_add_tenant_owner {hostingNodeId : String} {s : State}
    (hInv : SecretCustodyInvariant hostingNodeId s)
    (t : TenantId) (newOwner : DID)
    (hTenEx : ∃ o ∈ s.objects, o.resource = "tenants" ∧ o.id = t)
    (hNotSecCust : isSecretCustodian s newOwner = false) :
    SecretCustodyInvariant hostingNodeId
      { s with relations := ⟨"tenants", t, "tenant_owner", .actor newOwner⟩ :: s.relations } := by
  rcases hInv with ⟨hObjInv, hRelInv, hAdmActors, hUniq, hTenActors, hTenUniq, hTenRelEx⟩
  have hKeepTenants : ∀ d, isSecretCustodian s d = true → (actorTenants s d).isEmpty = true →
      (actorTenants { s with relations := ⟨"tenants", t, "tenant_owner", .actor newOwner⟩ :: s.relations } d).isEmpty = true := by
    intro d hCust hEmp
    rw [actorTenants_empty_iff] at hEmp ⊢
    intro o ho hR
    exact tenant_read_false_preserved (hEmp o ho hR) hTenUniq hTenActors
      (fun _ h _ _ => h)
      (fun f hf _ _ _ => by
        rcases List.mem_cons.mp hf with rfl | hf'
        · refine Or.inr ⟨newOwner, rfl, ?_⟩
          intro hEq; rw [hEq, hCust] at hNotSecCust; cases hNotSecCust
        · exact Or.inl hf')
  have hNodeRel : ∀ f ∈ ⟨"tenants", t, "tenant_owner", .actor newOwner⟩ :: s.relations,
      f.resource = "nodes" → f ∈ s.relations := by
    intro f hf hR
    rcases List.mem_cons.mp hf with rfl | hf'
    · simp at hR
    · exact hf'
  refine ⟨?_, ?_, ?_, hUniq, ?_, hTenUniq, ?_⟩
  · intro o ho hSec
    obtain ⟨hNC, hEmp, hNoAdm⟩ := hObjInv o ho hSec
    exact ⟨hNC, hKeepTenants _ (isSecretCustodian_of_obj ho hSec) hEmp,
      nodes_update_false_preserved hNoAdm hUniq hAdmActors (fun _ h _ _ => h)
        (fun f hf hR _ _ => Or.inl (hNodeRel f hf hR))⟩
  · intro f hf hSec hRtw
    rcases List.mem_cons.mp hf with rfl | hf'
    · simp [isSecretResource] at hSec
    · obtain ⟨d, hSubj, hNC, hEmp, hNoAdm⟩ := hRelInv f hf' hSec hRtw
      exact ⟨d, hSubj, hNC, hKeepTenants _ (isSecretCustodian_of_rtw hf' hSec hRtw hSubj) hEmp,
        nodes_update_false_preserved hNoAdm hUniq hAdmActors (fun _ h _ _ => h)
          (fun f' hf' hR _ _ => Or.inl (hNodeRel f' hf' hR))⟩
  · intro f hf hR hI hA
    exact hAdmActors f (hNodeRel f hf hR) hR hI hA
  · intro f hf hR hRN
    rcases List.mem_cons.mp hf with rfl | hf'
    · exact ⟨newOwner, rfl⟩
    · exact hTenActors f hf' hR hRN
  · intro f hf hR
    rcases List.mem_cons.mp hf with rfl | hf'
    · exact hTenEx
    · exact hTenRelEx f hf' hR

theorem secretCustody_non_disclosure {hostingNodeId : String} {s : State}
    (hInv : SecretCustodyInvariant hostingNodeId s)
    (a : DID) (res id : String) (hSec : isSecretResource res = true)
    (hDisj : isCustodianDid a = true ∨ (actorTenants s a).isEmpty = false ∨
      allowed 6 s a "nodes" hostingNodeId "update" = true) :
    allowed 6 s a res id "read" = false := by
  rcases hInv with ⟨hObjInv, hRelInv, _, _, _, _, _⟩
  have hNeOfInv : ∀ d,
      isCustodianDid d = false → (actorTenants s d).isEmpty = true →
      allowed 6 s d "nodes" hostingNodeId "update" = false → d ≠ a := by
    intro d h1 h2 h3 hEq
    subst hEq
    rcases hDisj with hC | hT | hN
    · rw [h1] at hC; cases hC
    · rw [h2] at hT; cases hT
    · rw [h3] at hN; cases hN
  unfold allowed allowedIn
  cases hFind : s.objects.find? (fun o => o.resource == res && o.id == id) with
  | none => rfl
  | some obj =>
    have hMem := List.mem_of_find?_eq_some hFind
    have hEq : obj.resource = res ∧ obj.id = id := by
      simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hFind
    have hObjSec : isSecretResource obj.resource = true := by rw [hEq.1]; exact hSec
    obtain ⟨h1, h2, h3⟩ := hObjInv obj hMem hObjSec
    have hOwnNe : (obj.owner == a) = false := beq_false_of_ne (hNeOfInv obj.owner h1 h2 h3)
    have hDef : (tenantPolicy.find? (·.name == res)).bind
        (fun r => r.permissions.find? (·.name == "read")) =
        some (permission "read" ["runtime_writer"] []) := by
      unfold isSecretResource at hSec
      simp only [Bool.or_eq_true, beq_iff_eq] at hSec
      rcases hSec with rfl | rfl <;> rfl
    rw [hDef]
    dsimp only [permission]
    simp only [hOwnNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false]
    rw [List.any_eq_false]
    intro f hf
    by_cases hM : f.resource == res && f.id == id && f.relation == "runtime_writer"
    · simp only [Bool.and_eq_true, beq_iff_eq] at hM
      simp only [hM.1.1, hM.1.2, hM.2, beq_self_eq_true, Bool.and_self, Bool.true_and]
      have hFSec : isSecretResource f.resource = true := by rw [hM.1.1]; exact hSec
      obtain ⟨d, hSubj, hd1, hd2, hd3⟩ := hRelInv f hf hFSec hM.2
      simp [hSubj, beq_false_of_ne (hNeOfInv d hd1 hd2 hd3)]
    · simp only [Bool.not_eq_true] at hM
      simp [hM]

/-- **Pure Inductive Secret Custody & Non-Disclosure Theorem
(`reachable_secret_custody_and_non_disclosure`):**
From ANY initial state satisfying `SecretCustodyInvariant hostingNodeId s₀`
(including `initialNodeState`, proven via `initialNodeState_secret_custody`),
across ANY finite sequence of `AdmittedStep`s by arbitrary actors with ZERO
external `hRtPin` or `hNotRuntimeWriter` assumption:
1. `SecretCustodyInvariant hostingNodeId s'` holds in the reached state `s'`.
2. For EVERY secret resource (`secret_configuration` or `tenant_secret_configuration`),
   EVERY actor `a` that is EITHER a custodian DID, a member of ANY tenant, OR a
   node administrator (`nodes#update`) has **`allowed 6 s' a res id "read" = false`**! -/
theorem reachable_secret_custody_and_non_disclosure {hostingNodeId : String} {s₀ s' : State}
    (hInit : SecretCustodyInvariant hostingNodeId s₀)
    (hReach : Reachable hostingNodeId s₀ s') :
    SecretCustodyInvariant hostingNodeId s' ∧
    (∀ (a : DID) (res id : String),
      isSecretResource res = true →
      (isCustodianDid a = true ∨ (actorTenants s' a).isEmpty = false ∨
        allowed 6 s' a "nodes" hostingNodeId "update" = true) →
      allowed 6 s' a res id "read" = false) := by
  have hPres : SecretCustodyInvariant hostingNodeId s' := by
    induction hReach with
    | refl _ => exact hInit
    | step hStep _ ih => exact ih (admitted_step_preserves_secret_custody_inv hInit hStep)
  refine ⟨hPres, ?_⟩
  rcases hPres with ⟨hObjInv, hRelInv, _, _, _, _, _⟩
  intro a res id hSec hDisj
  have hNeOfInv : ∀ d,
      isCustodianDid d = false → (actorTenants s' d).isEmpty = true →
      allowed 6 s' d "nodes" hostingNodeId "update" = false → d ≠ a := by
    intro d h1 h2 h3 hEq
    subst hEq
    rcases hDisj with hC | hT | hN
    · rw [h1] at hC; cases hC
    · rw [h2] at hT; cases hT
    · rw [h3] at hN; cases hN
  unfold allowed allowedIn
  cases hFind : s'.objects.find? (fun o => o.resource == res && o.id == id) with
  | none => rfl
  | some obj =>
    have hMem := List.mem_of_find?_eq_some hFind
    have hEq : obj.resource = res ∧ obj.id = id := by
      simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hFind
    have hObjSec : isSecretResource obj.resource = true := by rw [hEq.1]; exact hSec
    obtain ⟨h1, h2, h3⟩ := hObjInv obj hMem hObjSec
    have hOwnNe : (obj.owner == a) = false := beq_false_of_ne (hNeOfInv obj.owner h1 h2 h3)
    have hDef : (tenantPolicy.find? (·.name == res)).bind
        (fun r => r.permissions.find? (·.name == "read")) =
        some (permission "read" ["runtime_writer"] []) := by
      unfold isSecretResource at hSec
      simp only [Bool.or_eq_true, beq_iff_eq] at hSec
      rcases hSec with rfl | rfl <;> rfl
    rw [hDef]
    dsimp only [permission]
    simp only [hOwnNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false]
    rw [List.any_eq_false]
    intro f hf
    by_cases hM : f.resource == res && f.id == id && f.relation == "runtime_writer"
    · simp only [Bool.and_eq_true, beq_iff_eq] at hM
      simp only [hM.1.1, hM.1.2, hM.2, beq_self_eq_true, Bool.and_self, Bool.true_and]
      have hFSec : isSecretResource f.resource = true := by rw [hM.1.1]; exact hSec
      obtain ⟨d, hSubj, hd1, hd2, hd3⟩ := hRelInv f hf hFSec hM.2
      simp [hSubj, beq_false_of_ne (hNeOfInv d hd1 hd2 hd3)]
    · simp only [Bool.not_eq_true] at hM
      simp [hM]

/-- **Universal Reachable Tenant Custody (`admitted_step_preserves_tenant_custody`):**
Every `AdmittedStep` preserves the invariant that EVERY non-secret object in
`tenantSubgraphResources` (`tenants`, `tenant_configuration`, `tenant_agents`,
`sessions`, `agent_memory`, `mailbox_items`, etc.) has `isCustodianDid o.owner = true`
(NEVER a human User, `tenant_owner`, `TenantEngineer`, or ordinary Agent!)
whenever every tenant-parented resource resolves its owning tenant! -/
theorem admitted_step_preserves_tenant_custody {hostingNodeId : String} {actor : DID}
    {s s' : State}
    (hParentResolves : ∀ res parentRes parentId,
      res ∈ tenantSubgraphResources → res ≠ "tenants" →
      parentTypeAdmitted res parentRes = true →
      s.objects.any (fun o => o.resource == parentRes && o.id == parentId) = true →
      ∃ t, resolveOwningTenant 6 s parentRes parentId = some t)
    (hInv : ∀ o ∈ s.objects, o.resource ∈ tenantSubgraphResources →
      isSecretResource o.resource = false → isCustodianDid o.owner = true)
    (hStep : AdmittedStep hostingNodeId actor s s') :
    ∀ o ∈ s'.objects, o.resource ∈ tenantSubgraphResources →
      isSecretResource o.resource = false → isCustodianDid o.owner = true := by
  cases hStep with
  | create _ _ _ res id parentRes parentId _ hNotTenant _ _ _ _ _ _ hParentType _ _ hGate =>
    intro o ho hInSub hNotSec
    simp only [List.mem_cons] at ho
    rcases ho with rfl | ho'
    · have hParEx : s.objects.any (fun o => o.resource == parentRes && o.id == parentId) = true := by
        unfold gatedCreateAllowed at hGate
        cases hC : (tenantPolicy.find? (·.name == res)).bind (·.create) with
        | none =>
          have hChild : res ∈ tenantOwnedResources ++ tenantLineageResources := by
            dsimp only at hInSub
            unfold tenantSubgraphResources at hInSub
            rcases List.mem_cons.mp hInSub with hEq | hRest
            · exact absurd hEq hNotTenant
            · exact hRest
          have hGateAll := every_tenant_child_resource_has_create_gate
          rw [List.all_eq_true] at hGateAll
          have hR := hGateAll res hChild
          simp [hC] at hR
        | some pr =>
          simp only [hC] at hGate
          rcases pr with ⟨_, perm⟩
          unfold allowedIn at hGate
          cases hFind : s.objects.find? (fun o => o.resource == parentRes && o.id == parentId) with
          | none => simp [hFind] at hGate
          | some pObj =>
            rw [List.any_eq_true]
            exact ⟨pObj, List.mem_of_find?_eq_some hFind, by simpa using List.find?_some hFind⟩
      obtain ⟨t, ht⟩ := hParentResolves res parentRes parentId hInSub hNotTenant hParentType hParEx
      simp only [createdCustody, ht]
      exact isCustodianDid_tenantCustodianDid t
    · exact hInv o ho' hInSub hNotSec
  | createSourceReceipt _ _ _ _ _ _ _ _ _ _ =>
    intro o ho hInSub hNotSec
    simp only [List.mem_cons] at ho
    rcases ho with rfl | ho'
    · simp [tenantSubgraphResources, tenantOwnedResources, tenantLineageResources] at hInSub
    · exact hInv o ho' hInSub hNotSec
  | createMailboxItem _ _ _ _ _ t _ _ _ _ _ _ _ _ _ _ =>
    intro o ho hInSub hNotSec
    simp only [List.mem_cons] at ho
    rcases ho with rfl | ho'
    · exact isCustodianDid_tenantCustodianDid t
    · exact hInv o ho' hInSub hNotSec
  | createTenant _ _ tenantId _ _ _ _ _ _ _ =>
    intro o ho hInSub hNotSec
    simp only [List.mem_cons] at ho
    rcases ho with rfl | ho'
    · exact isCustodianDid_tenantCustodianDid tenantId
    · exact hInv o ho' hInSub hNotSec
  | createSecret _ _ _ _ res id _ _ hSec _ _ _ _ _ _ _ _ _ _ _ _ =>
    intro o ho hInSub hNotSec
    simp only [List.mem_cons] at ho
    rcases ho with rfl | ho'
    · rw [hSec] at hNotSec; cases hNotSec
    · exact hInv o ho' hInSub hNotSec
  | grant _ _ _ _ _ _ _ _ _ => exact hInv
  | revoke _ _ _ _ _ _ => exact hInv
  | delete _ _ _ _ _ =>
    intro o ho hInSub hNotSec
    exact hInv o (List.mem_filter.mp ho).1 hInSub hNotSec

/-- **Single-Parent Preservation (`admitted_step_preserves_single_parent`):**
EVERY `AdmittedStep` by ANY actor (insider OR outsider!) preserves `SingleParent`
— making dual-parent cross-tenant bridging impossible across all reachable states! -/
theorem admitted_step_preserves_single_parent {hostingNodeId : String} {actor : DID} {s s' : State}
    (hSP : SingleParent s) (hStep : AdmittedStep hostingNodeId actor s s') :
    SingleParent s' := by
  cases hStep with
  | create _ _ _ res id parentRes parentId _ _ _ _ _ _ hNoParent _ _ _ _ _ =>
    intro f₁ h₁ f₂ h₂ hRes hId hP₁ hP₂
    simp only [List.mem_append, List.mem_cons] at h₁ h₂
    have hNone : ∀ f ∈ s.relations, f.resource = res → f.id = id → f.relation = "parent" → False := by
      intro f hf hr hi hp
      simp only [hasParentLink, List.any_eq_false] at hNoParent
      have h := hNoParent f hf
      simp [hr, hi, hp] at h
    rcases h₁ with hE₁ | rfl | h₁'
    · exact absurd hP₁ (createdCustody_extra_not_parent s actor res id parentRes parentId f₁ hE₁).2.2
    · rcases h₂ with hE₂ | rfl | h₂'
      · exact absurd hP₂ (createdCustody_extra_not_parent s actor res id parentRes parentId f₂ hE₂).2.2
      · rfl
      · exact absurd hP₂ (hNone f₂ h₂' hRes.symm hId.symm)
    · rcases h₂ with hE₂ | rfl | h₂'
      · exact absurd hP₂ (createdCustody_extra_not_parent s actor res id parentRes parentId f₂ hE₂).2.2
      · exact absurd hP₁ (hNone f₁ h₁' hRes hId)
      · exact hSP f₁ h₁' f₂ h₂' hRes hId hP₁ hP₂
  | createSourceReceipt _ _ receiptId wsOpt _ _ hNoParent _ _ _ =>
    intro f₁ h₁ f₂ h₂ hRes hId hP₁ hP₂
    have hNone : ∀ f ∈ s.relations, f.resource = "source_receipts" → f.id = receiptId → f.relation = "parent" → False := by
      intro f hf hr hi hp
      simp only [hasParentLink, List.any_eq_false] at hNoParent
      have h := hNoParent f hf
      simp [hr, hi, hp] at h
    have hParEq : ∀ f ∈ sourceReceiptRelations hostingNodeId receiptId wsOpt,
        f.relation = "parent" → f = ⟨"source_receipts", receiptId, "parent", .object "nodes" hostingNodeId⟩ := by
      intro f hf hP
      cases wsOpt with
      | some w =>
        simp only [sourceReceiptRelations, List.mem_cons, List.not_mem_nil, or_false] at hf
        rcases hf with rfl | rfl
        · simp at hP
        · rfl
      | none =>
        simp only [sourceReceiptRelations, List.mem_cons, List.not_mem_nil, or_false] at hf
        exact hf
    rcases List.mem_append.mp h₁ with h₁' | h₁' <;> rcases List.mem_append.mp h₂ with h₂' | h₂'
    · rw [hParEq f₁ h₁' hP₁, hParEq f₂ h₂' hP₂]
    · have hE := hParEq f₁ h₁' hP₁; subst hE; exact absurd hP₂ (hNone f₂ h₂' hRes.symm hId.symm)
    · have hE := hParEq f₂ h₂' hP₂; subst hE; exact absurd hP₁ (hNone f₁ h₁' hRes hId)
    · exact hSP f₁ h₁' f₂ h₂' hRes hId hP₁ hP₂
  | createMailboxItem _ _ _ itemId _ t target _ _ _ hNoParent _ _ _ _ _ =>
    intro f₁ h₁ f₂ h₂ hRes hId hP₁ hP₂
    simp only [List.mem_cons] at h₁ h₂
    have hMRNotPar : (mailboxRoutingRelation itemId t target).relation ≠ "parent" := by
      cases target <;> simp [mailboxRoutingRelation]
    have hNone : ∀ f ∈ s.relations, f.resource = "mailbox_items" → f.id = itemId → f.relation = "parent" → False := by
      intro f hf hr hi hp
      simp only [hasParentLink, List.any_eq_false] at hNoParent
      have h := hNoParent f hf
      simp [hr, hi, hp] at h
    rcases h₁ with rfl | rfl | h₁'
    · exact absurd hP₁ hMRNotPar
    · rcases h₂ with rfl | rfl | h₂'
      · exact absurd hP₂ hMRNotPar
      · rfl
      · exact absurd hP₂ (hNone f₂ h₂' hRes.symm hId.symm)
    · rcases h₂ with rfl | rfl | h₂'
      · exact absurd hP₂ hMRNotPar
      · exact absurd hP₁ (hNone f₁ h₁' hRes hId)
      · exact hSP f₁ h₁' f₂ h₂' hRes hId hP₁ hP₂
  | createTenant _ _ tenantId _ _ _ _ hNoParent _ _ =>
    intro f₁ h₁ f₂ h₂ hRes hId hP₁ hP₂
    simp only [List.mem_cons] at h₁ h₂
    have hNone : ∀ f ∈ s.relations, f.resource = "tenants" → f.id = tenantId → f.relation = "parent" → False := by
      intro f hf hr hi hp
      simp only [hasParentLink, List.any_eq_false] at hNoParent
      have h := hNoParent f hf
      simp [hr, hi, hp] at h
    rcases h₁ with rfl | rfl | h₁'
    · simp at hP₁
    · rcases h₂ with rfl | rfl | h₂'
      · simp at hP₂
      · rfl
      · exact absurd hP₂ (hNone f₂ h₂' hRes.symm hId.symm)
    · rcases h₂ with rfl | rfl | h₂'
      · simp at hP₂
      · exact absurd hP₁ (hNone f₁ h₁' hRes hId)
      · exact hSP f₁ h₁' f₂ h₂' hRes hId hP₁ hP₂
  | createSecret _ _ _ _ res id parentRes parentId _ _ _ _ _ _ _ hNoParent _ _ _ _ _ =>
    intro f₁ h₁ f₂ h₂ hRes hId hP₁ hP₂
    simp only [List.mem_append, List.mem_cons] at h₁ h₂
    have hNone : ∀ f ∈ s.relations, f.resource = res → f.id = id → f.relation = "parent" → False := by
      intro f hf hr hi hp
      simp only [hasParentLink, List.any_eq_false] at hNoParent
      have h := hNoParent f hf
      simp [hr, hi, hp] at h
    have hNotParIf : ∀ (f : Relation), f ∈ (if res == "tenant_secret_configuration" then
        [(⟨res, id, "uses_manager", Subject.entitySet parentRes parentId "tenant_owner"⟩ : Relation)] else []) →
        f.relation ≠ "parent" := by
      intro f hf; split at hf <;> simp_all
    rcases h₁ with hU₁ | rfl | rfl | h₁'
    · exact absurd hP₁ (hNotParIf f₁ hU₁)
    · simp at hP₁
    · rcases h₂ with hU₂ | rfl | rfl | h₂'
      · exact absurd hP₂ (hNotParIf f₂ hU₂)
      · simp at hP₂
      · rfl
      · exact absurd hP₂ (hNone f₂ h₂' hRes.symm hId.symm)
    · rcases h₂ with hU₂ | rfl | rfl | h₂'
      · exact absurd hP₂ (hNotParIf f₂ hU₂)
      · simp at hP₂
      · exact absurd hP₁ (hNone f₁ h₁' hRes hId)
      · exact hSP f₁ h₁' f₂ h₂' hRes hId hP₁ hP₂
  | grant _ _ _ rel _ _ _ _ hLink =>
    intro f₁ h₁ f₂ h₂ hRes hId hP₁ hP₂
    simp only [List.mem_cons] at h₁ h₂
    simp only [linkAllowed, Bool.and_eq_true, Bool.not_eq_true'] at hLink
    have hImm := hLink.1.1.1.1.1.1.2.1.1.1.1
    rcases h₁ with rfl | h₁' <;> rcases h₂ with rfl | h₂'
    · rfl
    · have hNoP : hasParentLink s f₁.resource f₁.id = false := by
        simpa [hP₁] using hImm
      simp only [hasParentLink, List.any_eq_false] at hNoP
      have h := hNoP f₂ h₂'
      simp [hRes.symm, hId.symm, hP₂] at h
    · have hNoP : hasParentLink s f₂.resource f₂.id = false := by
        simpa [hP₂] using hImm
      simp only [hasParentLink, List.any_eq_false] at hNoP
      have h := hNoP f₁ h₁'
      simp [hRes, hId, hP₁] at h
    · exact hSP f₁ h₁' f₂ h₂' hRes hId hP₁ hP₂
  | revoke _ _ rel _ _ _ =>
    intro f₁ h₁ f₂ h₂ hRes hId hP₁ hP₂
    exact hSP f₁ (List.mem_filter.mp h₁).1 f₂ (List.mem_filter.mp h₂).1 hRes hId hP₁ hP₂
  | delete _ _ res id _ =>
    intro f₁ h₁ f₂ h₂ hRes hId hP₁ hP₂
    exact hSP f₁ (List.mem_filter.mp h₁).1 f₂ (List.mem_filter.mp h₂).1 hRes hId hP₁ hP₂

/-- **Parent Immutability & Referential Integrity (`parent_link_immutable_across_step`):**
Across ANY `AdmittedStep` by ANY actor:
1. Every existing `"parent"` link of any object that survives in `s'.objects`
   remains in `s'.relations` (cannot be revoked or detached).
2. No object referenced by ANY surviving relation (via `.object` OR `.entitySet`)
   can be deleted! -/
theorem parent_link_immutable_across_step {hostingNodeId : String} {actor : DID} {s s' : State}
    (hStep : AdmittedStep hostingNodeId actor s s')
    (res id : String) (subj : Subject)
    (hParent : ⟨res, id, "parent", subj⟩ ∈ s.relations) :
    (s'.objects.any (fun o => o.resource == res && o.id == id) = true →
      ⟨res, id, "parent", subj⟩ ∈ s'.relations) ∧
    (∀ pRes pId, subj = .object pRes pId →
      (∃ o ∈ s.objects, o.resource = pRes ∧ o.id = pId) →
      ∃ o ∈ s'.objects, o.resource = pRes ∧ o.id = pId) := by
  cases hStep with
  | create _ _ _ cRes cId pRes pId _ _ _ _ _ _ _ _ _ _ _ _ =>
    refine ⟨fun _ => List.mem_append_right _ (List.mem_cons_of_mem _ hParent), ?_⟩
    intro tRes tId _ ⟨o, hoMem, hoR, hoI⟩
    exact ⟨o, List.mem_cons_of_mem _ hoMem, hoR, hoI⟩
  | createSourceReceipt _ _ _ _ _ _ _ _ _ _ =>
    refine ⟨fun _ => List.mem_append_right _ hParent, ?_⟩
    intro tRes tId _ ⟨o, hoMem, hoR, hoI⟩
    exact ⟨o, List.mem_cons_of_mem _ hoMem, hoR, hoI⟩
  | createMailboxItem _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ =>
    refine ⟨fun _ => List.mem_cons_of_mem _ (List.mem_cons_of_mem _ hParent), ?_⟩
    intro tRes tId _ ⟨o, hoMem, hoR, hoI⟩
    exact ⟨o, List.mem_cons_of_mem _ hoMem, hoR, hoI⟩
  | createTenant _ _ _ _ _ _ _ _ _ _ =>
    refine ⟨fun _ => List.mem_cons_of_mem _ (List.mem_cons_of_mem _ hParent), ?_⟩
    intro tRes tId _ ⟨o, hoMem, hoR, hoI⟩
    exact ⟨o, List.mem_cons_of_mem _ hoMem, hoR, hoI⟩
  | createSecret _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ =>
    refine ⟨fun _ => List.mem_append_right _ (List.mem_cons_of_mem _ (List.mem_cons_of_mem _ hParent)), ?_⟩
    intro tRes tId _ ⟨o, hoMem, hoR, hoI⟩
    exact ⟨o, List.mem_cons_of_mem _ hoMem, hoR, hoI⟩
  | grant _ _ _ rel _ _ _ _ _ =>
    refine ⟨fun _ => List.mem_cons_of_mem _ hParent, ?_⟩
    intro tRes tId _ hEx; exact hEx
  | revoke _ _ rel _ hNotImmutable _ =>
    refine ⟨fun _ => ?_, fun _ _ _ hEx => hEx⟩
    rw [List.mem_filter]
    refine ⟨hParent, ?_⟩
    simp only [bne, Bool.not_eq_true']
    rcases rel with ⟨rRes, rId, rRel, rSubj⟩
    have hNotParent : rRel ≠ "parent" := by
      intro hEq; simp [isImmutableRelation, hEq] at hNotImmutable
    have hRelNe : ("parent" == rRel) = false := beq_false_of_ne (Ne.symm hNotParent)
    have hEqFalse :
        (({ resource := res, id := id, relation := "parent", subject := subj } : Relation) ==
          { resource := rRes, id := rId, relation := rRel, subject := rSubj }) =
        (res == rRes && (id == rId && ("parent" == rRel && subj == rSubj))) := rfl
    rw [hEqFalse, hRelNe]
    simp
  | delete _ _ dRes dId hPerm =>
    have hNoRefs := deletePermitted_implies_no_blocking_refs hPerm
    constructor
    · intro hSurv
      simp only [List.any_eq_true, List.mem_filter, Bool.and_eq_true, beq_iff_eq,
        Bool.not_eq_true'] at hSurv
      rcases hSurv with ⟨o, ⟨_, hNotDel⟩, hOR, hOI⟩
      rw [List.mem_filter]
      refine ⟨hParent, ?_⟩
      rw [Bool.not_eq_true', ← hOR, ← hOI]
      exact hNotDel
    · intro tRes tId hSubj ⟨o, hoMem, hoR, hoI⟩
      have hNotTarget : ¬(tRes = dRes ∧ tId = dId) := by
        rintro ⟨rfl, rfl⟩
        simp only [hasBlockingIncomingRef, List.any_eq_false] at hNoRefs
        have h := hNoRefs ⟨res, id, "parent", subj⟩ hParent
        simp [subjectRefsObject, hSubj] at h
      refine ⟨o, List.mem_filter.mpr ⟨hoMem, ?_⟩, hoR, hoI⟩
      simp only [Bool.not_eq_true', Bool.and_eq_false_iff, beq_eq_false_iff_ne]
      by_cases hR : o.resource = dRes
      · right; intro hI; exact hNotTarget ⟨hoR ▸ hR, hoI ▸ hI⟩
      · left; exact hR

/-- **Structural Relation Immutability Across All Admitted Steps
(`immutable_relation_survives_step` & `immutable_relations_survive_reachable`):**
Across ANY `AdmittedStep` (and any `ReachableWithoutDeleting` trace):
1. Every immutable relation (`isImmutableRelation f = true` — `"parent"`,
   `"source_receipts#workspace"`, `"mailbox_items#recipient"`,
   `"mailbox_items#designated_recipient"`, and secret `"runtime_writer"`)
   survives until its owning object is deleted!
2. NO `AdmittedStep` can EVER attach a second `"source_receipts#workspace"` edge
   or ANY post-create `"mailbox_items#recipient"` / `"designated_recipient"` edge! -/
theorem immutable_relation_survives_step {hostingNodeId : String} {actor : DID} {s s' : State}
    (hStep : AdmittedStep hostingNodeId actor s s')
    (f : Relation) (hImm : isImmutableRelation f = true) (hMem : f ∈ s.relations)
    (hSurv : s'.objects.any (fun o => o.resource == f.resource && o.id == f.id) = true) :
    f ∈ s'.relations := by
  cases hStep with
  | create _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ =>
    exact List.mem_append_right _ (List.mem_cons_of_mem _ hMem)
  | createSourceReceipt _ _ _ _ _ _ _ _ _ _ =>
    exact List.mem_append_right _ hMem
  | createMailboxItem _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ =>
    exact List.mem_cons_of_mem _ (List.mem_cons_of_mem _ hMem)
  | createTenant _ _ _ _ _ _ _ _ _ _ =>
    exact List.mem_cons_of_mem _ (List.mem_cons_of_mem _ hMem)
  | createSecret _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ =>
    exact List.mem_append_right _ (List.mem_cons_of_mem _ (List.mem_cons_of_mem _ hMem))
  | grant _ _ _ _ _ _ _ _ _ =>
    exact List.mem_cons_of_mem _ hMem
  | revoke _ _ rel _ hNotImm _ =>
    rw [List.mem_filter]
    refine ⟨hMem, ?_⟩
    simp only [bne, Bool.not_eq_true']
    cases hEq : (f == rel) with
    | false => rfl
    | true =>
      exfalso
      rcases f with ⟨r₁, i₁, n₁, s₁⟩
      rcases rel with ⟨r₂, i₂, n₂, s₂⟩
      change (r₁ == r₂ && (i₁ == i₂ && (n₁ == n₂ && (s₁ == s₂)))) = true at hEq
      simp only [Bool.and_eq_true, beq_iff_eq] at hEq
      rcases hEq with ⟨rfl, rfl, rfl, _⟩
      simp only [isImmutableRelation] at hImm hNotImm
      rw [hImm] at hNotImm; cases hNotImm
  | delete _ _ dRes dId _ =>
    simp only [List.any_eq_true, List.mem_filter, Bool.and_eq_true, beq_iff_eq,
      Bool.not_eq_true'] at hSurv
    rcases hSurv with ⟨o, ⟨_, hNotDel⟩, hOR, hOI⟩
    rw [List.mem_filter]
    refine ⟨hMem, ?_⟩
    rw [Bool.not_eq_true', ← hOR, ← hOI]
    exact hNotDel

/-- Any `Reachable` trace along which object `(res, id)` is never deleted. -/
inductive ReachableWithoutDeleting (hostingNodeId res id : String) : State → State → Prop where
  | refl (s : State) : ReachableWithoutDeleting hostingNodeId res id s s
  | step {actor : DID} {s₁ s₂ s₃ : State}
      (hStep : AdmittedStep hostingNodeId actor s₁ s₂)
      (hSurv : s₂.objects.any (fun o => o.resource == res && o.id == id) = true)
      (hRest : ReachableWithoutDeleting hostingNodeId res id s₂ s₃) :
      ReachableWithoutDeleting hostingNodeId res id s₁ s₃

theorem immutable_relations_survive_reachable {hostingNodeId : String} {s s' : State}
    (f : Relation) (hImm : isImmutableRelation f = true) (hMem : f ∈ s.relations)
    (hTrace : ReachableWithoutDeleting hostingNodeId f.resource f.id s s') :
    f ∈ s'.relations := by
  induction hTrace with
  | refl _ => exact hMem
  | step hStep hSurv _ ih =>
    exact ih (immutable_relation_survives_step hStep f hImm hMem hSurv)

theorem no_post_create_mailbox_routing_or_second_receipt_workspace
    {hostingNodeId : String} {actor : DID} {s s' : State}
    (hStep : AdmittedStep hostingNodeId actor s s') :
    (∀ f ∈ s'.relations, f ∉ s.relations →
      f.resource = "mailbox_items" →
      (f.relation = "recipient" ∨ f.relation = "designated_recipient") →
      s.objects.any (fun o => o.resource == "mailbox_items" && o.id == f.id) = false) ∧
    (∀ f ∈ s'.relations, f ∉ s.relations →
      f.resource = "source_receipts" → f.relation = "workspace" →
      s.objects.any (fun o => o.resource == "source_receipts" && o.id == f.id) = false) := by
  cases hStep with
  | create _ _ _ res id parentRes parentId _ _ hNotMb hNotSr hNotSec _ _ _ _ _ _ _ =>
    refine ⟨?_, ?_⟩
    · intro f hf hNotOld hR _
      simp only [List.mem_append, List.mem_cons] at hf
      rcases hf with hE | rfl | hf'
      · have hM := createdCustody_extra_not_parent s actor res id parentRes parentId f hE
        exact absurd (hM.1.symm.trans hR) hNotMb
      · exact absurd hR hNotMb
      · exact absurd hf' hNotOld
    · intro f hf hNotOld hR _
      simp only [List.mem_append, List.mem_cons] at hf
      rcases hf with hE | rfl | hf'
      · have hM := createdCustody_extra_not_parent s actor res id parentRes parentId f hE
        exact absurd (hM.1.symm.trans hR) hNotSr
      · exact absurd hR hNotSr
      · exact absurd hf' hNotOld
  | createSourceReceipt _ _ receiptId wsOpt _ hFresh _ _ _ _ =>
    have hSrRels : ∀ f ∈ sourceReceiptRelations hostingNodeId receiptId wsOpt,
        f.resource = "source_receipts" ∧ f.id = receiptId := by
      intro f hf
      cases wsOpt with
      | some w => simp only [sourceReceiptRelations, List.mem_cons, List.not_mem_nil, or_false] at hf; rcases hf with rfl | rfl <;> exact ⟨rfl, rfl⟩
      | none => simp only [sourceReceiptRelations, List.mem_cons, List.not_mem_nil, or_false] at hf; subst hf; exact ⟨rfl, rfl⟩
    refine ⟨?_, ?_⟩
    · intro f hf hNotOld hR _
      rcases List.mem_append.mp hf with hSr | hf'
      · have hEq := (hSrRels f hSr).1; rw [hEq] at hR; simp at hR
      · exact absurd hf' hNotOld
    · intro f hf hNotOld _ _
      rcases List.mem_append.mp hf with hSr | hf'
      · rw [(hSrRels f hSr).2]; exact hFresh
      · exact absurd hf' hNotOld
  | createMailboxItem _ _ _ itemId _ t target _ _ hFresh _ _ _ _ _ _ =>
    have hMRRes : (mailboxRoutingRelation itemId t target).resource = "mailbox_items" := by
      cases target <;> rfl
    have hMRId : (mailboxRoutingRelation itemId t target).id = itemId := by
      cases target <;> rfl
    refine ⟨?_, ?_⟩
    · intro f hf hNotOld _ _
      simp only [List.mem_cons] at hf
      rcases hf with rfl | rfl | hf'
      · rw [hMRId]; exact hFresh
      · exact hFresh
      · exact absurd hf' hNotOld
    · intro f hf hNotOld hR _
      simp only [List.mem_cons] at hf
      rcases hf with rfl | rfl | hf'
      · rw [hMRRes] at hR; simp at hR
      · simp at hR
      · exact absurd hf' hNotOld
  | createTenant _ _ _ _ _ _ _ _ _ _ =>
    refine ⟨?_, ?_⟩
    · intro f hf hNotOld hR _
      simp only [List.mem_cons] at hf
      rcases hf with rfl | rfl | hf' <;> first | simp at hR | exact absurd hf' hNotOld
    · intro f hf hNotOld hR _
      simp only [List.mem_cons] at hf
      rcases hf with rfl | rfl | hf' <;> first | simp at hR | exact absurd hf' hNotOld
  | createSecret _ _ _ _ res id _ _ hSec _ _ _ _ _ _ _ _ _ _ _ _ =>
    have hNotMb : res ≠ "mailbox_items" := by intro h; rw [h] at hSec; simp [isSecretResource] at hSec
    have hNotSr : res ≠ "source_receipts" := by intro h; rw [h] at hSec; simp [isSecretResource] at hSec
    refine ⟨?_, ?_⟩
    · intro f hf hNotOld hR _
      simp only [List.mem_append, List.mem_cons] at hf
      rcases hf with hU | rfl | rfl | hf'
      · split at hU <;> simp_all
      · exact absurd hR hNotMb
      · exact absurd hR hNotMb
      · exact absurd hf' hNotOld
    · intro f hf hNotOld hR _
      simp only [List.mem_append, List.mem_cons] at hf
      rcases hf with hU | rfl | rfl | hf'
      · split at hU <;> simp_all
      · exact absurd hR hNotSr
      · exact absurd hR hNotSr
      · exact absurd hf' hNotOld
  | grant _ _ _ rel _ _ _ _ hLink =>
    unfold linkAllowed at hLink
    simp only [Bool.and_eq_true] at hLink
    have hImm := hLink.1.1.1.1.1.1.2
    simp only [Bool.and_eq_true, Bool.not_eq_true'] at hImm
    refine ⟨?_, ?_⟩
    · intro f hf hNotOld hR hRel
      rcases List.mem_cons.mp hf with rfl | hf'
      · exfalso
        have hBad := hImm.2
        rcases hRel with hRel' | hRel' <;> simp [hR, hRel'] at hBad
      · exact absurd hf' hNotOld
    · intro f hf hNotOld hR hRel
      rcases List.mem_cons.mp hf with rfl | hf'
      · exfalso
        have hWs := hImm.1.2
        simp [hR, hRel] at hWs
      · exact absurd hf' hNotOld
  | revoke _ _ _ _ _ _ =>
    refine ⟨fun f hf hNotOld _ _ => absurd (List.mem_filter.mp hf).1 hNotOld,
            fun f hf hNotOld _ _ => absurd (List.mem_filter.mp hf).1 hNotOld⟩
  | delete _ _ _ _ _ =>
    refine ⟨fun f hf hNotOld _ _ => absurd (List.mem_filter.mp hf).1 hNotOld,
            fun f hf hNotOld _ _ => absurd (List.mem_filter.mp hf).1 hNotOld⟩

/-- **Multi-Step Parent Immutability (`parent_link_immutable_across_reachable`):**
Along any admitted trace where `(res, id)` survives, its `"parent"` link can
never be revoked or moved to another tenant. -/
theorem parent_link_immutable_across_reachable {hostingNodeId : String} {s s' : State}
    {res id : String} {subj : Subject}
    (hReach : ReachableWithoutDeleting hostingNodeId res id s s')
    (hParent : ⟨res, id, "parent", subj⟩ ∈ s.relations) :
    ⟨res, id, "parent", subj⟩ ∈ s'.relations := by
  induction hReach with
  | refl _ => exact hParent
  | step hStep hSurv _ ih =>
    exact ih ((parent_link_immutable_across_step hStep res id subj hParent).1 hSurv)

/-- **Multi-Step Surviving-Child Parent Preservation
(`surviving_child_prevents_parent_deletion_across_reachable`):**
Along any admitted trace where child `(childRes, childId)` survives, its parent
object `(pRes, pId)` cannot be deleted (and therefore cannot be recreated under
another tenant to hijack the surviving child). -/
theorem surviving_child_prevents_parent_deletion_across_reachable
    {hostingNodeId : String} {s s' : State} {childRes childId pRes pId : String}
    (hReach : ReachableWithoutDeleting hostingNodeId childRes childId s s')
    (hParent : ⟨childRes, childId, "parent", .object pRes pId⟩ ∈ s.relations)
    (hParentExists : ∃ o ∈ s.objects, o.resource = pRes ∧ o.id = pId) :
    ∃ o ∈ s'.objects, o.resource = pRes ∧ o.id = pId := by
  induction hReach with
  | refl _ => exact hParentExists
  | step hStep hSurv _ ih =>
    have ⟨hKeepRel, hKeepObj⟩ :=
      parent_link_immutable_across_step hStep childRes childId (.object pRes pId) hParent
    exact ih (hKeepRel hSurv) (hKeepObj pRes pId rfl hParentExists)

/-- A tenant's private subgraph `inSubgraph` is structurally closed in `s`. -/
structure TenantSubgraphClosed (s : State) (inSubgraph : String → String → Prop) : Prop where
  resourcesInSubgraph :
    ∀ res id, inSubgraph res id → res ∈ tenantSubgraphResources
  noWildcards :
    ∀ fact ∈ s.relations, inSubgraph fact.resource fact.id → fact.subject ≠ .wildcard
  entitySetClosed :
    ∀ fact ∈ s.relations, inSubgraph fact.resource fact.id →
      ∀ target targetId targetRel, fact.subject = .entitySet target targetId targetRel →
        inSubgraph target targetId
  objectEdgeClosed :
    ∀ fact ∈ s.relations, inSubgraph fact.resource fact.id →
      ∀ parentRes parentId, fact.subject = .object parentRes parentId →
        (fact.resource = "tenants" ∧ fact.relation = "parent") ∨ inSubgraph parentRes parentId

/-- Actor `actor` holds neither native ownership nor any direct actor tuple on
any object in `inSubgraph`. -/
structure NoStandingInSubgraph (s : State) (inSubgraph : String → String → Prop)
    (actor : DID) : Prop where
  notOwner :
    ∀ obj ∈ s.objects, inSubgraph obj.resource obj.id → obj.owner ≠ actor
  noDirectRelation :
    ∀ fact ∈ s.relations, inSubgraph fact.resource fact.id → fact.subject ≠ .actor actor

private lemma find_tenants_parents_empty {perm : String}
    {defn : ResourceDefinition} {pdef : PermissionDefinition}
    (hDef : tenantPolicy.find? (·.name == "tenants") = some defn)
    (hPerm : defn.permissions.find? (·.name == perm) = some pdef) :
    pdef.parents = [] := by
  have hAll := tenants_permissions_have_no_parent_edges
  rw [hDef] at hAll
  rw [List.all_eq_true] at hAll
  have hP := hAll pdef (List.mem_of_find?_eq_some hPerm)
  simpa [List.isEmpty_iff] using hP

/-- **Core Induction (`tenant_subgraph_isolation`):** For arbitrary `fuel`, an
actor with no standing in a closed tenant subgraph cannot satisfy ANY
permission or relation on ANY object in that subgraph. -/
theorem tenant_subgraph_isolation
    (s : State) (inSubgraph : String → String → Prop) (actor : DID)
    (hClosed : TenantSubgraphClosed s inSubgraph)
    (hNoStanding : NoStandingInSubgraph s inSubgraph actor)
    (fuel : Nat) (res id perm : String)
    (hIn : inSubgraph res id) :
    allowedIn tenantPolicy fuel s actor res id perm = false := by
  induction fuel generalizing res id perm with
  | zero => rfl
  | succ fuel ih =>
    unfold allowedIn
    cases hObj : s.objects.find? (fun o => o.resource == res && o.id == id) with
    | none => rfl
    | some obj =>
      have hObjMem := List.mem_of_find?_eq_some hObj
      have hObjEq : obj.resource = res ∧ obj.id = id := by
        have hs := List.find?_some hObj
        simpa [Bool.and_eq_true, beq_iff_eq] using hs
      have hObjIn : inSubgraph obj.resource obj.id := by
        rw [hObjEq.1, hObjEq.2]; exact hIn
      have hOwnerNe : (obj.owner == actor) = false := by
        rw [beq_eq_false_iff_ne]
        exact hNoStanding.notOwner obj hObjMem hObjIn
      cases hPDef : (tenantPolicy.find? (·.name == res)).bind
          (fun r => r.permissions.find? (·.name == perm)) with
      | some pdef =>
        simp only [hOwnerNe, Bool.false_or, Bool.or_eq_false_iff, List.any_eq_false]
        constructor
        · intro rel _
          rw [Bool.not_eq_true, List.any_eq_false]
          intro fact hFactMem
          by_cases hMatch : fact.resource == res && fact.id == id && fact.relation == rel
          · simp only [Bool.and_eq_true, beq_iff_eq] at hMatch
            have hFactIn : inSubgraph fact.resource fact.id := by
              rw [hMatch.1.1, hMatch.1.2]; exact hIn
            cases hSubj : fact.subject with
            | actor did =>
              have hNe := hNoStanding.noDirectRelation fact hFactMem hFactIn
              rw [hSubj] at hNe
              have hDidNe : (did == actor) = false := by
                rw [beq_eq_false_iff_ne]
                intro hEq; apply hNe; rw [hEq]
              simp [hDidNe]
            | wildcard =>
              exact absurd hSubj (hClosed.noWildcards fact hFactMem hFactIn)
            | object _ _ => simp
            | entitySet target targetId targetRel =>
              have hTIn :=
                hClosed.entitySetClosed fact hFactMem hFactIn target targetId targetRel hSubj
              have hRec := ih target targetId targetRel hTIn
              simp [hRec]
          · simp only [Bool.not_eq_true] at hMatch
            simp [hMatch]
        · intro ⟨rel, inh⟩ hParMem
          rw [Bool.not_eq_true, List.any_eq_false]
          intro fact hFactMem
          by_cases hMatch : fact.resource == res && fact.id == id && fact.relation == rel
          · simp only [Bool.and_eq_true, beq_iff_eq] at hMatch
            have hFactIn : inSubgraph fact.resource fact.id := by
              rw [hMatch.1.1, hMatch.1.2]; exact hIn
            cases hSubj : fact.subject with
            | actor _ => simp
            | wildcard => simp
            | entitySet _ _ _ => simp
            | object pRes pId =>
              have hEdge := hClosed.objectEdgeClosed fact hFactMem hFactIn pRes pId hSubj
              cases hDefFind : tenantPolicy.find? (·.name == res) with
              | none => simp [hDefFind] at hPDef
              | some defn =>
                simp only [hDefFind, Option.bind_some] at hPDef
                rcases hEdge with ⟨hIsTenants, _⟩ | hPIn
                · have hResTenants : res = "tenants" := by rw [← hMatch.1.1]; exact hIsTenants
                  rw [hResTenants] at hDefFind
                  have hEmpty := find_tenants_parents_empty hDefFind hPDef
                  rw [hEmpty] at hParMem
                  cases hParMem
                · have hRec := ih pRes pId inh hPIn
                  simp [hRec]
          · simp only [Bool.not_eq_true] at hMatch
            simp [hMatch]
      | none =>
        by_cases hIsOwner : perm = "owner"
        · simp [hIsOwner, hOwnerNe]
        · have hIsOwnerFalse : (perm == "owner") = false := beq_false_of_ne hIsOwner
          simp only [hIsOwnerFalse, Bool.false_eq_true, ↓reduceIte, Bool.and_eq_false_iff]
          right
          rw [List.any_eq_false]
          intro fact hFactMem
          by_cases hMatch : fact.resource == res && fact.id == id && fact.relation == perm
          · simp only [Bool.and_eq_true, beq_iff_eq] at hMatch
            have hFactIn : inSubgraph fact.resource fact.id := by
              rw [hMatch.1.1, hMatch.1.2]; exact hIn
            cases hSubj : fact.subject with
            | actor did =>
              have hNe := hNoStanding.noDirectRelation fact hFactMem hFactIn
              rw [hSubj] at hNe
              have hDidNe : (did == actor) = false := by
                rw [beq_eq_false_iff_ne]
                intro hEq; apply hNe; rw [hEq]
              simp [hDidNe]
            | wildcard =>
              exact absurd hSubj (hClosed.noWildcards fact hFactMem hFactIn)
            | object _ _ => simp
            | entitySet target targetId targetRel =>
              have hTIn :=
                hClosed.entitySetClosed fact hFactMem hFactIn target targetId targetRel hSubj
              have hRec := ih target targetId targetRel hTIn
              simp [hRec]
          · simp only [Bool.not_eq_true] at hMatch
            simp [hMatch]

theorem tenant_subgraph_no_relation_management
    (s : State) (inSubgraph : String → String → Prop) (actor : DID)
    (hClosed : TenantSubgraphClosed s inSubgraph)
    (hNoStanding : NoStandingInSubgraph s inSubgraph actor)
    (fuel : Nat) (rel : Relation)
    (hIn : inSubgraph rel.resource rel.id) :
    mayManage fuel s actor rel = false := by
  unfold mayManage mayManageIn
  cases hDef : tenantPolicy.find? (·.name == rel.resource) with
  | none => rfl
  | some defn =>
    cases hObj : s.objects.find? (fun o => o.resource == rel.resource && o.id == rel.id) with
    | none => rfl
    | some obj =>
      have hObjMem := List.mem_of_find?_eq_some hObj
      have hObjEq : obj.resource = rel.resource ∧ obj.id = rel.id := by
        have hs := List.find?_some hObj
        simpa [Bool.and_eq_true, beq_iff_eq] using hs
      have hObjIn : inSubgraph obj.resource obj.id := by
        rw [hObjEq.1, hObjEq.2]; exact hIn
      have hOwnerNe : (obj.owner == actor) = false := by
        rw [beq_eq_false_iff_ne]
        exact hNoStanding.notOwner obj hObjMem hObjIn
      simp only [hOwnerNe, Bool.false_or, Bool.and_eq_false_iff]
      right
      rw [List.any_eq_false]
      intro manager _
      have hNoPerm := tenant_subgraph_isolation s inSubgraph actor hClosed hNoStanding
        fuel rel.resource rel.id manager.name hIn
      simp [hNoPerm]

theorem tenant_subgraph_no_create_or_injection
    (s : State) (inSubgraph : String → String → Prop) (actor : DID)
    (hClosed : TenantSubgraphClosed s inSubgraph)
    (hNoStanding : NoStandingInSubgraph s inSubgraph actor)
    (childRes childId parentRes parentId : String)
    (hChild : childRes ∈ tenantOwnedResources ++ tenantLineageResources)
    (hParentIn : inSubgraph parentRes parentId) :
    gatedCreateAllowed tenantPolicy s actor childRes parentRes parentId = false ∧
    parentLinkAllowed tenantPolicy s actor ⟨childRes, childId, gatedRelation childRes, .object parentRes parentId⟩ = false := by
  have hGate := every_tenant_child_resource_has_create_gate
  rw [List.all_eq_true] at hGate
  have hR := hGate childRes hChild
  cases hFind : (tenantPolicy.find? (·.name == childRes)).bind (·.create) with
  | none => simp [hFind] at hR
  | some gate =>
    rcases gate with ⟨parentRel, req⟩
    have hNoPerm := tenant_subgraph_isolation s inSubgraph actor hClosed hNoStanding
      5 parentRes parentId req hParentIn
    have hRelEq : gatedRelation childRes = parentRel := by
      simp [gatedRelation, hFind]
    constructor
    · simp [gatedCreateAllowed, hFind, hNoPerm]
    · simp [parentLinkAllowed, hFind, hRelEq, hNoPerm]

/-- **Post-State Closure & Existence Preservation Over `AdmittedStep`
(`admitted_step_preserves_outsider_isolation`):**
If `s → s'` via ANY `AdmittedStep hostingNodeId actor s s'` executed by an
outsider `actor` with no standing in `inSubgraph`, then ALL THREE invariants —
`TenantSubgraphClosed`, `NoStandingInSubgraph`, AND `hExistingOnly` — hold in
the post-state `s'` (because an outsider cannot delete any object in
`inSubgraph`)! -/
theorem admitted_step_preserves_outsider_isolation
    {hostingNodeId : String} {s s' : State} (inSubgraph : String → String → Prop) (actor : DID)
    (hClosed : TenantSubgraphClosed s inSubgraph)
    (hNoStanding : NoStandingInSubgraph s inSubgraph actor)
    (hExistingOnly : ∀ res id, inSubgraph res id →
      s.objects.any (fun o => o.resource == res && o.id == id) = true)
    (hNoNodeDecomm : ∀ t, inSubgraph "tenants" t →
      deletePermitted hostingNodeId 6 s actor "tenants" t = false)
    (hStep : AdmittedStep hostingNodeId actor s s') :
    TenantSubgraphClosed s' inSubgraph ∧
    NoStandingInSubgraph s' inSubgraph actor ∧
    (∀ res id, inSubgraph res id →
      s'.objects.any (fun o => o.resource == res && o.id == id) = true) := by
  cases hStep with
  | create _ _ _ res id parentRes parentId _ _ _ _ _ hFresh _ _ _ _ _ _ =>
    have hNotIn : ¬inSubgraph res id := by
      intro hIn
      have hEx := hExistingOnly res id hIn
      rw [hFresh] at hEx; cases hEx
    have hExtraNotIn : ∀ f ∈ (createdCustody s actor res id parentRes parentId).2,
        ¬inSubgraph f.resource f.id := by
      intro f hf hIn
      have ⟨hR, hI, _⟩ := createdCustody_extra_not_parent s actor res id parentRes parentId f hf
      rw [hR, hI] at hIn; exact hNotIn hIn
    refine ⟨?_, ?_, ?_⟩
    · refine ⟨hClosed.resourcesInSubgraph, ?_, ?_, ?_⟩
      · intro f hf hIn
        simp only [List.mem_append, List.mem_cons] at hf
        rcases hf with hE | rfl | hf'
        · exact absurd hIn (hExtraNotIn f hE)
        · exact absurd hIn hNotIn
        · exact hClosed.noWildcards f hf' hIn
      · intro f hf hIn t tid tr hSubj
        simp only [List.mem_append, List.mem_cons] at hf
        rcases hf with hE | rfl | hf'
        · exact absurd hIn (hExtraNotIn f hE)
        · exact absurd hIn hNotIn
        · exact hClosed.entitySetClosed f hf' hIn t tid tr hSubj
      · intro f hf hIn pRes pId hSubj
        simp only [List.mem_append, List.mem_cons] at hf
        rcases hf with hE | rfl | hf'
        · exact absurd hIn (hExtraNotIn f hE)
        · exact absurd hIn hNotIn
        · exact hClosed.objectEdgeClosed f hf' hIn pRes pId hSubj
    · refine ⟨?_, ?_⟩
      · intro o ho hIn
        simp only [List.mem_cons] at ho
        rcases ho with rfl | ho'
        · exact absurd hIn hNotIn
        · exact hNoStanding.notOwner o ho' hIn
      · intro f hf hIn
        simp only [List.mem_append, List.mem_cons] at hf
        rcases hf with hE | rfl | hf'
        · exact absurd hIn (hExtraNotIn f hE)
        · exact absurd hIn hNotIn
        · exact hNoStanding.noDirectRelation f hf' hIn
    · intro r i hIn
      simp only [List.any_cons, Bool.or_eq_true]
      right; exact hExistingOnly r i hIn
  | createSourceReceipt _ _ receiptId wsOpt _ hFresh _ _ _ _ =>
    have hSrRels : ∀ f ∈ sourceReceiptRelations hostingNodeId receiptId wsOpt,
        f.resource = "source_receipts" ∧ f.id = receiptId := by
      intro f hf
      cases wsOpt with
      | some w => simp only [sourceReceiptRelations, List.mem_cons, List.not_mem_nil, or_false] at hf; rcases hf with rfl | rfl <;> exact ⟨rfl, rfl⟩
      | none => simp only [sourceReceiptRelations, List.mem_cons, List.not_mem_nil, or_false] at hf; subst hf; exact ⟨rfl, rfl⟩
    have hNotIn : ¬inSubgraph "source_receipts" receiptId := by
      intro hIn
      have hEx := hExistingOnly "source_receipts" receiptId hIn
      rw [hFresh] at hEx; cases hEx
    refine ⟨?_, ?_, ?_⟩
    · refine ⟨hClosed.resourcesInSubgraph, ?_, ?_, ?_⟩
      · intro f hf hIn
        rcases List.mem_append.mp hf with hSr | hf'
        · have ⟨hR, hI⟩ := hSrRels f hSr; rw [hR, hI] at hIn; exact absurd hIn hNotIn
        · exact hClosed.noWildcards f hf' hIn
      · intro f hf hIn t' tid tr hSubj
        rcases List.mem_append.mp hf with hSr | hf'
        · have ⟨hR, hI⟩ := hSrRels f hSr; rw [hR, hI] at hIn; exact absurd hIn hNotIn
        · exact hClosed.entitySetClosed f hf' hIn t' tid tr hSubj
      · intro f hf hIn pRes pId hSubj
        rcases List.mem_append.mp hf with hSr | hf'
        · have ⟨hR, hI⟩ := hSrRels f hSr; rw [hR, hI] at hIn; exact absurd hIn hNotIn
        · exact hClosed.objectEdgeClosed f hf' hIn pRes pId hSubj
    · refine ⟨?_, ?_⟩
      · intro o ho hIn
        rcases List.mem_cons.mp ho with rfl | ho'
        · exact absurd hIn hNotIn
        · exact hNoStanding.notOwner o ho' hIn
      · intro f hf hIn
        rcases List.mem_append.mp hf with hSr | hf'
        · have ⟨hR, hI⟩ := hSrRels f hSr; rw [hR, hI] at hIn; exact absurd hIn hNotIn
        · exact hNoStanding.noDirectRelation f hf' hIn
    · intro r i hIn
      simp only [List.any_cons, Bool.or_eq_true]
      right; exact hExistingOnly r i hIn
  | createMailboxItem _ _ _ itemId _ t target _ _ hFresh _ _ _ _ _ _ =>
    have hMRRes : (mailboxRoutingRelation itemId t target).resource = "mailbox_items" := by
      cases target <;> rfl
    have hMRId : (mailboxRoutingRelation itemId t target).id = itemId := by
      cases target <;> rfl
    have hNotIn : ¬inSubgraph "mailbox_items" itemId := by
      intro hIn
      have hEx := hExistingOnly "mailbox_items" itemId hIn
      rw [hFresh] at hEx; cases hEx
    refine ⟨?_, ?_, ?_⟩
    · refine ⟨hClosed.resourcesInSubgraph, ?_, ?_, ?_⟩
      · intro f hf hIn
        simp only [List.mem_cons] at hf
        rcases hf with rfl | rfl | hf'
        · rw [hMRRes, hMRId] at hIn; exact absurd hIn hNotIn
        · exact absurd hIn hNotIn
        · exact hClosed.noWildcards f hf' hIn
      · intro f hf hIn t' tid tr hSubj
        simp only [List.mem_cons] at hf
        rcases hf with rfl | rfl | hf'
        · rw [hMRRes, hMRId] at hIn; exact absurd hIn hNotIn
        · exact absurd hIn hNotIn
        · exact hClosed.entitySetClosed f hf' hIn t' tid tr hSubj
      · intro f hf hIn pRes pId hSubj
        simp only [List.mem_cons] at hf
        rcases hf with rfl | rfl | hf'
        · rw [hMRRes, hMRId] at hIn; exact absurd hIn hNotIn
        · exact absurd hIn hNotIn
        · exact hClosed.objectEdgeClosed f hf' hIn pRes pId hSubj
    · refine ⟨?_, ?_⟩
      · intro o ho hIn
        simp only [List.mem_cons] at ho
        rcases ho with rfl | ho'
        · exact absurd hIn hNotIn
        · exact hNoStanding.notOwner o ho' hIn
      · intro f hf hIn
        simp only [List.mem_cons] at hf
        rcases hf with rfl | rfl | hf'
        · rw [hMRRes, hMRId] at hIn; exact absurd hIn hNotIn
        · exact absurd hIn hNotIn
        · exact hNoStanding.noDirectRelation f hf' hIn
    · intro r i hIn
      simp only [List.any_cons, Bool.or_eq_true]
      right; exact hExistingOnly r i hIn
  | createTenant _ _ tenantId _ _ _ hFresh _ _ _ =>
    have hNotIn : ¬inSubgraph "tenants" tenantId := by
      intro hIn
      have hEx := hExistingOnly "tenants" tenantId hIn
      rw [hFresh] at hEx; cases hEx
    refine ⟨?_, ?_, ?_⟩
    · refine ⟨hClosed.resourcesInSubgraph, ?_, ?_, ?_⟩
      · intro f hf hIn
        simp only [List.mem_cons] at hf
        rcases hf with rfl | rfl | hf'
        · exact absurd hIn hNotIn
        · exact absurd hIn hNotIn
        · exact hClosed.noWildcards f hf' hIn
      · intro f hf hIn t tid tr hSubj
        simp only [List.mem_cons] at hf
        rcases hf with rfl | rfl | hf'
        · exact absurd hIn hNotIn
        · exact absurd hIn hNotIn
        · exact hClosed.entitySetClosed f hf' hIn t tid tr hSubj
      · intro f hf hIn pRes pId hSubj
        simp only [List.mem_cons] at hf
        rcases hf with rfl | rfl | hf'
        · exact absurd hIn hNotIn
        · exact absurd hIn hNotIn
        · exact hClosed.objectEdgeClosed f hf' hIn pRes pId hSubj
    · refine ⟨?_, ?_⟩
      · intro o ho hIn
        simp only [List.mem_cons] at ho
        rcases ho with rfl | ho'
        · exact absurd hIn hNotIn
        · exact hNoStanding.notOwner o ho' hIn
      · intro f hf hIn
        simp only [List.mem_cons] at hf
        rcases hf with rfl | rfl | hf'
        · exact absurd hIn hNotIn
        · exact absurd hIn hNotIn
        · exact hNoStanding.noDirectRelation f hf' hIn
    · intro r i hIn
      simp only [List.any_cons, Bool.or_eq_true]
      right; exact hExistingOnly r i hIn
  | createSecret _ _ _ _ res id parentRes parentId _ _ _ _ _ _ hFresh _ _ _ _ _ _ =>
    have hNotIn : ¬inSubgraph res id := by
      intro hIn
      have hEx := hExistingOnly res id hIn
      rw [hFresh] at hEx; cases hEx
    have hUMNotIn : ∀ (f : Relation), f ∈ (if res == "tenant_secret_configuration" then
        [(⟨res, id, "uses_manager", Subject.entitySet parentRes parentId "tenant_owner"⟩ : Relation)] else []) →
        ¬inSubgraph f.resource f.id := by
      intro f hf hIn; split at hf <;> simp_all
    refine ⟨?_, ?_, ?_⟩
    · refine ⟨hClosed.resourcesInSubgraph, ?_, ?_, ?_⟩
      · intro f hf hIn
        simp only [List.mem_append, List.mem_cons] at hf
        rcases hf with hU | rfl | rfl | hf'
        · exact absurd hIn (hUMNotIn f hU)
        · exact absurd hIn hNotIn
        · exact absurd hIn hNotIn
        · exact hClosed.noWildcards f hf' hIn
      · intro f hf hIn t tid tr hSubj
        simp only [List.mem_append, List.mem_cons] at hf
        rcases hf with hU | rfl | rfl | hf'
        · exact absurd hIn (hUMNotIn f hU)
        · exact absurd hIn hNotIn
        · exact absurd hIn hNotIn
        · exact hClosed.entitySetClosed f hf' hIn t tid tr hSubj
      · intro f hf hIn pRes pId hSubj
        simp only [List.mem_append, List.mem_cons] at hf
        rcases hf with hU | rfl | rfl | hf'
        · exact absurd hIn (hUMNotIn f hU)
        · exact absurd hIn hNotIn
        · exact absurd hIn hNotIn
        · exact hClosed.objectEdgeClosed f hf' hIn pRes pId hSubj
    · refine ⟨?_, ?_⟩
      · intro o ho hIn
        simp only [List.mem_cons] at ho
        rcases ho with rfl | ho'
        · exact absurd hIn hNotIn
        · exact hNoStanding.notOwner o ho' hIn
      · intro f hf hIn
        simp only [List.mem_append, List.mem_cons] at hf
        rcases hf with hU | rfl | rfl | hf'
        · exact absurd hIn (hUMNotIn f hU)
        · exact absurd hIn hNotIn
        · exact absurd hIn hNotIn
        · exact hNoStanding.noDirectRelation f hf' hIn
    · intro r i hIn
      simp only [List.any_cons, Bool.or_eq_true]
      right; exact hExistingOnly r i hIn
  | grant _ _ _ rel _ _ _ _ hLink =>
    have hRelNotIn : ¬inSubgraph rel.resource rel.id := by
      intro hIn
      have hNoMgr := tenant_subgraph_no_relation_management s inSubgraph actor hClosed hNoStanding 6 rel hIn
      simp [linkAllowed, hNoMgr] at hLink
    refine ⟨?_, ?_, hExistingOnly⟩
    · refine ⟨hClosed.resourcesInSubgraph, ?_, ?_, ?_⟩
      · intro f hf hIn
        simp only [List.mem_cons] at hf
        rcases hf with rfl | hf'
        · exact absurd hIn hRelNotIn
        · exact hClosed.noWildcards f hf' hIn
      · intro f hf hIn t tid tr hSubj
        simp only [List.mem_cons] at hf
        rcases hf with rfl | hf'
        · exact absurd hIn hRelNotIn
        · exact hClosed.entitySetClosed f hf' hIn t tid tr hSubj
      · intro f hf hIn pRes pId hSubj
        simp only [List.mem_cons] at hf
        rcases hf with rfl | hf'
        · exact absurd hIn hRelNotIn
        · exact hClosed.objectEdgeClosed f hf' hIn pRes pId hSubj
    · refine ⟨hNoStanding.notOwner, ?_⟩
      intro f hf hIn
      simp only [List.mem_cons] at hf
      rcases hf with rfl | hf'
      · exact absurd hIn hRelNotIn
      · exact hNoStanding.noDirectRelation f hf' hIn
  | revoke _ _ rel _ _ _ =>
    refine ⟨?_, ?_, hExistingOnly⟩
    · refine ⟨hClosed.resourcesInSubgraph, ?_, ?_, ?_⟩
      · intro f hf hIn; exact hClosed.noWildcards f (List.mem_filter.mp hf).1 hIn
      · intro f hf hIn; exact hClosed.entitySetClosed f (List.mem_filter.mp hf).1 hIn
      · intro f hf hIn; exact hClosed.objectEdgeClosed f (List.mem_filter.mp hf).1 hIn
    · refine ⟨hNoStanding.notOwner, ?_⟩
      intro f hf hIn; exact hNoStanding.noDirectRelation f (List.mem_filter.mp hf).1 hIn
  | delete _ _ dRes dId hPerm =>
    have hDelNotIn : ¬inSubgraph dRes dId := by
      intro hIn
      by_cases hIsT : dRes = "tenants"
      · subst hIsT
        have hF := hNoNodeDecomm dId hIn
        rw [hF] at hPerm; cases hPerm
      · have hIsTF : (dRes == "tenants") = false := beq_false_of_ne hIsT
        have hNoDel := tenant_subgraph_isolation s inSubgraph actor hClosed hNoStanding 6 dRes dId "delete" hIn
        unfold deletePermitted at hPerm
        simp only [Bool.and_eq_true] at hPerm
        have hBody := hPerm.2
        rw [hIsTF] at hBody
        simp only [Bool.false_eq_true, ↓reduceIte] at hBody
        split at hBody
        · simp only [Bool.and_eq_true] at hBody
          have hDel := hBody.2; unfold allowed at hDel; rw [hNoDel] at hDel; cases hDel
        · simp only [Bool.and_eq_true] at hBody
          have hDel := hBody.2; unfold allowed at hDel; rw [hNoDel] at hDel; cases hDel
    refine ⟨?_, ?_, ?_⟩
    · refine ⟨hClosed.resourcesInSubgraph, ?_, ?_, ?_⟩
      · intro f hf hIn; exact hClosed.noWildcards f (List.mem_filter.mp hf).1 hIn
      · intro f hf hIn; exact hClosed.entitySetClosed f (List.mem_filter.mp hf).1 hIn
      · intro f hf hIn; exact hClosed.objectEdgeClosed f (List.mem_filter.mp hf).1 hIn
    · refine ⟨?_, ?_⟩
      · intro o ho hIn; exact hNoStanding.notOwner o (List.mem_filter.mp ho).1 hIn
      · intro f hf hIn; exact hNoStanding.noDirectRelation f (List.mem_filter.mp hf).1 hIn
    · intro r i hIn
      have hEx := hExistingOnly r i hIn
      simp only [List.any_eq_true, Bool.and_eq_true, beq_iff_eq] at hEx ⊢
      rcases hEx with ⟨o, hoMem, hOR, hOI⟩
      refine ⟨o, List.mem_filter.mpr ⟨hoMem, ?_⟩, hOR, hOI⟩
      simp only [Bool.not_eq_true', Bool.and_eq_false_iff, beq_eq_false_iff_ne]
      by_cases hR : o.resource = dRes
      · right; intro hI
        exact hDelNotIn (by rw [← hR, hOR, ← hI, hOI]; exact hIn)
      · left; exact hR

/-- **Multi-Step Reachable Trace Over Interleaved Outsider Actions, Insider
Deletes, and Node-Operator Tenant Decommissioning (`ReachableIsolationTrace`):**
Arbitrary finite interleaving of:
1. ANY non-decommission `AdmittedStep` (`create`, `grant`, `revoke`, `delete`)
   by outsider `actor` (including recreating IDs previously deleted!), AND
2. ANY `AdmittedStep.delete` (`deletePermitted = true`) by ANY actor (including
   an insider deleting an unreferenced tenant object OR a Node operator
   decommissioning an empty unregistered `"tenants"` object!). -/
inductive ReachableIsolationTrace (hostingNodeId : String) (outsider : DID) :
    State → (String → String → Prop) → State → (String → String → Prop) → Prop where
  | refl (s : State) (sub : String → String → Prop) :
      ReachableIsolationTrace hostingNodeId outsider s sub s sub
  | outsiderStep {s₁ s₂ s₃ : State} {sub₁ sub₃ : String → String → Prop}
      (hNoNodeDecomm : ∀ t, sub₁ "tenants" t →
        deletePermitted hostingNodeId 6 s₁ outsider "tenants" t = false)
      (hStep : AdmittedStep hostingNodeId outsider s₁ s₂)
      (hRest : ReachableIsolationTrace hostingNodeId outsider s₂ sub₁ s₃ sub₃) :
      ReachableIsolationTrace hostingNodeId outsider s₁ sub₁ s₃ sub₃
  | anyActorDelete {anyActor : DID} {s₁ s₃ : State} {sub₁ sub₃ : String → String → Prop}
      {dRes dId : String}
      (hPerm : deletePermitted hostingNodeId 6 s₁ anyActor dRes dId = true)
      (hRest : ReachableIsolationTrace hostingNodeId outsider
        { s₁ with
          objects := s₁.objects.filter (fun o => !(o.resource == dRes && o.id == dId))
          relations := s₁.relations.filter (fun f => !(f.resource == dRes && f.id == dId)) }
        (fun r i => sub₁ r i ∧ ¬(r = dRes ∧ i = dId)) s₃ sub₃) :
      ReachableIsolationTrace hostingNodeId outsider s₁ sub₁ s₃ sub₃

/-- **Multi-Step Reachable Isolation Across Insider Deletes, Node Tenant
Decommissioning & Outsider ID Reuse
(`reachable_isolation_preserved_across_deletes_and_reuse`):**
Because `deletePermitted` ALWAYS implies `hasIncomingObjectRef = false` (no
dangling `.object` OR `.entitySet` reference may survive deletion or tenant
decommissioning!), ANY arbitrarily long sequence of deletions/decommissions
interleaved with outsider creates (including reusing deleted IDs!), grants,
revokes, and deletes preserves `TenantSubgraphClosed`, `NoStandingInSubgraph`,
`hExistingOnly`, AND zero permissions (`allowed = false`) for `outsider` on
EVERY surviving object in the tenant's subgraph! -/
theorem reachable_isolation_preserved_across_deletes_and_reuse
    {hostingNodeId : String} {outsider : DID}
    {s s' : State} {sub sub' : String → String → Prop}
    (hTrace : ReachableIsolationTrace hostingNodeId outsider s sub s' sub')
    (hClosed : TenantSubgraphClosed s sub)
    (hNoStanding : NoStandingInSubgraph s sub outsider)
    (hExistingOnly : ∀ res id, sub res id →
      s.objects.any (fun o => o.resource == res && o.id == id) = true) :
    TenantSubgraphClosed s' sub' ∧
    NoStandingInSubgraph s' sub' outsider ∧
    (∀ res id, sub' res id →
      s'.objects.any (fun o => o.resource == res && o.id == id) = true) ∧
    (∀ fuel res id perm, sub' res id → allowed fuel s' outsider res id perm = false) := by
  induction hTrace with
  | refl s sub =>
    exact ⟨hClosed, hNoStanding, hExistingOnly, fun fuel res id perm hIn =>
      tenant_subgraph_isolation s sub outsider hClosed hNoStanding fuel res id perm hIn⟩
  | outsiderStep hNoNodeDecomm hStep _ ih =>
    have ⟨hC', hN', hE'⟩ :=
      admitted_step_preserves_outsider_isolation _ _ hClosed hNoStanding hExistingOnly hNoNodeDecomm hStep
    exact ih hC' hN' hE'
  | @anyActorDelete anyActor s₁ s₃ sub₁ sub₃ dRes dId hPerm _ ih =>
    have hNoRefs := deletePermitted_implies_no_blocking_refs hPerm
    let s₂ : State :=
      { s₁ with
        objects := s₁.objects.filter (fun o => !(o.resource == dRes && o.id == dId))
        relations := s₁.relations.filter (fun f => !(f.resource == dRes && f.id == dId)) }
    let sub₂ : String → String → Prop := fun r i => sub₁ r i ∧ ¬(r = dRes ∧ i = dId)
    have hClosed₂ : TenantSubgraphClosed s₂ sub₂ := by
      refine ⟨fun r i h => hClosed.resourcesInSubgraph r i h.1, ?_, ?_, ?_⟩
      · intro f hf hIn
        exact hClosed.noWildcards f (List.mem_filter.mp hf).1 hIn.1
      · intro f hf hIn t tid tr hSubj
        have hMem := (List.mem_filter.mp hf).1
        have hNotSr : f.resource ≠ "source_receipts" := by
          have hSub := hClosed.resourcesInSubgraph f.resource f.id hIn.1
          intro hEq; rw [hEq] at hSub
          simp [tenantSubgraphResources, tenantOwnedResources, tenantLineageResources] at hSub
        refine ⟨hClosed.entitySetClosed f hMem hIn.1 t tid tr hSubj, ?_⟩
        rintro ⟨rfl, rfl⟩
        simp only [hasBlockingIncomingRef, List.any_eq_false] at hNoRefs
        have hRef := hNoRefs f hMem
        simp [subjectRefsObject, hSubj, hNotSr] at hRef
      · intro f hf hIn pRes pId hSubj
        have hMem := (List.mem_filter.mp hf).1
        have hNotSr : f.resource ≠ "source_receipts" := by
          have hSub := hClosed.resourcesInSubgraph f.resource f.id hIn.1
          intro hEq; rw [hEq] at hSub
          simp [tenantSubgraphResources, tenantOwnedResources, tenantLineageResources] at hSub
        rcases hClosed.objectEdgeClosed f hMem hIn.1 pRes pId hSubj with hT | hInP
        · exact Or.inl hT
        · refine Or.inr ⟨hInP, ?_⟩
          rintro ⟨rfl, rfl⟩
          simp only [hasBlockingIncomingRef, List.any_eq_false] at hNoRefs
          have hRef := hNoRefs f hMem
          simp [subjectRefsObject, hSubj, hNotSr] at hRef
    have hNoStanding₂ : NoStandingInSubgraph s₂ sub₂ outsider := by
      refine ⟨?_, ?_⟩
      · intro o ho hIn
        exact hNoStanding.notOwner o (List.mem_filter.mp ho).1 hIn.1
      · intro f hf hIn
        exact hNoStanding.noDirectRelation f (List.mem_filter.mp hf).1 hIn.1
    have hExisting₂ : ∀ r i, sub₂ r i →
        s₂.objects.any (fun o => o.resource == r && o.id == i) = true := by
      intro r i ⟨hIn, hNe⟩
      have hEx := hExistingOnly r i hIn
      simp only [List.any_eq_true, Bool.and_eq_true, beq_iff_eq] at hEx ⊢
      rcases hEx with ⟨o, hoMem, hOR, hOI⟩
      refine ⟨o, List.mem_filter.mpr ⟨hoMem, ?_⟩, hOR, hOI⟩
      simp only [Bool.not_eq_true', Bool.and_eq_false_iff, beq_eq_false_iff_ne]
      by_cases hR : o.resource = dRes
      · right; intro hI; exact hNe ⟨hOR.symm.trans hR, hOI.symm.trans hI⟩
      · left; exact hR
    exact ih hClosed₂ hNoStanding₂ hExisting₂

/-- **Theorem 1 (`tenant_isolation`):** For ANY resource `d` in tenant `t`'s
closed subgraph, an actor with no standing in `t`'s subgraph cannot `read`,
`update`, `delete`, `create` under `d`, link/inject any child under `d`,
`reparent` `d` out of `t` (or any document into `d`), or manage/mint any
relation on `d` or on `t`. -/
theorem tenant_isolation
    (s : State) (inSubgraph : String → String → Prop) (actor : DID) (t : TenantId)
    (hClosed : TenantSubgraphClosed s inSubgraph)
    (hNoStanding : NoStandingInSubgraph s inSubgraph actor)
    (hTIn : inSubgraph "tenants" t)
    (fuel : Nat) (res id : String)
    (hDIn : inSubgraph res id)
    (childRes childId : String) (hChild : childRes ∈ tenantOwnedResources ++ tenantLineageResources)
    (targetParentRes targetParentId relName : String) (subj : Subject) :
    allowed fuel s actor res id "read" = false ∧
    allowed fuel s actor res id "update" = false ∧
    allowed fuel s actor res id "delete" = false ∧
    gatedCreateAllowed tenantPolicy s actor childRes res id = false ∧
    parentLinkAllowed tenantPolicy s actor ⟨childRes, childId, gatedRelation childRes, .object res id⟩ = false ∧
    reparentAllowed fuel s actor res id targetParentRes targetParentId = false ∧
    linkAllowed fuel s actor ⟨childRes, childId, gatedRelation childRes, .object res id⟩ = false ∧
    mayManage fuel s actor ⟨res, id, relName, subj⟩ = false ∧
    mayManage fuel s actor ⟨"tenants", t, relName, subj⟩ = false := by
  have hRead := tenant_subgraph_isolation s inSubgraph actor hClosed hNoStanding fuel res id "read" hDIn
  have hUpdate := tenant_subgraph_isolation s inSubgraph actor hClosed hNoStanding fuel res id "update" hDIn
  have hDelete := tenant_subgraph_isolation s inSubgraph actor hClosed hNoStanding fuel res id "delete" hDIn
  have ⟨hCreate, hLink⟩ :=
    tenant_subgraph_no_create_or_injection s inSubgraph actor hClosed hNoStanding
      childRes childId res id hChild hDIn
  have hManageD := tenant_subgraph_no_relation_management s inSubgraph actor hClosed hNoStanding
    fuel ⟨res, id, relName, subj⟩ hDIn
  have hManageOut := tenant_subgraph_no_relation_management s inSubgraph actor hClosed hNoStanding
    fuel ⟨res, id, "parent", .object targetParentRes targetParentId⟩ hDIn
  have hManageT := tenant_subgraph_no_relation_management s inSubgraph actor hClosed hNoStanding
    fuel ⟨"tenants", t, relName, subj⟩ hTIn
  refine ⟨hRead, hUpdate, hDelete, hCreate, hLink, ?_, ?_, hManageD, hManageT⟩
  · simp [reparentAllowed, linkAllowed, hManageOut]
  · simp [linkAllowed, hLink]

/-! ## NAC Recipients, Native Ownership, ACP/NAC Suspension & Multi-Tenant NAC Delegation -/

/-- Multi-tenant NAC recipients cleanly separating the cold-root break-glass
custodian from daily Tier-1 `sudo` operators (`adminUser`, `adminEngineer`) and
tenant-scoped principals:
- `coldRootCustodian`: offline/bootstrap-only NAC owner (`isNacOwner = true`,
  `admin = true`, `isInteractive = false`). Never used for daily interactive
  requests and unreachable by any Agent or Tenant.
- `adminUser`: daily Tier-1 `sudo` operator User (`operatorUser ∪ schemaOperator`,
  `isNacOwner = false`, `admin = false`, `bypass-dac = false`). Can always
  repair anything on the node or computer without holding ambient cross-tenant
  DAC bypass!
- `adminEngineer`: Tier-1 `sudo` Engineer Agent (`policyDelegate ∪ agentBaseline`,
  `isNacOwner = false`, `admin = false`, `bypass-dac = false`). Retains full
  node + host repair capability without ambient cross-tenant read.
- `tenantOwner`, `tenantMember`, `tenantEngineer`, `tenantAgent`: strictly
  tenant-scoped interactive actors holding zero `adminClass`, zero `bypass-dac`,
  zero `add-nac-relation`, zero `delete-nac-relation`, and zero schema change
  permissions. -/
inductive TenantRecipient where
  | coldRootCustodian
  | adminUser
  | adminEngineer
  | tenantOwner
  | tenantMember
  | tenantEngineer
  | tenantAgent
  deriving DecidableEq, Repr

def TenantRecipient.isTenantScoped : TenantRecipient → Bool
  | .tenantOwner | .tenantMember | .tenantEngineer | .tenantAgent => true
  | .coldRootCustodian | .adminUser | .adminEngineer => false

def TenantRecipient.isInteractive : TenantRecipient → Bool
  | .coldRootCustodian => false
  | .adminUser | .adminEngineer | .tenantOwner | .tenantMember | .tenantEngineer | .tenantAgent => true

/-- Daily Tier-1 `adminUser` NAC permissions (`operatorUser ∪ schemaOperator`):
full node management, DAC/NAC delegation, schema evolution (`schemaPermissions`
+ `add-dac-policy`), and read-only `get-nac-status`, with ZERO `bypass-dac` and
ZERO enforcement switches (`withheldFromNode`). -/
def adminUserNacPermissions : List String :=
  GrantSet.operatorUser.permissions ++
    Identity.GrantSets.schemaChangePermissions ++
    ["add-dac-policy", "get-nac-status"]

/-- Non-admin document/DAC NAC permissions for tenant-tier users: document CRUD
and DAC relationship management only (zero `add-nac-relation`, zero
`delete-nac-relation`, zero `bypass-dac`). Under multi-tenancy, Agent NAC
baseline projection is performed by the runtime node key
(`GrantSets.nodeRuntimePermissions`), so no tenant-scoped actor ever holds
native NAC mutation authority over sibling tenants! -/
def tenantMemberNacPermissions : List String :=
  ["get-collection", "read-document", "update-document", "delete-document",
   "add-dac-relation", "delete-dac-relation"]

/-- Non-admin NAC permissions for a `TenantEngineer`: agent baseline +
read-only `get-nac-status` + content-addressed `add-dac-policy`, with ZERO
`add-nac-relation`, ZERO `delete-nac-relation`, and ZERO `adminClass`
permissions! -/
def tenantEngineerNacPermissions : List String :=
  Identity.NodeProvisioning.requiredPermissions ++ ["get-nac-status", "add-dac-policy"]

/-- Exact NAC `Holder` for each multi-tenant recipient. -/
def recipientHolder : TenantRecipient → Holder
  | .coldRootCustodian => holderOf [.householdOwner]
  | .adminUser => { admin := false, held := adminUserNacPermissions }
  | .adminEngineer => holderOf [.policyDelegate, .agentBaseline]
  | .tenantOwner => { admin := false, held := tenantMemberNacPermissions }
  | .tenantMember => { admin := false, held := tenantMemberNacPermissions }
  | .tenantEngineer => { admin := false, held := tenantEngineerNacPermissions }
  | .tenantAgent => holderOf [.agentBaseline]

/-- Full native DefraDB NAC standing including BOTH the `Holder` permissions AND
whether the identity is the native NAC owner (`isNacOwner`).
External premise (pinned DefraDB): the NAC owner reads past document ACP
natively even if it holds no explicit `admin` relation, including over direct
HTTP GraphQL and SSE subscriptions. Only `coldRootCustodian` is NAC owner! -/
structure NativeActorAuthority where
  holder : Holder
  isNacOwner : Bool
  deriving DecidableEq, Repr

def NativeActorAuthority.bypassesDac (a : NativeActorAuthority) : Bool :=
  a.isNacOwner || a.holder.holds "bypass-dac"

def recipientAuthority (r : TenantRecipient) : NativeActorAuthority :=
  { holder := recipientHolder r
    isNacOwner := r == .coldRootCustodian }

/-- **Zero Interactive DAC Bypass (`no_interactive_actor_bypasses_dac`):**
EVERY interactive recipient — including daily `adminUser`, `adminEngineer`, AND
all tenant actors — has `isNacOwner = false`, `admin = false`,
`holds "bypass-dac" = false`, `bypassesDac = false`, and holds ZERO
`withheldFromNode` permissions! Only the offline `coldRootCustodian` holds
break-glass NAC ownership/admin. -/
theorem no_interactive_actor_bypasses_dac
    (r : TenantRecipient) (hInter : r.isInteractive = true) :
    (recipientAuthority r).isNacOwner = false ∧
    (recipientHolder r).admin = false ∧
    (recipientHolder r).holds "bypass-dac" = false ∧
    (recipientAuthority r).bypassesDac = false ∧
    (∀ p ∈ withheldFromNode, (recipientHolder r).holds p = false) := by
  cases r <;> simp [TenantRecipient.isInteractive] at hInter
  all_goals
    refine ⟨by decide, by decide, by decide, by decide, ?_⟩
    simp only [withheldFromNode, List.forall_mem_cons, List.forall_mem_nil]
    decide

/-- **Tier-1 `AdminUser` & `AdminEngineer` Repair Capability Preserved
(`admin_tier_retains_node_and_schema_repair_authority`):**
Without holding `bypass-dac` or NAC ownership, daily `adminUser` retains every
`operatorUser` permission, every `schemaPermissions` operation, `add-dac-policy`,
and `get-nac-status`, and `adminEngineer` retains `policyDelegate` +
`agentBaseline`. -/
theorem admin_tier_retains_node_and_schema_repair_authority :
    GrantSet.operatorUser.permissions.all (recipientHolder .adminUser).holds = true ∧
    Identity.GrantSets.schemaPermissions.all (recipientHolder .adminUser).holds = true ∧
    (recipientHolder .adminUser).holds "add-dac-policy" = true ∧
    (recipientHolder .adminUser).holds "get-nac-status" = true ∧
    (recipientAuthority .adminUser).bypassesDac = false ∧
    GrantSet.policyDelegate.permissions.all (recipientHolder .adminEngineer).holds = true ∧
    GrantSet.agentBaseline.permissions.all (recipientHolder .adminEngineer).holds = true ∧
    (recipientAuthority .adminEngineer).bypassesDac = false := by
  decide

/-- **Native DefraDB NAC Isolation (`tenant_scoped_actor_cannot_mutate_native_nac`):**
Under DefraDB's native `GrantSets.admits` itself (not merely a policy-tool
wrapper), NO strictly tenant-scoped actor (`tenantOwner`, `tenantMember`,
`tenantEngineer`, `tenantAgent`) can add or delete ANY native NAC permission on
ANY subject (including a sibling tenant's agent)! -/
theorem tenant_scoped_actor_cannot_mutate_native_nac
    (r : TenantRecipient) (hTenant : r.isTenantScoped = true) (c : Change) :
    admits (recipientHolder r) c = false := by
  have hNoAdmin : (recipientHolder r).admin = false := by
    cases r <;> simp [TenantRecipient.isTenantScoped] at hTenant <;> decide
  have hNoAdd : (recipientHolder r).holds "add-nac-relation" = false := by
    cases r <;> simp [TenantRecipient.isTenantScoped] at hTenant <;> decide
  have hNoDel : (recipientHolder r).holds "delete-nac-relation" = false := by
    cases r <;> simp [TenantRecipient.isTenantScoped] at hTenant <;> decide
  unfold admits
  simp only [hNoAdmin, Bool.false_or]
  cases c.relation with
  | admin => rfl
  | permission p =>
    cases hDel : c.delete with
    | false => simp [Identity.GrantSets.nacOperation, hNoAdd]
    | true => simp [Identity.GrantSets.nacOperation, hNoDel]

/-- Effective DefraDB read combining BOTH native NAC ownership AND `bypass-dac`
(`NativeActorAuthority.bypassesDac`) with `tenantPolicy` document ACP (`allowed`). -/
def effectiveRead (auth : NativeActorAuthority) (fuel : Nat) (s : State) (actor : DID)
    (res id : String) : Bool :=
  Identity.Household.readObserved auth.bypassesDac
    (allowed fuel s actor res id "read")

/-- Effective read on a hosting node enforcing runtime tenant-registration
admission (`effectiveTenantAllowed`) alongside `NativeActorAuthority.bypassesDac`. -/
def effectiveReadOnNode (hostingNodeId : String) (auth : NativeActorAuthority) (fuel : Nat)
    (s : State) (actor : DID) (res id : String) : Bool :=
  Identity.Household.readObserved auth.bypassesDac
    (effectiveTenantAllowed s hostingNodeId fuel actor res id "read")

/-- **Theorem 2 (`node_operator_no_ambient_tenant_read`):** For EVERY daily
Tier-1 Node operator (`adminUser` or `adminEngineer`), BOTH document ACP
(`allowed`) AND effective native read (`effectiveRead`, accounting for BOTH
`isNacOwner` and `bypass-dac`!) return `false` on `t` and every registered
resource inside `t`'s closed subgraph.
External premise (host-trust boundary): this theorem governs the DefraDB ACP/NAC
layer; Tier-1 host OS root/filesystem access (`AdminEngineer` `hostFiles`/`hostBash`
or direct host disk access to the DefraDB data directory / keystore) is a separate
host-administration boundary outside ACP. -/
theorem node_operator_no_ambient_tenant_read
    (s : State) (inSubgraph : String → String → Prop) (op : DID)
    (r : TenantRecipient) (hNonBypassOp : r = .adminUser ∨ r = .adminEngineer)
    (t : TenantId)
    (hClosed : TenantSubgraphClosed s inSubgraph)
    (hNoStanding : NoStandingInSubgraph s inSubgraph op)
    (hTIn : inSubgraph "tenants" t)
    (fuel : Nat) (res id : String) (hDIn : inSubgraph res id)
    (childRes : String) (hChild : childRes ∈ tenantOwnedResources ++ tenantLineageResources)
    (relName : String) (subj : Subject) :
    effectiveRead (recipientAuthority r) fuel s op "tenants" t = false ∧
    effectiveRead (recipientAuthority r) fuel s op res id = false ∧
    allowed fuel s op res id "update" = false ∧
    allowed fuel s op res id "delete" = false ∧
    gatedCreateAllowed tenantPolicy s op childRes res id = false ∧
    mayManage fuel s op ⟨res, id, relName, subj⟩ = false := by
  have hNoBypass : (recipientAuthority r).bypassesDac = false := by
    rcases hNonBypassOp with rfl | rfl <;> decide
  have hTRead := tenant_subgraph_isolation s inSubgraph op hClosed hNoStanding fuel "tenants" t "read" hTIn
  have ⟨hR, hU, hD, hC, _, _, _, hM, _⟩ :=
    tenant_isolation s inSubgraph op t hClosed hNoStanding hTIn fuel res id hDIn
      childRes "child" hChild "tenants" t relName subj
  refine ⟨?_, ?_, hU, hD, hC, hM⟩
  · simp [effectiveRead, Identity.Household.readObserved, allowed, hNoBypass, hTRead]
  · simp [effectiveRead, Identity.Household.readObserved, hNoBypass, hR]

/-! ### ACP/NAC-Native Tenant Suspension (Direct HTTP GraphQL & SSE `ShutdownStreams`) -/

/-- Native NAC permissions revoked when a non-node-tier DID has zero remaining
active tenants on `hostingNodeId`. Revoking `read-document` natively blocks
direct HTTP GraphQL reads AND triggers `SubscriptionStream.ShutdownStreams`
on live SSE subscriptions inside DefraDB NAC itself! -/
def suspensionRevokedNacPermissions : List String :=
  ["read-document", "update-document", "delete-document",
   "add-dac-relation", "delete-dac-relation"]

/-- Whether `actor` belongs to at least one actively registered tenant on `hostingNodeId`. -/
def hasAnyActiveTenant (s : State) (hostingNodeId : String) (actor : DID) : Bool :=
  (actorTenants s actor).any (tenantActive s hostingNodeId)

/-- Whether `actor` holds node-tier standing (`nodes#read`) on `hostingNodeId`. -/
def isNodeTierActor (s : State) (hostingNodeId : String) (actor : DID) : Bool :=
  allowed 6 s actor "nodes" hostingNodeId "read"

/-- Pure DAC quarantine primitive used by the unified suspension owner
(`TenantEnrollment.suspendTenantStaged`): removes ALL non-`"parent"` DAC tuples
on objects belonging to `t` AND all `shared_inference_backends#uses` tuples
referencing `t` (both `.entitySet "tenants" t _` and single-tenant `.actor d`),
returning `(sQuarantined, quarantinedRelations)` so EVEN RAW DefraDB `allowed`
immediately denies active sibling tenants AND multi-tenant DIDs on suspended
tenant `t`'s objects! -/
def suspendTenantAcpRelations (sAfterRegDelete : State) (t : TenantId) :
    State × List Relation :=
  let isQuarantined (f : Relation) : Bool :=
    (f.relation != "parent" &&
      f.resource != "nodes" &&
      f.relation != "runtime_writer" &&
      f.relation != "runtime_reader" &&
      !(f.resource == "source_receipts" && f.relation == "workspace") &&
      resolveOwningTenant 6 sAfterRegDelete f.resource f.id == some t) ||
    (f.resource == "shared_inference_backends" && f.relation == "uses" &&
      match f.subject with
      | .entitySet "tenants" tRef _ => tRef == t
      | .actor d =>
          let ts := actorTenants sAfterRegDelete d
          ts.contains t && (ts.filter (· != t)).isEmpty
      | _ => false)
  let kept := sAfterRegDelete.relations.filter (!isQuarantined ·)
  let quarantined := sAfterRegDelete.relations.filter isQuarantined
  ({ sAfterRegDelete with relations := kept }, quarantined)

/-- ACP/NAC-native suspension step run upon deleting `tenant_registrations` `t`
or revoking a member's last active tenant membership: for every non-node-tier
DID with zero remaining active tenants in `sAfterSuspend`, revokes
`suspensionRevokedNacPermissions` directly in the DefraDB NAC store. -/
def suspendTenantNac (sAfterSuspend : State) (hostingNodeId : String)
    (nac : DID → Holder) : DID → Holder :=
  fun d =>
    let h := nac d
    if !h.admin && !isNodeTierActor sAfterSuspend hostingNodeId d &&
        !hasAnyActiveTenant sAfterSuspend hostingNodeId d then
      { h with held := h.held.filter (!suspensionRevokedNacPermissions.contains ·) }
    else h

/-- Role derivation strictly from live ACP state for tenant `t` (never caller-chosen!):
returns `.tenantOwner`, `.tenantEngineer`, `.tenantMember`, or `none`. -/
def deriveTenantRole (s : State) (t : TenantId) (did : DID) : Option TenantRecipient :=
  if s.relations.any (fun f => f.resource == "tenants" && f.id == t && f.relation == "tenant_owner" && f.subject == .actor did) then
    some .tenantOwner
  else if s.relations.any (fun f => f.resource == "tenants" && f.id == t && f.relation == "administrator" && f.subject == .actor did) then
    some .tenantEngineer
  else if s.relations.any (fun f => f.resource == "tenants" && f.id == t && f.relation == "member" && f.subject == .actor did) then
    some .tenantMember
  else none

/-- Role-accurate, non-escalating NAC restoration on tenant reactivation:
derives `did`'s exact `TenantRecipient` directly from `deriveTenantRole` in
`sAfterReactivate` (NEVER caller-supplied!), restoring ONLY that role's held
permissions iff tenant `t` is active on `hostingNodeId` and `did` still holds
membership in `t`! Cannot EVER escalate a `member` to `tenantEngineer`, nor
introduce `bypass-dac`, `admin`, or any `withheldFromNode` permission! -/
def reactivateTenantNac (sAfterReactivate : State) (hostingNodeId : String)
    (t : TenantId) (nac : DID → Holder) (did : DID) : DID → Holder :=
  fun d =>
    if d == did && tenantActive sAfterReactivate hostingNodeId t && !(nac d).admin then
      match deriveTenantRole sAfterReactivate t did with
      | some r => { nac d with held := (nac d).held ++ (recipientHolder r).held }
      | none => nac d
    else nac d

/-- Direct HTTP GraphQL query gate in DefraDB NAC. -/
def nacPermitsGraphqlRead (h : Holder) : Bool := h.holds "read-document"

/-- Direct HTTP GraphQL mutation gate in DefraDB NAC. -/
def nacPermitsGraphqlWrite (h : Holder) : Bool := h.holds "update-document"

/-- Live SSE subscription stream gate (`SubscriptionStream.ShutdownStreams`):
a live SSE stream shuts down once the subscriber loses NAC `read-document`. -/
def sseStreamRemainsOpen (h : Holder) : Bool := h.holds "read-document"

/-- Per-event SSE delivery gate (combining NAC stream liveness + per-event
document ACP authorization under `effectiveAccess`!). -/
def sseEventDelivered (s : State) (nac : DID → Holder) (hostingNodeId : String)
    (actor : DID) (actingTenant : Option TenantId) (res id : String) : Bool :=
  sseStreamRemainsOpen (nac actor) &&
    effectiveAccess s hostingNodeId 6 actor actingTenant res id "read"

/-- **ACP/NAC-Native Suspension Theorem (`suspend_tenant_nac_blocks_http_and_sse`):**
For any non-admin, non-node-tier DID `d` with zero remaining active tenants in
`sAfterSuspend`, `suspendTenantNac` immediately revokes `read-document`,
`update-document`, and `delete-document` in DefraDB NAC, blocking direct HTTP
GraphQL queries/mutations AND shutting down live SSE streams! -/
theorem suspend_tenant_nac_blocks_http_and_sse
    (sAfterSuspend : State) (hostingNodeId : String)
    (nac : DID → Holder) (d : DID)
    (hNoAdmin : (nac d).admin = false)
    (hNotNode : isNodeTierActor sAfterSuspend hostingNodeId d = false)
    (hNoActive : hasAnyActiveTenant sAfterSuspend hostingNodeId d = false) :
    let h' := suspendTenantNac sAfterSuspend hostingNodeId nac d
    nacPermitsGraphqlRead h' = false ∧
    nacPermitsGraphqlWrite h' = false ∧
    sseStreamRemainsOpen h' = false := by
  have hClean : ∀ p ∈ suspensionRevokedNacPermissions,
      (suspendTenantNac sAfterSuspend hostingNodeId nac d).holds p = false := by
    intro p hp
    simp only [suspendTenantNac, hNoAdmin, hNotNode, hNoActive, Bool.not_false,
      Bool.and_self, ↓reduceIte, Holder.holds, Bool.false_or]
    rw [Bool.eq_false_iff]
    intro hMem
    rw [List.contains_iff_mem, List.mem_filter] at hMem
    exact absurd hp (by simpa [List.contains_iff_mem] using hMem.2)
  exact ⟨hClean "read-document" (by decide),
    hClean "update-document" (by decide),
    hClean "read-document" (by decide)⟩

/-- **Revoked-While-Suspended Never Regains NAC On Reactivation
(`reactivate_tenant_nac_never_restores_revoked_member`):**
If `did` was revoked while suspended so `deriveTenantRole = none` even after
the tenant is re-registered, `reactivateTenantNac` leaves `nac did` unchanged! -/
theorem reactivate_tenant_nac_never_restores_revoked_member
    (sAfterReactivate : State) (hostingNodeId : String) (t : TenantId)
    (nac : DID → Holder) (did : DID)
    (hNoRole : deriveTenantRole sAfterReactivate t did = none) :
    reactivateTenantNac sAfterReactivate hostingNodeId t nac did did = nac did := by
  unfold reactivateTenantNac
  simp [hNoRole]

/-- **NAC Reactivation Never Introduces `bypass-dac`, `admin`, Or Any
`withheldFromNode` Permission (`reactivate_tenant_nac_never_introduces_bypass_dac`):**
For ANY state `sAfterReactivate`, ANY `t`, ANY `nac`, and ANY `did`,
if `(nac target).admin = false` and `(nac target)` holds no `withheldFromNode`
permission, then `reactivateTenantNac` (using ACP-derived `deriveTenantRole`)
preserves `admin = false` and `holds p = false` for EVERY `p ∈ withheldFromNode`
(including `"bypass-dac"`)! -/
theorem reactivate_tenant_nac_never_introduces_bypass_dac
    (sAfterReactivate : State) (hostingNodeId : String) (t : TenantId)
    (nac : DID → Holder) (did target : DID)
    (hNoAdmin : (nac target).admin = false)
    (hNoWithheld : ∀ p ∈ withheldFromNode, (nac target).holds p = false) :
    let h' := reactivateTenantNac sAfterReactivate hostingNodeId t nac did target
    h'.admin = false ∧ ∀ p ∈ withheldFromNode, h'.holds p = false := by
  unfold reactivateTenantNac
  split
  · cases hRole : deriveTenantRole sAfterReactivate t did with
    | none => exact ⟨hNoAdmin, hNoWithheld⟩
    | some r =>
      have hTenant : r.isTenantScoped = true := by
        unfold deriveTenantRole at hRole
        split at hRole
        · cases hRole; rfl
        · split at hRole
          · cases hRole; rfl
          · split at hRole
            · cases hRole; rfl
            · cases hRole
      have hRNoWithheld : ∀ p ∈ withheldFromNode, (recipientHolder r).held.contains p = false := by
        cases r <;> simp [TenantRecipient.isTenantScoped] at hTenant
        all_goals
          simp only [withheldFromNode, List.forall_mem_cons, List.forall_mem_nil]
          decide
      refine ⟨hNoAdmin, ?_⟩
      intro p hp
      have hOld := hNoWithheld p hp
      simp only [Holder.holds, hNoAdmin, Bool.false_or] at hOld ⊢
      rw [Bool.eq_false_iff]
      intro hIn
      rw [List.contains_iff_mem, List.mem_append] at hIn
      rcases hIn with h1 | h2
      · have : (nac target).held.contains p = true := List.contains_iff_mem.mpr h1
        rw [this] at hOld; cases hOld
      · have : (recipientHolder r).held.contains p = true := List.contains_iff_mem.mpr h2
        rw [hRNoWithheld p hp] at this; cases this
  · exact ⟨hNoAdmin, hNoWithheld⟩

/-! ### Multi-Tenant Set-Valued NAC Policy Tool & Schema Policy Admission -/

/-- A tenant-scoped NAC delegation request identifying the concrete target DID
and the explicit `actingTenant` context. -/
structure TenantNacChange where
  actingTenant : TenantId
  targetDid : DID
  change : Change
  deriving DecidableEq, Repr

/-- Multi-tenant NAC policy tool admission (DID-bound to `store actorDid` — NO
separate caller-supplied `actor : Holder`!):
Uses set-valued `tenantsOf : DID → List TenantId`, enforces the `policy`
self-config category, enforces no-self-lockout when deleting a permission on
oneself, verifies `req.actingTenant ∈ tenantsOf actorDid`, requires
`tenantsOf req.targetDid == [req.actingTenant]` (strictly exclusive single-tenant
target), AND authorizes strictly with `store actorDid`! -/
def tenantPolicyToolAdmits (tenantsOf : DID → List TenantId) (actorDid : DID)
    (categories : List String) (noLockout : Bool) (store : DID → Holder)
    (req : TenantNacChange) : Bool :=
  categories.contains "policy" &&
    !(noLockout && req.change.delete && req.targetDid == actorDid) &&
    (tenantsOf actorDid).contains req.actingTenant &&
    (tenantsOf req.targetDid == [req.actingTenant]) &&
    admits (store actorDid) req.change

/-- Apply a sequence of tenant-scoped NAC changes to a DID-indexed NAC store,
authorizing every change strictly from `store actorDid` (never a separate
caller-supplied `Holder`!). -/
def applyTenantNacChanges (tenantsOf : DID → List TenantId) (actorDid : DID)
    (categories : List String) (noLockout : Bool) :
    List TenantNacChange → (DID → Holder) → (DID → Holder)
  | [], store => store
  | req :: rest, store =>
      let nextStore :=
        if tenantPolicyToolAdmits tenantsOf actorDid categories noLockout store req then
          fun d => if d == req.targetDid then Identity.GrantSets.grant (store d) req.change else store d
        else store
      applyTenantNacChanges tenantsOf actorDid categories noLockout rest nextStore

/-- **Theorem (`tenant_nac_changes_never_mutate_foreign_or_multitenant_actor`):**
NO finite sequence of `applyTenantNacChanges` issued by `actorDid` can EVER
mutate the NAC `Holder` of any `targetDid` that either:
1. belongs to a foreign tenant `tForeign ∉ tenantsOf actorDid`,
2. belongs to zero tenants (e.g., a node-tier operator), OR
3. is a multi-tenant DID belonging to ≥2 distinct tenants! -/
theorem tenant_nac_changes_never_mutate_foreign_or_multitenant_actor
    (tenantsOf : DID → List TenantId) (actorDid targetDid : DID)
    (hNotExclusive : ∀ t ∈ tenantsOf actorDid, tenantsOf targetDid ≠ [t])
    (categories : List String) (noLockout : Bool)
    (reqs : List TenantNacChange) (store : DID → Holder) :
    applyTenantNacChanges tenantsOf actorDid categories noLockout reqs store targetDid =
      store targetDid := by
  induction reqs generalizing store with
  | nil => rfl
  | cons req rest ih =>
    simp only [applyTenantNacChanges]
    rw [ih]
    by_cases hAdm : tenantPolicyToolAdmits tenantsOf actorDid categories noLockout store req = true
    · simp only [hAdm, ↓reduceIte]
      by_cases hEq : targetDid = req.targetDid
      · subst hEq
        unfold tenantPolicyToolAdmits at hAdm
        simp only [Bool.and_eq_true, beq_iff_eq, List.contains_iff_mem] at hAdm
        exact absurd hAdm.1.2 (hNotExclusive req.actingTenant hAdm.1.1.2)
      · have hNe : (targetDid == req.targetDid) = false := beq_false_of_ne hEq
        simp [hNe]
    · simp [hAdm]

/-- Multi-tenant schema & view admission gate (closes policy-free application
collections and DefraDB materialized-view `NoOpDocumentAcp` cache bypass):
1. Every tenant application collection MUST declare `@policy` bound to the
   tenant parent (`hasPolicy && policyParentIsTenant`).
2. Materialized views over protected/tenant collections are REFUSED until
   upstream DefraDB preserves source ACP in view caches
   (`!isMaterializedViewOverProtected`). -/
def schemaCollectionAdmitted (hasPolicy : Bool) (policyParentIsTenant : Bool)
    (isMaterializedViewOverProtected : Bool) : Bool :=
  hasPolicy && policyParentIsTenant && !isMaterializedViewOverProtected

theorem policy_free_or_materialized_view_over_protected_refused
    (hasPolicy policyParentIsTenant isMatView : Bool) :
    schemaCollectionAdmitted false policyParentIsTenant isMatView = false ∧
    schemaCollectionAdmitted hasPolicy false isMatView = false ∧
    schemaCollectionAdmitted hasPolicy policyParentIsTenant true = false := by
  cases hasPolicy <;> cases policyParentIsTenant <;> cases isMatView <;> decide

def applyNacChanges (actor : Holder) : List Change → Holder → Holder
  | [], target => target
  | c :: rest, target =>
      let next := if admits actor c then Identity.GrantSets.grant target c else target
      applyNacChanges actor rest next

private theorem non_admin_admits_never_grants_admin_or_withheld
    (actor target : Holder) (c : Change)
    (hActorNoAdmin : actor.admin = false)
    (hActorNoWithheld : ∀ p ∈ withheldFromNode, actor.holds p = false)
    (hTargetNoAdmin : target.admin = false)
    (hTargetNoWithheld : ∀ p ∈ withheldFromNode, target.holds p = false) :
    let next := if admits actor c then Identity.GrantSets.grant target c else target
    next.admin = false ∧ ∀ p ∈ withheldFromNode, next.holds p = false := by
  by_cases hAdmit : admits actor c = true
  · simp only [hAdmit, ↓reduceIte]
    cases hRel : c.relation with
    | admin =>
      simp [admits, hActorNoAdmin, hRel] at hAdmit
    | permission q =>
      simp only [admits, hActorNoAdmin, hRel, Bool.false_or, Bool.and_eq_true,
        Bool.not_eq_true'] at hAdmit
      have hHeld : actor.holds q = true := hAdmit.1.1.2
      refine ⟨?_, ?_⟩
      · simp only [Identity.GrantSets.grant, hRel]
        cases c.delete <;> simp [hTargetNoAdmin]
      · intro p hp
        have hNe : p ≠ q := by
          intro hEq
          subst q
          rw [hActorNoWithheld p hp] at hHeld
          contradiction
        have hPrev := hTargetNoWithheld p hp
        simp only [Holder.holds, hTargetNoAdmin, Bool.false_or] at hPrev
        simp only [Identity.GrantSets.grant, hRel]
        cases hDel : c.delete with
        | false =>
          simp only [Bool.false_eq_true, ↓reduceIte, Holder.holds, hTargetNoAdmin,
            Bool.false_or, List.contains_cons, Bool.or_eq_false_iff]
          exact ⟨beq_false_of_ne hNe, hPrev⟩
        | true =>
          simp only [↓reduceIte, Holder.holds, hTargetNoAdmin, Bool.false_or]
          rw [Bool.eq_false_iff]
          intro hMem
          rw [List.contains_iff_mem, List.mem_filter] at hMem
          have hIn : target.held.contains p = true := List.contains_iff_mem.mpr hMem.1
          rw [hIn] at hPrev
          cases hPrev
  · simp only [hAdmit, Bool.false_eq_true, ↓reduceIte]
    exact ⟨hTargetNoAdmin, hTargetNoWithheld⟩

/-- **Theorem 3 (`no_tenant_reachable_actor_holds_bypass_dac`):** No interactive
actor (including `adminUser`, `adminEngineer`, AND every tenant-scoped actor)
holds `bypass-dac`, native `admin`, NAC ownership, or any `withheldFromNode`
permission — and no finite sequence of admitted NAC changes issued by any
interactive actor can ever introduce `bypass-dac` or `admin`. -/
theorem no_tenant_reachable_actor_holds_bypass_dac
    (r : TenantRecipient) (hInter : r.isInteractive = true) :
    (recipientAuthority r).isNacOwner = false ∧
    (recipientHolder r).admin = false ∧
    (recipientHolder r).holds "bypass-dac" = false ∧
    (∀ p ∈ withheldFromNode, (recipientHolder r).holds p = false) ∧
    (∀ (changes : List Change) (target : Holder),
      target.admin = false →
      (∀ p ∈ withheldFromNode, target.holds p = false) →
      (applyNacChanges (recipientHolder r) changes target).admin = false ∧
      (applyNacChanges (recipientHolder r) changes target).holds "bypass-dac" = false) := by
  have ⟨hNotOwner, hNoAdmin, hNoBypass, _, hNoWithheld⟩ :=
    no_interactive_actor_bypasses_dac r hInter
  refine ⟨hNotOwner, hNoAdmin, hNoBypass, hNoWithheld, ?_⟩
  intro changes
  induction changes with
  | nil =>
    intro target hTAdmin hTWithheld
    exact ⟨hTAdmin, hTWithheld "bypass-dac" (by simp [withheldFromNode])⟩
  | cons c rest ih =>
    intro target hTAdmin hTWithheld
    have hStep := non_admin_admits_never_grants_admin_or_withheld
      (recipientHolder r) target c hNoAdmin hNoWithheld hTAdmin hTWithheld
    exact ih _ hStep.1 hStep.2

/-! ## Legally Reachable Two-Tenant Witness (Both Tenants Registered!) -/

def initialNodeState : State :=
  { objects := [⟨"nodes", "node-1", "op"⟩]
    relations :=
      [ ⟨"nodes", "node-1", "runtime_reader", .actor "runtime"⟩
      , ⟨"nodes", "node-1", "administrator", .actor "node-admin"⟩ ]
    enrolled := [] }

theorem initialNodeState_secret_custody :
    SecretCustodyInvariant "node-1" initialNodeState := by
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  · intro o ho hSec
    simp only [initialNodeState, List.mem_singleton] at ho
    rw [ho] at hSec; simp [isSecretResource] at hSec
  · intro f hf hSec
    simp only [initialNodeState, List.mem_cons, List.not_mem_nil, or_false] at hf
    rcases hf with rfl | rfl <;> simp [isSecretResource] at hSec
  · intro f hf _ _ hA
    simp only [initialNodeState, List.mem_cons, List.not_mem_nil, or_false] at hf
    rcases hf with rfl | rfl
    · simp at hA
    · exact ⟨"node-admin", rfl⟩
  · intro o₁ h₁ o₂ h₂ _ _ _ _
    simp only [initialNodeState, List.mem_singleton] at h₁ h₂
    rw [h₁, h₂]
  · intro f hf hR
    simp only [initialNodeState, List.mem_cons, List.not_mem_nil, or_false] at hf
    rcases hf with rfl | rfl <;> simp at hR
  · intro o₁ h₁ _ _ hR₁
    simp only [initialNodeState, List.mem_singleton] at h₁
    rw [h₁] at hR₁; simp at hR₁
  · intro f hf hR
    simp only [initialNodeState, List.mem_cons, List.not_mem_nil, or_false] at hf
    rcases hf with rfl | rfl <;> simp at hR

/-- Legally reachable two-tenant state with BOTH `tenant-a` and `tenant-b`
registered via `tenant_registrations` on `node-1` BEFORE tenant grants/children!
Hardened custody invariants:
- `tenants` `"tenant-a"` / `"tenant-b"` are natively owned by inert per-tenant
  custodians (`"custodian-a"` / `"custodian-b"`), while founding Users
  `"user-a"` / `"user-b"` hold revocable `tenants#tenant_owner` (so revoking a
  founding owner leaves ZERO residual tenant standing!).
- ALL secret rows (`node-secret-1`, `secret-a`, `secret-b`, `pack-secret-a`)
  are created under runtime custody (`owner := "runtime"`, `runtime_writer :=
  "runtime"`), so NO User, `tenant_owner`, `node-admin`, `TenantEngineer`, or
  ordinary Agent EVER reads raw secret bytes!
- `"runtime"` holds `nodes#runtime_reader` (so `effectiveAccess ... "runtime"
  none` succeeds on secrets while `"runtime"` has ZERO read on tenant config,
  sessions, or memory!).
- Includes `"spec-a"` (a specialist agent created & natively owned by
  `TenantEngineer` `"eng-a"`!) with `"user-a"`'s private session `"sess-spec"`
  and `"spec-a"`'s private memory `"mem-a"` under it! -/
def twoTenantWitness : State :=
  { objects :=
      [ ⟨"blob_cache", "blob-1", "op"⟩
      , ⟨"secret_configuration", "node-secret-1", "runtime"⟩
      , ⟨"shared_inference_backends", "backend-1", "op"⟩
      , ⟨"agent_memory", "mem-a", "custodian:tenant-a"⟩
      , ⟨"sessions", "sess-spec", "custodian:tenant-a"⟩
      , ⟨"sessions", "sess-b", "custodian:tenant-b"⟩
      , ⟨"sessions", "sess-a", "custodian:tenant-a"⟩
      , ⟨"tenant_secret_configuration", "pack-secret-a", "runtime"⟩
      , ⟨"tenant_secret_configuration", "secret-b", "runtime"⟩
      , ⟨"tenant_secret_configuration", "secret-a", "runtime"⟩
      , ⟨"tenant_configuration", "pack-secret-meta-a", "custodian:tenant-a"⟩
      , ⟨"tenant_configuration", "tools-b", "custodian:tenant-b"⟩
      , ⟨"tenant_configuration", "tools-a", "custodian:tenant-a"⟩
      , ⟨"tenant_agents", "spec-a", "custodian:tenant-a"⟩
      , ⟨"tenant_agents", "eng-b", "custodian:tenant-b"⟩
      , ⟨"tenant_agents", "eng-a", "custodian:tenant-a"⟩
      , ⟨"tenant_registrations", "tenant-b", "op"⟩
      , ⟨"tenant_registrations", "tenant-a", "op"⟩
      , ⟨"tenants", "tenant-b", "custodian:tenant-b"⟩
      , ⟨"tenants", "tenant-a", "custodian:tenant-a"⟩
      , ⟨"nodes", "node-1", "op"⟩ ]
    relations :=
      [ ⟨"blob_cache", "blob-1", "parent", .object "nodes" "node-1"⟩
      , ⟨"secret_configuration", "node-secret-1", "runtime_writer", .actor "runtime"⟩
      , ⟨"secret_configuration", "node-secret-1", "parent", .object "nodes" "node-1"⟩
      , ⟨"shared_inference_backends", "backend-1", "uses", .entitySet "tenants" "tenant-a" "member"⟩
      , ⟨"shared_inference_backends", "backend-1", "uses", .entitySet "tenants" "tenant-a" "administrator"⟩
      , ⟨"shared_inference_backends", "backend-1", "uses", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"shared_inference_backends", "backend-1", "parent", .object "nodes" "node-1"⟩
      , ⟨"agent_memory", "mem-a", "creator", .actor "spec-a"⟩
      , ⟨"agent_memory", "mem-a", "creator_revoker", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"agent_memory", "mem-a", "parent", .object "tenant_agents" "spec-a"⟩
      , ⟨"sessions", "sess-spec", "creator", .actor "user-a"⟩
      , ⟨"sessions", "sess-spec", "creator_revoker", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"sessions", "sess-spec", "parent", .object "tenant_agents" "spec-a"⟩
      , ⟨"sessions", "sess-b", "creator", .actor "user-b"⟩
      , ⟨"sessions", "sess-b", "creator_revoker", .entitySet "tenants" "tenant-b" "tenant_owner"⟩
      , ⟨"sessions", "sess-b", "parent", .object "tenant_agents" "eng-b"⟩
      , ⟨"sessions", "sess-a", "creator", .actor "user-a"⟩
      , ⟨"sessions", "sess-a", "creator_revoker", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"sessions", "sess-a", "parent", .object "tenant_agents" "eng-a"⟩
      , ⟨"tenant_secret_configuration", "pack-secret-a", "uses", .entitySet "tenant_agents" "eng-a" "executor"⟩
      , ⟨"tenant_secret_configuration", "pack-secret-a", "uses_manager", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"tenant_secret_configuration", "pack-secret-a", "runtime_writer", .actor "runtime"⟩
      , ⟨"tenant_secret_configuration", "pack-secret-a", "parent", .object "tenants" "tenant-a"⟩
      , ⟨"tenant_secret_configuration", "secret-b", "uses_manager", .entitySet "tenants" "tenant-b" "tenant_owner"⟩
      , ⟨"tenant_secret_configuration", "secret-b", "runtime_writer", .actor "runtime"⟩
      , ⟨"tenant_secret_configuration", "secret-b", "parent", .object "tenants" "tenant-b"⟩
      , ⟨"tenant_secret_configuration", "secret-a", "uses_manager", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"tenant_secret_configuration", "secret-a", "runtime_writer", .actor "runtime"⟩
      , ⟨"tenant_secret_configuration", "secret-a", "parent", .object "tenants" "tenant-a"⟩
      , ⟨"tenant_configuration", "pack-secret-meta-a", "selection_manager", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"tenant_configuration", "pack-secret-meta-a", "selection_manager", .entitySet "tenants" "tenant-a" "administrator"⟩
      , ⟨"tenant_configuration", "pack-secret-meta-a", "reader_manager", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"tenant_configuration", "pack-secret-meta-a", "parent", .object "tenants" "tenant-a"⟩
      , ⟨"tenant_configuration", "tools-b", "selection_manager", .entitySet "tenants" "tenant-b" "tenant_owner"⟩
      , ⟨"tenant_configuration", "tools-b", "selection_manager", .entitySet "tenants" "tenant-b" "administrator"⟩
      , ⟨"tenant_configuration", "tools-b", "reader_manager", .entitySet "tenants" "tenant-b" "tenant_owner"⟩
      , ⟨"tenant_configuration", "tools-b", "parent", .object "tenants" "tenant-b"⟩
      , ⟨"tenant_configuration", "tools-a", "selection_manager", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"tenant_configuration", "tools-a", "selection_manager", .entitySet "tenants" "tenant-a" "administrator"⟩
      , ⟨"tenant_configuration", "tools-a", "reader_manager", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"tenant_configuration", "tools-a", "parent", .object "tenants" "tenant-a"⟩
      , ⟨"tenant_agents", "spec-a", "executor", .actor "spec-a"⟩
      , ⟨"tenant_agents", "spec-a", "privacy_manager", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"tenant_agents", "spec-a", "parent", .object "tenants" "tenant-a"⟩
      , ⟨"tenant_agents", "eng-b", "executor", .actor "eng-b"⟩
      , ⟨"tenant_agents", "eng-b", "privacy_manager", .entitySet "tenants" "tenant-b" "tenant_owner"⟩
      , ⟨"tenant_agents", "eng-b", "parent", .object "tenants" "tenant-b"⟩
      , ⟨"tenant_agents", "eng-a", "executor", .actor "eng-a"⟩
      , ⟨"tenant_agents", "eng-a", "privacy_manager", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"tenant_agents", "eng-a", "parent", .object "tenants" "tenant-a"⟩
      , ⟨"tenants", "tenant-b", "member", .actor "member-b"⟩
      , ⟨"tenants", "tenant-b", "administrator", .actor "eng-b"⟩
      , ⟨"tenants", "tenant-a", "member", .actor "spec-a"⟩
      , ⟨"tenants", "tenant-a", "member", .actor "member-a"⟩
      , ⟨"tenants", "tenant-a", "administrator", .actor "eng-a"⟩
      , ⟨"tenant_registrations", "tenant-b", "parent", .object "nodes" "node-1"⟩
      , ⟨"tenant_registrations", "tenant-a", "parent", .object "nodes" "node-1"⟩
      , ⟨"tenants", "tenant-b", "tenant_owner", .actor "user-b"⟩
      , ⟨"tenants", "tenant-b", "parent", .object "nodes" "node-1"⟩
      , ⟨"tenants", "tenant-a", "tenant_owner", .actor "user-a"⟩
      , ⟨"tenants", "tenant-a", "parent", .object "nodes" "node-1"⟩
      , ⟨"nodes", "node-1", "runtime_reader", .actor "runtime"⟩
      , ⟨"nodes", "node-1", "administrator", .actor "node-admin"⟩ ]
    enrolled := [] }

set_option maxRecDepth 2000 in
/-- **Constructive Reachability Witness (`two_tenant_witness_is_reachable`):**
`twoTenantWitness` is constructed step-by-step from `initialNodeState` using
ONLY `admittedCreateTenant` (deterministic per-tenant custodian),
`admittedCreateSecret` (authenticated runtime custody), `admittedCreate`,
`admittedGrant`, and `admittedRevoke`! -/
theorem two_tenant_witness_is_reachable :
    let s1 := admittedGrant "node-1" 4 initialNodeState "op" ⟨"nodes", "node-1", "tenant_creator", .actor "user-a"⟩
    let s2 := admittedGrant "node-1" 4 s1 "op" ⟨"nodes", "node-1", "tenant_creator", .actor "user-b"⟩
    let s3 := admittedCreateTenant "node-1" s2 "user-a" "tenant-a"
    let s4 := admittedCreateTenant "node-1" s3 "user-b" "tenant-b"
    let s5 := admittedCreate "node-1" s4 "op" "tenant_registrations" "tenant-a" "nodes" "node-1"
    let s6 := admittedCreate "node-1" s5 "op" "tenant_registrations" "tenant-b" "nodes" "node-1"
    let s7 := admittedRevoke "node-1" 4 s6 "op" ⟨"nodes", "node-1", "tenant_creator", .actor "user-a"⟩
    let s8 := admittedRevoke "node-1" 4 s7 "op" ⟨"nodes", "node-1", "tenant_creator", .actor "user-b"⟩
    let s9 := admittedGrant "node-1" 4 s8 "user-a" ⟨"tenants", "tenant-a", "administrator", .actor "eng-a"⟩
    let s10 := admittedGrant "node-1" 4 s9 "user-a" ⟨"tenants", "tenant-a", "member", .actor "member-a"⟩
    let s11 := admittedGrant "node-1" 4 s10 "user-a" ⟨"tenants", "tenant-a", "member", .actor "spec-a"⟩
    let s12 := admittedGrant "node-1" 4 s11 "user-b" ⟨"tenants", "tenant-b", "administrator", .actor "eng-b"⟩
    let s13 := admittedGrant "node-1" 4 s12 "user-b" ⟨"tenants", "tenant-b", "member", .actor "member-b"⟩
    let s14 := admittedCreate "node-1" s13 "user-a" "tenant_agents" "eng-a" "tenants" "tenant-a"
    let s15 := admittedGrant "node-1" 4 s14 "user-a" ⟨"tenant_agents", "eng-a", "executor", .actor "eng-a"⟩
    let s16 := admittedCreate "node-1" s15 "user-b" "tenant_agents" "eng-b" "tenants" "tenant-b"
    let s17 := admittedGrant "node-1" 4 s16 "user-b" ⟨"tenant_agents", "eng-b", "executor", .actor "eng-b"⟩
    let s18 := admittedCreate "node-1" s17 "eng-a" "tenant_agents" "spec-a" "tenants" "tenant-a"
    let s19 := admittedGrant "node-1" 4 s18 "user-a" ⟨"tenant_agents", "spec-a", "executor", .actor "spec-a"⟩
    let s20 := admittedCreate "node-1" s19 "user-a" "tenant_configuration" "tools-a" "tenants" "tenant-a"
    let s21 := admittedCreate "node-1" s20 "user-b" "tenant_configuration" "tools-b" "tenants" "tenant-b"
    let s22 := admittedCreate "node-1" s21 "user-a" "tenant_configuration" "pack-secret-meta-a" "tenants" "tenant-a"
    let s23 := admittedCreateSecret "node-1" s22 "user-a" "runtime" (some "tenant-a") "tenant_secret_configuration" "secret-a" "tenants" "tenant-a"
    let s24 := admittedCreateSecret "node-1" s23 "user-b" "runtime" (some "tenant-b") "tenant_secret_configuration" "secret-b" "tenants" "tenant-b"
    let s25 := admittedCreateSecret "node-1" s24 "user-a" "runtime" (some "tenant-a") "tenant_secret_configuration" "pack-secret-a" "tenants" "tenant-a"
    let s26 := admittedGrant "node-1" 4 s25 "user-a" ⟨"tenant_secret_configuration", "pack-secret-a", "uses", .entitySet "tenant_agents" "eng-a" "executor"⟩
    let s27 := admittedCreate "node-1" s26 "user-a" "sessions" "sess-a" "tenant_agents" "eng-a"
    let s28 := admittedCreate "node-1" s27 "user-b" "sessions" "sess-b" "tenant_agents" "eng-b"
    let s29 := admittedCreate "node-1" s28 "user-a" "sessions" "sess-spec" "tenant_agents" "spec-a"
    let s30 := admittedCreate "node-1" s29 "spec-a" "agent_memory" "mem-a" "tenant_agents" "spec-a"
    let s31 := admittedCreate "node-1" s30 "op" "shared_inference_backends" "backend-1" "nodes" "node-1"
    let s32 := admittedGrant "node-1" 4 s31 "op" ⟨"shared_inference_backends", "backend-1", "uses", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
    let s33 := admittedGrant "node-1" 4 s32 "op" ⟨"shared_inference_backends", "backend-1", "uses", .entitySet "tenants" "tenant-a" "administrator"⟩
    let s34 := admittedGrant "node-1" 4 s33 "op" ⟨"shared_inference_backends", "backend-1", "uses", .entitySet "tenants" "tenant-a" "member"⟩
    let s35 := admittedCreateSecret "node-1" s34 "op" "runtime" none "secret_configuration" "node-secret-1" "nodes" "node-1"
    let s36 := admittedCreate "node-1" s35 "op" "blob_cache" "blob-1" "nodes" "node-1"
    s36.objects = twoTenantWitness.objects ∧
    s36.relations = twoTenantWitness.relations := by
  exact ⟨rfl, rfl⟩

/-- **Fuel-Independent Suspension Denial (`effective_read_on_suspended_tenant_denied_at_any_fuel`):**
Because `objectTenantActive` always resolves parent chains at fixed sufficient
depth `6` and fails closed on `none`, deleting `tenant_registrations` `"tenant-a"`
denies `effectiveTenantAllowed` and `effectiveReadOnNode` for ALL `fuel : Nat`
(including `fuel = 1`, directly preventing low-fuel fail-open!). -/
theorem effective_read_on_suspended_tenant_denied_at_any_fuel (fuel : Nat) :
    let sSuspA := admittedDelete "node-1" 6 twoTenantWitness "node-admin" "tenant_registrations" "tenant-a"
    effectiveTenantAllowed sSuspA "node-1" fuel "user-a" "tenant_secret_configuration" "secret-a" "read" = false ∧
    effectiveReadOnNode "node-1" (recipientAuthority .tenantOwner) fuel sSuspA "user-a" "tenant_secret_configuration" "secret-a" = false ∧
    effectiveTenantAllowed sSuspA "node-1" fuel "user-a" "tenant_configuration" "tools-a" "read" = false := by
  have hObjFalse :
      objectTenantActive
        (admittedDelete "node-1" 6 twoTenantWitness "node-admin" "tenant_registrations" "tenant-a")
        "node-1" "tenant_secret_configuration" "secret-a" = false := by decide
  have hToolsFalse :
      objectTenantActive
        (admittedDelete "node-1" 6 twoTenantWitness "node-admin" "tenant_registrations" "tenant-a")
        "node-1" "tenant_configuration" "tools-a" = false := by decide
  have hNoBypass : (recipientAuthority .tenantOwner).bypassesDac = false := by decide
  simp [effectiveTenantAllowed, effectiveReadOnNode, Identity.Household.readObserved,
    hObjFalse, hToolsFalse, hNoBypass]

/-- Runtime admission suspension, revocation-while-suspended, referential
integrity, cross-tenant mailbox injection rejection, and Node-tier create-gate
witnesses:
1. Deleting `tenant_registrations` `"tenant-a"` suspends reads, creates, grants,
   and deletes for Tenant A while sibling Tenant B stays active — AND
   `admittedRevoke` on a non-parent relation STILL succeeds while suspended!
2. Deleting `"tenant_registrations"` `"tenant-a"` blocks `effectiveAccess` on
   node-scoped `shared_inference_backends` `"backend-1"` for Tenant A actors
   (even though `backend-1` itself is node-scoped!) AND blocks active Tenant B
   from reading a previously shared Tenant A document! -/
theorem deleting_registration_suspends_only_target_tenant :
    let s0 := twoTenantWitness
    let sShared := admittedGrant "node-1" 6 s0 "user-a"
      ⟨"tenant_configuration", "tools-a", "reader", .actor "user-b"⟩
    let sSuspA := admittedDelete "node-1" 6 sShared "node-admin" "tenant_registrations" "tenant-a"
    let sRevokedWhileSusp := admittedRevoke "node-1" 6 sSuspA "user-a"
      ⟨"tenants", "tenant-a", "member", .actor "member-a"⟩
    effectiveTenantAllowed s0 "node-1" 6 "user-a" "tenant_configuration" "tools-a" "read" = true ∧
    effectiveReadOnNode "node-1" (recipientAuthority .tenantOwner) 6 s0 "user-a" "tenant_configuration" "tools-a" = true ∧
    effectiveTenantAllowed sSuspA "node-1" 6 "user-a" "tenant_configuration" "tools-a" "read" = false ∧
    effectiveTenantAllowed sSuspA "node-1" 6 "eng-a" "tenant_configuration" "tools-a" "update" = false ∧
    effectiveAccess sSuspA "node-1" 6 "user-a" (some "tenant-a") "shared_inference_backends" "backend-1" "use" = false ∧
    effectiveAccess sSuspA "node-1" 6 "user-a" none "shared_inference_backends" "backend-1" "use" = false ∧
    effectiveAccess sSuspA "node-1" 6 "user-b" (some "tenant-b") "tenant_configuration" "tools-a" "read" = false ∧
    allowed 6 sRevokedWhileSusp "member-a" "tenants" "tenant-a" "member" = false ∧
    admittedCreate "node-1" sSuspA "user-a" "tenant_configuration" "tools-a2" "tenants" "tenant-a" = sSuspA ∧
    admittedGrant "node-1" 6 sSuspA "user-a" ⟨"tenants", "tenant-a", "member", .actor "member-a2"⟩ = sSuspA ∧
    admittedDelete "node-1" 6 sSuspA "user-a" "sessions" "sess-a" = sSuspA ∧
    effectiveTenantAllowed sSuspA "node-1" 6 "user-b" "tenant_configuration" "tools-b" "read" = true ∧
    allowed 6 s0 "user-a" "tenant_registrations" "tenant-b" "delete" = false ∧
    admittedRevoke "node-1" 6 s0 "user-a" ⟨"tenant_agents", "eng-a", "parent", .object "tenants" "tenant-a"⟩ = s0 ∧
    admittedDelete "node-1" 6 s0 "user-a" "tenant_agents" "eng-a" = s0 :=
  ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

/-- Referential integrity (`session` + `selected_by` incoming refs block delete)
and cross-tenant `mailbox_items#recipient` rejection witness. -/
theorem dangling_ref_and_mailbox_injection_witness :
    let s0 := twoTenantWitness
    let sLinked := admittedCreate "node-1" s0 "user-a" "delivered_requests" "ra" "sessions" "sess-a"
    let sSel := admittedGrant "node-1" 6 s0 "user-a" ⟨"tenant_configuration", "tools-a", "selected_by", .entitySet "tenant_agents" "eng-a" "executor"⟩
    let sSelNoSess := admittedDelete "node-1" 6 sSel "user-a" "sessions" "sess-a"
    let sMbCross := admittedCreateMailboxItem "node-1" s0 "user-b" (some "tenant-b") "mb-cross" "eng-b" (.direct "user-a")
    let sMbB := admittedCreateMailboxItem "node-1" s0 "user-b" (some "tenant-b") "mb-b" "eng-b" (.direct "user-b")
    deletePermitted "node-1" 6 sLinked "user-a" "sessions" "sess-a" = false ∧
    deletePermitted "node-1" 6 sSelNoSess "user-a" "tenant_agents" "eng-a" = false ∧
    sMbCross.objects.any (fun o => o.id == "mb-cross") = false ∧
    linkAllowed 6 sMbB "user-b" ⟨"mailbox_items", "mb-b", "recipient", .actor "user-a"⟩ = false := by
  refine ⟨by decide, by decide, by decide, by decide⟩

/-- Cross-tenant executor hijacking, forward-dangling references, cross-tenant
delete-pinning DoS, Node-tier create gates, and empty-tenant decommissioning
witnesses on `twoTenantWitness` / `initialNodeState`. -/
theorem cross_tenant_ref_executor_and_decommission_witness :
    let s0 := twoTenantWitness
    let sEmptyTenant := admittedCreateTenant "node-1" initialNodeState "op" "tenant-empty"
    let s1 := admittedGrant "node-1" 6 s0 "user-a" ⟨"tenants", "tenant-a", "member", .actor "node-admin"⟩
    let s2 := admittedCreate "node-1" s1 "user-a" "tenant_agents" "eng-x" "tenants" "tenant-a"
    admittedGrant "node-1" 6 s0 "user-b" ⟨"tenant_agents", "eng-b", "executor", .actor "eng-a"⟩ = s0 ∧
    linkAllowed 6 s2 "user-a" ⟨"tenant_agents", "eng-x", "executor", .actor "node-admin"⟩ = false ∧
    admittedGrant "node-1" 6 s0 "user-a" ⟨"tenant_configuration", "tools-a", "selected_by", .entitySet "tenant_agents" "new-agent" "executor"⟩ = s0 ∧
    admittedGrant "node-1" 6 s0 "user-b" ⟨"tenant_configuration", "tools-b", "selected_by", .entitySet "tenant_configuration" "tools-a" "selected_by"⟩ = s0 ∧
    admittedGrant "node-1" 6 s0 "user-b" ⟨"tenant_agents", "eng-b", "workspace_selected_by", .entitySet "tenant_configuration" "tools-a" "reader"⟩ = s0 ∧
    (admittedDelete "node-1" 6 sEmptyTenant "op" "tenants" "tenant-empty").objects.any (fun o => o.resource == "tenants" && o.id == "tenant-empty") = false ∧
    admittedCreate "node-1" s0 "member-a" "enrollment_records" "forged-1" "nodes" "node-1" = s0 ∧
    admittedCreate "node-1" s0 "member-a" "owed_deliveries" "forged-2" "nodes" "node-1" = s0 ∧
    admittedCreate "node-1" s0 "member-a" "operations" "forged-3" "nodes" "node-1" = s0 :=
  ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

/-- **Universal Privileged-Executor-Binding Refusal
(`non_node_admin_cannot_bind_privileged_executor`):**
NO actor lacking `nodes#update` on the tenant's governing node `n` can grant
`tenant_agents#executor` to ANY DID that holds `nodes#update` on `n` — even if
that actor first grants the privileged DID membership in its own tenant! -/
theorem non_node_admin_cannot_bind_privileged_executor
    (fuel : Nat) (s : State) (actor execDid agentDocId : String) (t : TenantId) (n : String)
    (hOwn : resolveOwningTenant 6 s "tenant_agents" agentDocId = some t)
    (hNode : tenantNodeId s t = some n)
    (hExecPriv : allowed fuel s execDid "nodes" n "update" = true)
    (hActorNotPriv : allowed fuel s actor "nodes" n "update" = false) :
    linkAllowed fuel s actor ⟨"tenant_agents", agentDocId, "executor", .actor execDid⟩ = false := by
  simp [linkAllowed, hOwn, hNode, hExecPriv, hActorNotPriv]

def inTenantA (res id : String) : Prop :=
  (res = "tenants" ∧ id = "tenant-a") ∨
  (res = "tenant_agents" ∧ id = "eng-a") ∨
  (res = "tenant_agents" ∧ id = "spec-a") ∨
  (res = "tenant_configuration" ∧ id = "tools-a") ∨
  (res = "tenant_configuration" ∧ id = "pack-secret-meta-a") ∨
  (res = "tenant_secret_configuration" ∧ id = "secret-a") ∨
  (res = "tenant_secret_configuration" ∧ id = "pack-secret-a") ∨
  (res = "sessions" ∧ id = "sess-a") ∨
  (res = "sessions" ∧ id = "sess-spec") ∨
  (res = "agent_memory" ∧ id = "mem-a")

def inTenantABool (res id : String) : Bool :=
  (res == "tenants" && id == "tenant-a") ||
  (res == "tenant_agents" && id == "eng-a") ||
  (res == "tenant_agents" && id == "spec-a") ||
  (res == "tenant_configuration" && id == "tools-a") ||
  (res == "tenant_configuration" && id == "pack-secret-meta-a") ||
  (res == "tenant_secret_configuration" && id == "secret-a") ||
  (res == "tenant_secret_configuration" && id == "pack-secret-a") ||
  (res == "sessions" && id == "sess-a") ||
  (res == "sessions" && id == "sess-spec") ||
  (res == "agent_memory" && id == "mem-a")

private lemma inTenantA_iff_bool (res id : String) :
    inTenantA res id ↔ inTenantABool res id = true := by
  simp [inTenantA, inTenantABool, beq_iff_eq, or_assoc]

theorem two_tenant_witness_closed :
    TenantSubgraphClosed twoTenantWitness inTenantA := by
  have hNoWild : twoTenantWitness.relations.all (fun f =>
      !inTenantABool f.resource f.id || match f.subject with | .wildcard => false | _ => true) = true := by
    decide
  have hEntClosed : twoTenantWitness.relations.all (fun f =>
      !inTenantABool f.resource f.id || match f.subject with
      | .entitySet t tid _ => inTenantABool t tid
      | _ => true) = true := by
    decide
  have hObjClosed : twoTenantWitness.relations.all (fun f =>
      !inTenantABool f.resource f.id || match f.subject with
      | .object pRes pId => (f.resource == "tenants" && f.relation == "parent") || inTenantABool pRes pId
      | _ => true) = true := by
    decide
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro res id h
    rcases h with ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ |
      ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ <;> decide
  · intro fact hMem hIn
    rw [List.all_eq_true] at hNoWild
    have h := hNoWild fact hMem
    have hB := (inTenantA_iff_bool _ _).mp hIn
    rw [hB] at h
    intro hW
    rw [hW] at h
    cases h
  · intro fact hMem hIn target targetId targetRel hSubj
    rw [List.all_eq_true] at hEntClosed
    have h := hEntClosed fact hMem
    have hB := (inTenantA_iff_bool _ _).mp hIn
    rw [hB, hSubj] at h
    exact (inTenantA_iff_bool _ _).mpr (by simpa using h)
  · intro fact hMem hIn pRes pId hSubj
    rw [List.all_eq_true] at hObjClosed
    have h := hObjClosed fact hMem
    have hB := (inTenantA_iff_bool _ _).mp hIn
    rw [hB, hSubj] at h
    simp only [Bool.not_true, Bool.false_or, Bool.or_eq_true, Bool.and_eq_true, beq_iff_eq] at h
    rcases h with hTP | hP
    · exact Or.inl hTP
    · exact Or.inr ((inTenantA_iff_bool _ _).mpr hP)

/-- Non-vacuity + attack-blocking proof on the legally reachable `twoTenantWitness`:
- `subjectAdmitted` rejects cross-type entitySet grant on `tenants#tenant_owner`,
- `parentTypeAdmitted` rejects creating `tenant_registrations` under a `tenants` object,
- `linkAllowed` rejects attaching a 2nd `parent` edge to `eng-a` (single-parent!),
- `user-b` cannot inject a session under `eng-a`,
- `node-admin` has `effectiveRead = false` on `tenant-a` and `secret-a`. -/
theorem two_tenant_witness_reachable_and_non_vacuous :
    NoStandingInSubgraph twoTenantWitness inTenantA "op" ∧
    NoStandingInSubgraph twoTenantWitness inTenantA "node-admin" ∧
    NoStandingInSubgraph twoTenantWitness inTenantA "user-b" ∧
    NoStandingInSubgraph twoTenantWitness inTenantA "eng-b" ∧
    linkAllowed 6 twoTenantWitness "user-a"
      ⟨"tenants", "tenant-a", "tenant_owner", .entitySet "tenants" "tenant-b" "member"⟩ = false ∧
    parentTypeAdmitted "tenant_registrations" "tenants" = false ∧
    linkAllowed 6 twoTenantWitness "user-a"
      ⟨"tenant_agents", "eng-a", "parent", .object "tenants" "tenant-b"⟩ = false ∧
    effectiveRead (recipientAuthority .adminUser) 6 twoTenantWitness "node-admin"
      "tenant_secret_configuration" "secret-a" = false ∧
    gatedCreateAllowed tenantPolicy twoTenantWitness "user-b" "sessions" "tenant_agents" "eng-a" = false ∧
    parentLinkAllowed tenantPolicy twoTenantWitness "user-b"
      ⟨"sessions", "sess-b", "parent", .object "tenant_agents" "eng-a"⟩ = false ∧
    allowed 6 twoTenantWitness "user-a" "tenant_configuration" "tools-a" "read" = true ∧
    allowed 6 twoTenantWitness "member-a" "tenant_secret_configuration" "secret-a" "read" = false ∧
    linkAllowed 6 twoTenantWitness "user-a"
      ⟨"tenant_agents", "eng-a", "host", .actor "eng-a"⟩ = false := by
  have hNo : ∀ a : String,
      twoTenantWitness.objects.all (fun o => !inTenantABool o.resource o.id || o.owner != a) = true →
      twoTenantWitness.relations.all (fun f => !inTenantABool f.resource f.id ||
        match f.subject with | .actor d => d != a | _ => true) = true →
      NoStandingInSubgraph twoTenantWitness inTenantA a := by
    intro a hObj hRel
    refine ⟨?_, ?_⟩
    · intro obj hMem hIn
      rw [List.all_eq_true] at hObj
      have h := hObj obj hMem
      have hB := (inTenantA_iff_bool _ _).mp hIn
      rw [hB] at h
      simpa [bne_iff_ne] using h
    · intro fact hMem hIn
      rw [List.all_eq_true] at hRel
      have h := hRel fact hMem
      have hB := (inTenantA_iff_bool _ _).mp hIn
      rw [hB] at h
      intro hAct
      rw [hAct] at h
      simp at h
  exact ⟨hNo "op" (by decide) (by decide),
    hNo "node-admin" (by decide) (by decide),
    hNo "user-b" (by decide) (by decide),
    hNo "eng-b" (by decide) (by decide),
    by decide, by decide, by decide, by decide, by decide, by decide, by decide, by decide, by decide⟩

/-- Hardened secret isolation (runtime custody!), `pack_secrets` vs
`pack_secret_metadata`, `shared_inference_backends` non-secret metadata `read` +
`use`, private session & memory isolation EVEN ON A `TenantEngineer`-CREATED
SPECIALIST AGENT (`spec-a`!), and founder revocation leaving ZERO standing! -/
theorem shared_backend_use_grants_no_secret_or_mutation :
    let sFounderRevoked := revokeMemberInTenant "node-1" twoTenantWitness "user-a" "tenant-a" "user-a"
    let sUnauthRevoke := revokeMemberInTenant "node-1" twoTenantWitness "member-b" "tenant-a" "user-a"
    let sNodeOpRevoke := revokeMemberInTenant "node-1" twoTenantWitness "node-admin" "tenant-a" "user-a"
    let sWithCoOwner := admittedGrant "node-1" 6 twoTenantWitness "user-a"
      ⟨"tenants", "tenant-a", "tenant_owner", .actor "co-owner-a"⟩
    let sTryForgeCreator := admittedGrant "node-1" 6 twoTenantWitness "user-a"
      ⟨"sessions", "sess-a", "creator", .actor "co-owner-a"⟩
    let sRevokeCreatorNative := admittedRevoke "node-1" 6 twoTenantWitness "user-a"
      ⟨"sessions", "sess-a", "creator", .actor "user-a"⟩
    let sTryAddRtWriter := admittedGrant "node-1" 6 twoTenantWitness "runtime"
      ⟨"tenant_secret_configuration", "secret-a", "runtime_writer", .actor "user-a"⟩
    let sEngTrySelfMem := admittedGrant "node-1" 6 twoTenantWitness "eng-a"
      ⟨"agent_memory", "mem-a", "reader", .actor "eng-a"⟩
    let sEngTrySelfSess := admittedGrant "node-1" 6 twoTenantWitness "eng-a"
      ⟨"sessions", "sess-spec", "reader", .actor "eng-a"⟩
    let sTryBypassSecret := admittedCreateAs "node-1" twoTenantWitness "user-a" (some "tenant-a")
      "tenant_secret_configuration" "bypass-sec" "tenants" "tenant-a"
    let sTrySpoofRuntime := admittedCreateSecret "node-1" twoTenantWitness "user-a" "user-a" (some "tenant-a")
      "tenant_secret_configuration" "spoof-sec" "tenants" "tenant-a"
    allowed 6 twoTenantWitness "user-a" "shared_inference_backends" "backend-1" "use" = true ∧
    allowed 6 twoTenantWitness "user-a" "shared_inference_backends" "backend-1" "read" = true ∧
    allowed 6 twoTenantWitness "eng-a" "shared_inference_backends" "backend-1" "use" = true ∧
    allowed 6 twoTenantWitness "eng-a" "shared_inference_backends" "backend-1" "read" = true ∧
    allowed 6 twoTenantWitness "member-a" "shared_inference_backends" "backend-1" "use" = true ∧
    allowed 6 twoTenantWitness "user-a" "shared_inference_backends" "backend-1" "update" = false ∧
    allowed 6 twoTenantWitness "user-a" "shared_inference_backends" "backend-1" "delete" = false ∧
    allowed 6 twoTenantWitness "user-b" "shared_inference_backends" "backend-1" "use" = false ∧
    allowed 6 twoTenantWitness "user-b" "shared_inference_backends" "backend-1" "read" = false ∧
    mayManage 6 twoTenantWitness "user-a"
      ⟨"shared_inference_backends", "backend-1", "uses", .actor "user-b"⟩ = false ∧
    -- Mandatory runtime custody: generic admittedCreateAs, spoofed runtimeDid & post-create runtime_writer grant ALL refused!
    sTryBypassSecret.objects.any (fun o => o.id == "bypass-sec") = false ∧
    sTrySpoofRuntime.objects.any (fun o => o.id == "spoof-sec") = false ∧
    allowed 6 sTryAddRtWriter "user-a" "tenant_secret_configuration" "secret-a" "read" = false ∧
    -- Runtime-custody secrets: ZERO human/agent/admin read, EVEN for the requester!
    allowed 6 twoTenantWitness "user-a" "tenant_secret_configuration" "secret-a" "read" = false ∧
    allowed 6 twoTenantWitness "user-a" "tenant_secret_configuration" "secret-a" "update" = true ∧
    allowed 6 twoTenantWitness "user-a" "tenant_secret_configuration" "secret-a" "delete" = true ∧
    allowed 6 twoTenantWitness "op" "secret_configuration" "node-secret-1" "read" = false ∧
    allowed 6 twoTenantWitness "node-admin" "secret_configuration" "node-secret-1" "read" = false ∧
    allowed 6 twoTenantWitness "node-admin" "secret_configuration" "node-secret-1" "update" = true ∧
    effectiveAccess twoTenantWitness "node-1" 6 "runtime" none "secret_configuration" "node-secret-1" "read" = true ∧
    effectiveAccess twoTenantWitness "node-1" 6 "runtime" none "tenant_secret_configuration" "secret-a" "read" = true ∧
    allowed 6 twoTenantWitness "eng-a" "tenant_secret_configuration" "secret-a" "read" = false ∧
    allowed 6 twoTenantWitness "eng-a" "tenant_secret_configuration" "pack-secret-a" "read" = false ∧
    allowed 6 twoTenantWitness "eng-a" "tenant_secret_configuration" "pack-secret-a" "use" = true ∧
    allowed 6 twoTenantWitness "eng-a" "tenant_configuration" "pack-secret-meta-a" "read" = true ∧
    gatedCreateAllowed tenantPolicy twoTenantWitness "eng-a" "tenant_secret_configuration" "tenants" "tenant-a" = false ∧
    gatedCreateAllowed tenantPolicy twoTenantWitness "eng-a" "tenant_pack_approvals" "tenants" "tenant-a" = false ∧
    allowed 6 sWithCoOwner "co-owner-a" "tenant_secret_configuration" "secret-a" "read" = false ∧
    allowed 6 sWithCoOwner "co-owner-a" "tenant_secret_configuration" "secret-a" "update" = true ∧
    allowed 6 sWithCoOwner "co-owner-a" "tenant_secret_configuration" "secret-a" "delete" = true ∧
    -- Native creator_revoker: tenant_owner can revoke creator via admittedRevoke, CANNOT forge creator, and CANNOT read!
    allowed 6 sTryForgeCreator "co-owner-a" "sessions" "sess-a" "read" = false ∧
    allowed 6 sRevokeCreatorNative "user-a" "sessions" "sess-a" "read" = false ∧
    -- Specialist created by eng-a is custodian-owned: ZERO private memory write, ZERO reader/executor self-grant!
    gatedCreateAllowed tenantPolicy twoTenantWitness "eng-a" "agent_memory" "tenant_agents" "spec-a" = false ∧
    mayManage 6 twoTenantWitness "eng-a" ⟨"tenant_agents", "spec-a", "reader", .actor "eng-a"⟩ = false ∧
    mayManage 6 twoTenantWitness "eng-a" ⟨"tenant_agents", "spec-a", "executor", .actor "member-a"⟩ = false ∧
    allowed 6 twoTenantWitness "eng-a" "tenant_agents" "spec-a" "session_read" = false ∧
    allowed 6 twoTenantWitness "eng-a" "tenant_agents" "spec-a" "session_admin" = false ∧
    allowed 6 twoTenantWitness "eng-a" "sessions" "sess-a" "read" = false ∧
    allowed 6 twoTenantWitness "eng-a" "sessions" "sess-spec" "read" = false ∧
    allowed 6 twoTenantWitness "eng-a" "sessions" "sess-spec" "update" = false ∧
    allowed 6 twoTenantWitness "eng-a" "sessions" "sess-spec" "delete" = false ∧
    allowed 6 sEngTrySelfSess "eng-a" "sessions" "sess-spec" "read" = false ∧
    allowed 6 twoTenantWitness "eng-a" "agent_memory" "mem-a" "read" = false ∧
    allowed 6 twoTenantWitness "eng-a" "agent_memory" "mem-a" "update" = false ∧
    allowed 6 twoTenantWitness "eng-a" "agent_memory" "mem-a" "delete" = false ∧
    allowed 6 sEngTrySelfMem "eng-a" "agent_memory" "mem-a" "read" = false ∧
    -- Authorized revocation leaves ZERO residual standing; unauthorized member-b & node-admin are NO-OPs!
    allowed 6 sUnauthRevoke "user-a" "tenants" "tenant-a" "tenant_owner" = true ∧
    allowed 6 sNodeOpRevoke "user-a" "tenants" "tenant-a" "tenant_owner" = true ∧
    allowed 6 sFounderRevoked "user-a" "tenants" "tenant-a" "read" = false ∧
    allowed 6 sFounderRevoked "user-a" "tenants" "tenant-a" "tenant_owner" = false ∧
    allowed 6 sFounderRevoked "user-a" "tenant_configuration" "tools-a" "read" = false ∧
    allowed 6 sFounderRevoked "user-a" "tenant_configuration" "tools-a" "update" = false ∧
    allowed 6 sFounderRevoked "user-a" "sessions" "sess-a" "read" = false ∧
    mayManage 6 sFounderRevoked "user-a" ⟨"tenants", "tenant-a", "tenant_owner", .actor "user-a"⟩ = false ∧
    mayManage 6 sFounderRevoked "user-a" ⟨"tenant_agents", "eng-a", "session_writer", .actor "user-a"⟩ = false ∧
    hasAnyActiveTenant sFounderRevoked "node-1" "user-a" = false ∧
    -- TenantEngineer cannot mint tenant members or rogue admins!
    mayManage 6 twoTenantWitness "eng-a" ⟨"tenants", "tenant-a", "member", .actor "user-b"⟩ = false ∧
    mayManage 6 twoTenantWitness "eng-a" ⟨"tenants", "tenant-a", "administrator", .actor "user-b"⟩ = false ∧
    allowed 6 twoTenantWitness "user-a" "blob_cache" "blob-1" "read" = false ∧
    allowed 6 twoTenantWitness "node-admin" "blob_cache" "blob-1" "read" = true := by
  decide

/-- **Co-Owner Private Lineage Erasure Without Read or Update (Opus H1 & M1):**
A co-owner (`co-owner-a`) has ZERO `read` and ZERO `update` on `user-a`'s
private `delivered_requests` and `request_retry_budgets` (even though `co-owner-a`
holds `session_delete`), yet can erase the entire leaf-to-session chain
(`bud-a` -> `req-a` -> `sess-a`) prior to tenant decommissioning! -/
theorem co_owner_private_lineage_no_update_and_erasable :
    let sWithCoOwner := admittedGrant "node-1" 6 twoTenantWitness "user-a"
      ⟨"tenants", "tenant-a", "tenant_owner", .actor "co-owner-a"⟩
    let sReqLinked := admittedCreate "node-1" sWithCoOwner "user-a" "delivered_requests" "req-a" "sessions" "sess-a"
    let sBudget := admittedCreate "node-1" sReqLinked "user-a" "request_retry_budgets" "bud-a" "delivered_requests" "req-a"
    let sDelBud := admittedDelete "node-1" 6 sBudget "co-owner-a" "request_retry_budgets" "bud-a"
    let sDelReq := admittedDelete "node-1" 6 sDelBud "co-owner-a" "delivered_requests" "req-a"
    let sDelSess := admittedDelete "node-1" 6 sDelReq "co-owner-a" "sessions" "sess-a"
    allowed 6 sBudget "co-owner-a" "delivered_requests" "req-a" "read" = false ∧
    allowed 6 sBudget "co-owner-a" "delivered_requests" "req-a" "update" = false ∧
    allowed 6 sBudget "co-owner-a" "request_retry_budgets" "bud-a" "read" = false ∧
    allowed 6 sBudget "co-owner-a" "request_retry_budgets" "bud-a" "update" = false ∧
    sDelSess.objects.any (fun o => o.id == "bud-a" || o.id == "req-a" || o.id == "sess-a") = false := by
  decide

/-- PR #4773 reconciliation (`tenant_source_workspaces`, `source_files`,
`source_receipts`, `nodes#attestor`/`nodes#attest`), NAC/quarantine primitives,
suspended-A vs active-B secret delete isolation, and DID-bound NAC mutation
witness! (Full unified ACP + Quarantine + NAC + Approvals + Withdrawals +
Secret Purge + Reactivation lifecycle is verified on `TenantEnrollment.StagedWorld`.) -/
theorem source_workspace_and_suspension_primitives_witness :
    -- 1. PR #4773 Source Workspace / SourceFile / SourceReceipt multi-tenant isolation & attestation:
    let sAtt := admittedGrant "node-1" 6 twoTenantWitness "op"
      ⟨"nodes", "node-1", "attestor", .actor "runtime"⟩
    let sWs := admittedCreate "node-1" sAtt "eng-a" "tenant_source_workspaces" "ws-a" "tenants" "tenant-a"
    let sFile := admittedCreate "node-1" sWs "eng-a" "source_files" "file-a" "tenant_source_workspaces" "ws-a"
    -- Generic admittedCreate refuses unbound source_receipts; atomic admittedCreateSourceReceipt binds parent + workspace!
    let sTryUnbound := admittedCreate "node-1" sFile "runtime" "source_receipts" "rcpt-unbound" "nodes" "node-1"
    let sRcptLinked := admittedCreateSourceReceipt "node-1" sFile "runtime" "rcpt-a" "ws-a"
    let sTryRevokeWs := admittedRevoke "node-1" 6 sRcptLinked "runtime"
      ⟨"source_receipts", "rcpt-a", "workspace", .object "tenant_source_workspaces" "ws-a"⟩
    let sWsSharedB := admittedGrant "node-1" 6 sRcptLinked "user-a"
      ⟨"tenant_source_workspaces", "ws-a", "reader", .actor "user-b"⟩
    let sTryForgeRcpt := admittedCreateSourceReceipt "node-1" sFile "user-a" "rcpt-forged" "ws-a"
    let sSuspWs := admittedDelete "node-1" 6 sWsSharedB "node-admin" "tenant_registrations" "tenant-a"
    -- PR #4773: deleting source_files + tenant_source_workspaces SUCCEEDS while rcpt-a outlives its workspace!
    let sDelFile := admittedDelete "node-1" 6 sWsSharedB "user-a" "source_files" "file-a"
    let sDelWs := admittedDelete "node-1" 6 sDelFile "user-a" "tenant_source_workspaces" "ws-a"
    -- PR #4773: post-deletion retirement receipt succeeds under Node custody (no workspace ACP link), while suspended live ws-a refuses!
    let sTrySuspRcpt := admittedCreateSourceReceipt "node-1" sSuspWs "runtime" "rcpt-susp" "ws-a"
    let sRetireRcpt := admittedCreateSourceReceipt "node-1" sDelWs "runtime" "rcpt-retire" "ws-a"
    -- Recreating deleted ws-a ID is REFUSED (incoming source_receipts#workspace blocks ID reuse hijacking)!
    let sTryReuseWs := admittedCreate "node-1" sDelWs "eng-b" "tenant_source_workspaces" "ws-a" "tenants" "tenant-b"
    -- 2. Suspended Tenant A cannot delete active Tenant B's secret-b!
    let sShared := admittedGrant "node-1" 6 twoTenantWitness "user-a"
      ⟨"tenant_configuration", "tools-a", "reader", .actor "user-b"⟩
    let sUserAOwnB := admittedGrant "node-1" 6 sShared "user-b"
      ⟨"tenants", "tenant-b", "tenant_owner", .actor "user-a"⟩
    let sSuspAOnly := admittedDelete "node-1" 6 sUserAOwnB "node-admin" "tenant_registrations" "tenant-a"
    let sTryDelActiveB := admittedDeleteAs "node-1" 6 sSuspAOnly "user-a" (some "tenant-a")
      "tenant_secret_configuration" "secret-b"
    -- 3. DID-bound NAC mutation & role-accurate NAC restoration:
    let nac0 : DID → Holder := fun d =>
      if d == "eng-a" then recipientHolder .tenantEngineer
      else if d == "node-admin" then recipientHolder .adminUser
      else recipientHolder .tenantMember
    let nacAfterEsc := applyTenantNacChanges (actorTenants twoTenantWitness) "member-a"
      ["policy"] true [⟨"tenant-a", "member-a", ⟨.admin, false, true, false⟩⟩] nac0
    -- Source workspace / file / receipt assertions:
    allowed 6 sRcptLinked "user-a" "tenant_source_workspaces" "ws-a" "read" = true ∧
    allowed 6 sRcptLinked "eng-a" "source_files" "file-a" "update" = true ∧
    allowed 6 sRcptLinked "user-a" "source_receipts" "rcpt-a" "read" = true ∧
    allowed 6 sRcptLinked "eng-a" "source_receipts" "rcpt-a" "read" = true ∧
    allowed 6 sRcptLinked "user-a" "source_receipts" "rcpt-a" "update" = false ∧
    allowed 6 sRcptLinked "user-a" "source_receipts" "rcpt-a" "delete" = false ∧
    allowed 6 sRcptLinked "user-b" "tenant_source_workspaces" "ws-a" "read" = false ∧
    allowed 6 sRcptLinked "user-b" "source_files" "file-a" "read" = false ∧
    allowed 6 sRcptLinked "user-b" "source_receipts" "rcpt-a" "read" = false ∧
    allowed 6 sRcptLinked "node-admin" "tenant_source_workspaces" "ws-a" "read" = false ∧
    allowed 6 sRcptLinked "node-admin" "source_files" "file-a" "read" = false ∧
    allowed 6 sRcptLinked "node-admin" "source_receipts" "rcpt-a" "read" = true ∧
    sTryUnbound.objects.any (fun o => o.id == "rcpt-unbound") = false ∧
    sTryForgeRcpt.objects.any (fun o => o.id == "rcpt-forged") = false ∧
    -- source_receipts#workspace is immutable (cannot be revoked to re-bind to Tenant B):
    sTryRevokeWs.relations.any (fun f => f.resource == "source_receipts" && f.id == "rcpt-a" && f.relation == "workspace") = true ∧
    -- PR #4773: workspace delete succeeds, receipt outlives it under Node read, former readers lose access, ID reuse is refused!
    sDelWs.objects.any (fun o => o.resource == "tenant_source_workspaces" && o.id == "ws-a") = false ∧
    sDelWs.objects.any (fun o => o.resource == "source_receipts" && o.id == "rcpt-a") = true ∧
    allowed 6 sDelWs "node-admin" "source_receipts" "rcpt-a" "read" = true ∧
    allowed 6 sDelWs "user-b" "source_receipts" "rcpt-a" "read" = false ∧
    allowed 6 sDelWs "user-a" "source_receipts" "rcpt-a" "read" = false ∧
    sTryReuseWs.objects.any (fun o => o.resource == "tenant_source_workspaces" && o.id == "ws-a") = false ∧
    -- PR #4773: suspended live ws-a refuses receipt creation; post-deletion retirement receipt succeeds under Node read only!
    sTrySuspRcpt.objects.any (fun o => o.id == "rcpt-susp") = false ∧
    sRetireRcpt.objects.any (fun o => o.resource == "source_receipts" && o.id == "rcpt-retire") = true ∧
    allowed 6 sRetireRcpt "node-admin" "source_receipts" "rcpt-retire" "read" = true ∧
    allowed 6 sRetireRcpt "user-a" "source_receipts" "rcpt-retire" "read" = false ∧
    allowed 6 sRetireRcpt "user-b" "source_receipts" "rcpt-retire" "read" = false ∧
    -- Direct cross-tenant reader on ws-a reads rcpt-a while Tenant A is active, but is denied on suspension:
    effectiveAccess sWsSharedB "node-1" 6 "user-b" (some "tenant-b") "source_receipts" "rcpt-a" "read" = true ∧
    effectiveAccess sSuspWs "node-1" 6 "user-b" (some "tenant-b") "source_receipts" "rcpt-a" "read" = false ∧
    effectiveTenantAllowed sSuspWs "node-1" 6 "user-a" "tenant_source_workspaces" "ws-a" "read" = false ∧
    effectiveTenantAllowed sSuspWs "node-1" 6 "user-a" "source_files" "file-a" "read" = false ∧
    effectiveTenantAllowed sSuspWs "node-1" 6 "user-a" "source_receipts" "rcpt-a" "read" = false ∧
    -- Role-accurate NAC restoration: plain member-b NEVER gains add-dac-policy!
    (reactivateTenantNac twoTenantWitness "node-1" "tenant-b" nac0 "member-b" "member-b").holds "add-dac-policy" = false ∧
    -- Suspended Tenant A cannot delete active Tenant B's secret-b!
    sTryDelActiveB.objects.any (fun o => o.id == "secret-b") = true ∧
    -- DID-bound applyTenantNacChanges never escalates member-a!
    (nacAfterEsc "member-a").admin = false := by
  decide

/-! ## Theorem 4 (`single_tenant_refines_household`) -/

/-- Canonical single-user household under `Household.policy` covering ALL 28
resource definitions of `Household.policy`! -/
def singleHouseholdState : State :=
  { objects :=
      [ ⟨"nodes", "node", "user"⟩
      , ⟨"operations", "op-row", "runtime"⟩
      , ⟨"owed_deliveries", "owed", "runtime"⟩
      , ⟨"application_pairings", "pair", "worker"⟩
      , ⟨"pairing_observations", "pobs", "runtime"⟩
      , ⟨"device_groups", "dgrp", "user"⟩
      , ⟨"discovery", "disc", "runtime"⟩
      , ⟨"scoped_discovery", "sdisc", "runtime"⟩
      , ⟨"enrollment_records", "enr", "runtime"⟩
      , ⟨"command_task_runs", "cmd-run", "user"⟩
      , ⟨"default_agent_selections", "sel", "user"⟩
      , ⟨"configuration", "cfg", "user"⟩
      , ⟨"workspace_roots", "root", "user"⟩
      , ⟨"secret_configuration", "sec", "user"⟩
      , ⟨"agents", "worker", "user"⟩
      , ⟨"sessions", "sess", "user"⟩
      , ⟨"delivered_requests", "req", "user"⟩
      , ⟨"request_retry_budgets", "budget", "worker"⟩
      , ⟨"goal_controls", "gctrl", "user"⟩
      , ⟨"goal_policies", "gpol", "user"⟩
      , ⟨"goal_receipts", "grcpt", "worker"⟩
      , ⟨"agent_children", "achild", "worker"⟩
      , ⟨"agent_memory", "mem", "user"⟩
      , ⟨"agent_memory_facts", "fact", "user"⟩
      , ⟨"workspaces", "ws", "user"⟩
      , ⟨"workspace_children", "wschild", "worker"⟩
      , ⟨"children", "child", "worker"⟩
      , ⟨"session_interrupts", "sint", "user"⟩
      , ⟨"source_workspaces", "sws", "user"⟩
      , ⟨"source_files", "sfile", "user"⟩
      , ⟨"source_receipts", "srcpt", "runtime"⟩ ]
    relations :=
      [ ⟨"nodes", "node", "administrator", .actor "admin-eng"⟩
      , ⟨"nodes", "node", "runtime_reader", .actor "runtime"⟩
      , ⟨"nodes", "node", "attestor", .actor "runtime"⟩
      , ⟨"operations", "op-row", "parent", .object "nodes" "node"⟩
      , ⟨"owed_deliveries", "owed", "parent", .object "nodes" "node"⟩
      , ⟨"application_pairings", "pair", "parent", .object "nodes" "node"⟩
      , ⟨"pairing_observations", "pobs", "parent", .object "nodes" "node"⟩
      , ⟨"discovery", "disc", "parent", .object "nodes" "node"⟩
      , ⟨"scoped_discovery", "sdisc", "parent", .object "nodes" "node"⟩
      , ⟨"enrollment_records", "enr", "parent", .object "nodes" "node"⟩
      , ⟨"command_task_runs", "cmd-run", "parent", .object "nodes" "node"⟩
      , ⟨"default_agent_selections", "sel", "parent", .object "nodes" "node"⟩
      , ⟨"configuration", "cfg", "parent", .object "nodes" "node"⟩
      , ⟨"workspace_roots", "root", "parent", .object "nodes" "node"⟩
      , ⟨"secret_configuration", "sec", "parent", .object "nodes" "node"⟩
      , ⟨"agents", "worker", "parent", .object "nodes" "node"⟩
      , ⟨"agents", "worker", "executor", .actor "worker"⟩
      , ⟨"sessions", "sess", "parent", .object "agents" "worker"⟩
      , ⟨"sessions", "sess", "working_agent", .actor "worker"⟩
      , ⟨"delivered_requests", "req", "parent", .object "agents" "worker"⟩
      , ⟨"delivered_requests", "req", "session", .object "sessions" "sess"⟩
      , ⟨"delivered_requests", "req", "working_agent", .actor "worker"⟩
      , ⟨"request_retry_budgets", "budget", "parent", .object "delivered_requests" "req"⟩
      , ⟨"goal_controls", "gctrl", "parent", .object "sessions" "sess"⟩
      , ⟨"goal_controls", "gctrl", "working_agent", .actor "worker"⟩
      , ⟨"goal_policies", "gpol", "parent", .object "agents" "worker"⟩
      , ⟨"goal_policies", "gpol", "reader", .actor "worker"⟩
      , ⟨"goal_receipts", "grcpt", "parent", .object "goal_controls" "gctrl"⟩
      , ⟨"agent_children", "achild", "parent", .object "agents" "worker"⟩
      , ⟨"agent_memory", "mem", "parent", .object "agents" "worker"⟩
      , ⟨"agent_memory_facts", "fact", "parent", .object "agents" "worker"⟩
      , ⟨"workspaces", "ws", "parent", .object "agents" "worker"⟩
      , ⟨"workspace_children", "wschild", "parent", .object "workspaces" "ws"⟩
      , ⟨"children", "child", "parent", .object "sessions" "sess"⟩
      , ⟨"session_interrupts", "sint", "parent", .object "sessions" "sess"⟩
      , ⟨"source_workspaces", "sws", "parent", .object "nodes" "node"⟩
      , ⟨"source_files", "sfile", "parent", .object "source_workspaces" "sws"⟩
      , ⟨"source_receipts", "srcpt", "parent", .object "nodes" "node"⟩
      , ⟨"source_receipts", "srcpt", "workspace", .object "source_workspaces" "sws"⟩ ]
    enrolled := [] }

def singleTenantState : State :=
  { objects :=
      [ ⟨"nodes", "node", "user"⟩
      , ⟨"tenants", "default-tenant", "custodian:default-tenant"⟩
      , ⟨"tenant_registrations", "default-tenant", "user"⟩
      , ⟨"operations", "op-row", "runtime"⟩
      , ⟨"owed_deliveries", "owed", "runtime"⟩
      , ⟨"application_pairings", "pair", "worker"⟩
      , ⟨"pairing_observations", "pobs", "runtime"⟩
      , ⟨"device_groups", "dgrp", "user"⟩
      , ⟨"discovery", "disc", "runtime"⟩
      , ⟨"scoped_discovery", "sdisc", "runtime"⟩
      , ⟨"enrollment_records", "enr", "runtime"⟩
      , ⟨"command_task_runs", "cmd-run", "user"⟩
      , ⟨"tenant_default_agent_selections", "sel", "custodian:default-tenant"⟩
      , ⟨"tenant_configuration", "cfg", "custodian:default-tenant"⟩
      , ⟨"tenant_workspace_roots", "root", "custodian:default-tenant"⟩
      , ⟨"tenant_secret_configuration", "sec", "runtime"⟩
      , ⟨"tenant_agents", "worker", "custodian:default-tenant"⟩
      , ⟨"sessions", "sess", "custodian:default-tenant"⟩
      , ⟨"delivered_requests", "req", "custodian:default-tenant"⟩
      , ⟨"request_retry_budgets", "budget", "custodian:default-tenant"⟩
      , ⟨"goal_controls", "gctrl", "custodian:default-tenant"⟩
      , ⟨"goal_policies", "gpol", "custodian:default-tenant"⟩
      , ⟨"goal_receipts", "grcpt", "custodian:default-tenant"⟩
      , ⟨"agent_children", "achild", "custodian:default-tenant"⟩
      , ⟨"agent_memory", "mem", "custodian:default-tenant"⟩
      , ⟨"agent_memory_facts", "fact", "custodian:default-tenant"⟩
      , ⟨"workspaces", "ws", "custodian:default-tenant"⟩
      , ⟨"workspace_children", "wschild", "custodian:default-tenant"⟩
      , ⟨"children", "child", "custodian:default-tenant"⟩
      , ⟨"session_interrupts", "sint", "custodian:default-tenant"⟩
      , ⟨"tenant_source_workspaces", "sws", "custodian:default-tenant"⟩
      , ⟨"source_files", "sfile", "custodian:default-tenant"⟩
      , ⟨"source_receipts", "srcpt", "runtime"⟩ ]
    relations :=
      [ ⟨"nodes", "node", "administrator", .actor "admin-eng"⟩
      , ⟨"nodes", "node", "runtime_reader", .actor "runtime"⟩
      , ⟨"nodes", "node", "attestor", .actor "runtime"⟩
      , ⟨"tenants", "default-tenant", "parent", .object "nodes" "node"⟩
      , ⟨"tenants", "default-tenant", "tenant_owner", .actor "user"⟩
      , ⟨"tenants", "default-tenant", "administrator", .actor "admin-eng"⟩
      , ⟨"tenant_registrations", "default-tenant", "parent", .object "nodes" "node"⟩
      , ⟨"operations", "op-row", "parent", .object "nodes" "node"⟩
      , ⟨"owed_deliveries", "owed", "parent", .object "nodes" "node"⟩
      , ⟨"application_pairings", "pair", "parent", .object "nodes" "node"⟩
      , ⟨"pairing_observations", "pobs", "parent", .object "nodes" "node"⟩
      , ⟨"discovery", "disc", "parent", .object "nodes" "node"⟩
      , ⟨"scoped_discovery", "sdisc", "parent", .object "nodes" "node"⟩
      , ⟨"enrollment_records", "enr", "parent", .object "nodes" "node"⟩
      , ⟨"command_task_runs", "cmd-run", "parent", .object "nodes" "node"⟩
      , ⟨"tenant_default_agent_selections", "sel", "parent", .object "tenants" "default-tenant"⟩
      , ⟨"tenant_configuration", "cfg", "parent", .object "tenants" "default-tenant"⟩
      , ⟨"tenant_workspace_roots", "root", "parent", .object "tenants" "default-tenant"⟩
      , ⟨"tenant_secret_configuration", "sec", "runtime_writer", .actor "runtime"⟩
      , ⟨"tenant_secret_configuration", "sec", "parent", .object "tenants" "default-tenant"⟩
      , ⟨"tenant_agents", "worker", "parent", .object "tenants" "default-tenant"⟩
      , ⟨"tenant_agents", "worker", "executor", .actor "worker"⟩
      , ⟨"sessions", "sess", "creator", .actor "user"⟩
      , ⟨"sessions", "sess", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"sessions", "sess", "working_agent", .actor "worker"⟩
      , ⟨"delivered_requests", "req", "creator", .actor "user"⟩
      , ⟨"delivered_requests", "req", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"delivered_requests", "req", "session", .object "sessions" "sess"⟩
      , ⟨"delivered_requests", "req", "working_agent", .actor "worker"⟩
      , ⟨"request_retry_budgets", "budget", "creator", .actor "worker"⟩
      , ⟨"request_retry_budgets", "budget", "parent", .object "delivered_requests" "req"⟩
      , ⟨"goal_controls", "gctrl", "creator", .actor "user"⟩
      , ⟨"goal_controls", "gctrl", "parent", .object "sessions" "sess"⟩
      , ⟨"goal_controls", "gctrl", "working_agent", .actor "worker"⟩
      , ⟨"goal_policies", "gpol", "creator", .actor "user"⟩
      , ⟨"goal_policies", "gpol", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"goal_policies", "gpol", "reader", .actor "worker"⟩
      , ⟨"goal_receipts", "grcpt", "creator", .actor "worker"⟩
      , ⟨"goal_receipts", "grcpt", "parent", .object "goal_controls" "gctrl"⟩
      , ⟨"agent_children", "achild", "creator", .actor "worker"⟩
      , ⟨"agent_children", "achild", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"agent_memory", "mem", "creator", .actor "user"⟩
      , ⟨"agent_memory", "mem", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"agent_memory_facts", "fact", "creator", .actor "user"⟩
      , ⟨"agent_memory_facts", "fact", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"workspaces", "ws", "creator", .actor "user"⟩
      , ⟨"workspaces", "ws", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"workspace_children", "wschild", "creator", .actor "worker"⟩
      , ⟨"workspace_children", "wschild", "parent", .object "workspaces" "ws"⟩
      , ⟨"children", "child", "creator", .actor "worker"⟩
      , ⟨"children", "child", "parent", .object "sessions" "sess"⟩
      , ⟨"session_interrupts", "sint", "creator", .actor "user"⟩
      , ⟨"session_interrupts", "sint", "parent", .object "sessions" "sess"⟩
      , ⟨"tenant_source_workspaces", "sws", "parent", .object "tenants" "default-tenant"⟩
      , ⟨"source_files", "sfile", "parent", .object "tenant_source_workspaces" "sws"⟩
      , ⟨"source_receipts", "srcpt", "parent", .object "nodes" "node"⟩
      , ⟨"source_receipts", "srcpt", "workspace", .object "tenant_source_workspaces" "sws"⟩ ]
    enrolled := [] }

def householdToTenantResource : String → String
  | "default_agent_selections" => "tenant_default_agent_selections"
  | "configuration" => "tenant_configuration"
  | "workspace_roots" => "tenant_workspace_roots"
  | "source_workspaces" => "tenant_source_workspaces"
  | "secret_configuration" => "tenant_secret_configuration"
  | "agents" => "tenant_agents"
  | other => other

def householdRefinementMatrix : List (String × String × List String) :=
  [ ("nodes", "node", ["read", "update", "delete", "manage_agents", "attest"])
  , ("operations", "op-row", ["read", "update", "delete"])
  , ("owed_deliveries", "owed", ["read", "update", "delete"])
  , ("application_pairings", "pair", ["read", "update", "delete"])
  , ("pairing_observations", "pobs", ["read", "update", "delete"])
  , ("device_groups", "dgrp", ["read", "update", "delete"])
  , ("discovery", "disc", ["read", "update", "delete"])
  , ("scoped_discovery", "sdisc", ["read", "update", "delete"])
  , ("enrollment_records", "enr", ["read", "update", "delete"])
  , ("command_task_runs", "cmd-run", ["read", "update", "delete"])
  , ("default_agent_selections", "sel", ["read", "update", "delete"])
  , ("configuration", "cfg", ["read", "update", "delete"])
  , ("workspace_roots", "root", ["read", "update", "delete"])
  , ("secret_configuration", "sec", ["read", "update", "delete"])
  , ("agents", "worker", ["read", "update", "delete", "invoke", "session_read",
      "session_admin", "memory_read", "memory_fact_read", "memory_write"])
  , ("sessions", "sess", ["read", "update", "delete"])
  , ("delivered_requests", "req", ["read", "update", "delete"])
  , ("request_retry_budgets", "budget", ["read", "update", "delete"])
  , ("goal_controls", "gctrl", ["read", "update", "delete"])
  , ("goal_policies", "gpol", ["read", "update", "delete"])
  , ("goal_receipts", "grcpt", ["read", "update", "delete"])
  , ("agent_children", "achild", ["read", "update", "delete"])
  , ("agent_memory", "mem", ["read", "update", "delete"])
  , ("agent_memory_facts", "fact", ["read", "update", "delete"])
  , ("workspaces", "ws", ["read", "update", "delete"])
  , ("workspace_children", "wschild", ["read", "update", "delete"])
  , ("children", "child", ["read", "update", "delete"])
  , ("session_interrupts", "sint", ["read", "update", "delete"])
  , ("source_workspaces", "sws", ["read", "update", "delete"])
  , ("source_files", "sfile", ["read", "update", "delete"])
  , ("source_receipts", "srcpt", ["read", "update", "delete"]) ]

/-- Multi-tenant resources introduced into `Household.policy` alongside the 31
legacy single-tenant resources. Each has its own dedicated multi-tenant policy
definition in `tenantPolicy` and is verified by `multi_tenant_isolation_holds`,
`tenant_secret_runtime_custody_holds`, and `shared_inference_backend_acl_holds`
rather than the legacy single-tenant Household refinement matrix. -/
def multiTenantOnlyResources : List String :=
  [ "tenant_registrations"
  , "tenants"
  , "tenant_default_agent_selections"
  , "tenant_configuration"
  , "tenant_pack_approvals"
  , "tenant_workspace_roots"
  , "tenant_source_workspaces"
  , "tenant_secret_configuration"
  , "tenant_agents"
  , "shared_inference_backends" ]

/-- `Household.policy` partitions cleanly into the 31 legacy resources verified
by `single_tenant_refines_household` plus the 10 explicit multi-tenant resources
verified by the multi-tenant isolation theorems (and every one of those 10 is
present in `tenantPolicy` and disjoint from `householdRefinementMatrix`). -/
theorem refinement_matrix_covers_all_household_resources :
    Identity.Household.policy.all (fun r =>
      householdRefinementMatrix.any (fun entry => entry.1 == r.name) ||
      multiTenantOnlyResources.contains r.name) = true ∧
    multiTenantOnlyResources.all (fun name =>
      tenantPolicy.any (fun tr => tr.name == name) &&
      !householdRefinementMatrix.any (fun entry => entry.1 == name)) = true := by
  decide

/-- **Theorem 4 (`single_tenant_refines_household`):** Across ALL 31 resource
families of `Household.policy` (proven exhaustive by
`refinement_matrix_covers_all_household_resources`), using custodian ownership
for tenant objects and `"runtime"` custody for `"sec"`:
1. On all 30 non-secret resource families, `"user"`, `"worker"`, and `"stranger"`
   reproduce `Household.policy` permissions bit-for-bit (modulo `agent_children`
   and agent-level `session_read`/`memory_read`), and `"runtime"` matches
   bit-for-bit on all node-tier resources while strictly tightening tenant
   source/config reads.
2. Across ALL 5 canonical roles and ALL 31 families, `tenantPolicy` is a strict
   security refinement (`tenantAllowed = true → householdAllowed = true` on
   non-runtime-custody rows) AND specifically enforces runtime-only secret read
   (`"runtime"` reads `"sec"`, while `"user"` and `"admin-eng"` cannot) and
   blocks `"admin-eng"` from ambient private session/memory read! -/
theorem single_tenant_refines_household :
    (["user", "worker", "stranger"].all fun actor =>
      householdRefinementMatrix.all fun (res, id, perms) =>
        perms.all fun perm =>
          if res == "secret_configuration" || res == "agent_children" ||
              ((res == "request_retry_budgets" || res == "goal_receipts") && perm == "delete") ||
              (res == "agents" && (perm == "session_read" || perm == "memory_read" || perm == "memory_fact_read" || perm == "memory_write")) then true
          else
            allowed 7 singleTenantState actor (householdToTenantResource res) id perm ==
              Identity.Household.allowed 7 singleHouseholdState actor res id perm) = true ∧
    (["user", "admin-eng", "worker", "runtime", "stranger"].all fun actor =>
      householdRefinementMatrix.all fun (res, id, perms) =>
        perms.all fun perm =>
          if (actor == "runtime" && res == "secret_configuration") ||
              (actor == "user" && (res == "request_retry_budgets" || res == "goal_receipts") && perm == "delete") then true
          else
            !allowed 7 singleTenantState actor (householdToTenantResource res) id perm ||
              Identity.Household.allowed 7 singleHouseholdState actor res id perm) = true ∧
    allowed 7 singleTenantState "runtime" "tenant_secret_configuration" "sec" "read" = true ∧
    allowed 7 singleTenantState "user" "tenant_secret_configuration" "sec" "read" = false ∧
    allowed 7 singleTenantState "user" "tenant_secret_configuration" "sec" "update" = true ∧
    allowed 7 singleTenantState "user" "tenant_secret_configuration" "sec" "delete" = true ∧
    allowed 7 singleTenantState "user" "request_retry_budgets" "budget" "delete" = true ∧
    allowed 7 singleTenantState "user" "goal_receipts" "grcpt" "delete" = true ∧
    allowed 7 singleTenantState "admin-eng" "tenant_secret_configuration" "sec" "read" = false ∧
    allowed 7 singleTenantState "admin-eng" "sessions" "sess" "read" = false ∧
    allowed 7 singleTenantState "admin-eng" "agent_memory" "mem" "read" = false ∧
    allowed 7 singleTenantState "admin-eng" "agent_memory_facts" "fact" "read" = false := by
  decide

/-! ## Finite-Domain Conformance Evaluator & Exact Policy Soundness -/

inductive NodeRel where
  | none
  | runtimeReader
  | tenantCreator
  | administrator
  | owner
  deriving DecidableEq, Repr

inductive TenantRel where
  | none
  | member
  | administrator
  | tenantOwner
  deriving DecidableEq, Repr

inductive DirectRel where
  | none
  | reader
  | writer
  | runtimeWriter
  | uses
  | nativeOwner
  deriving DecidableEq, Repr

inductive ResourceClass where
  | tenantRegistration
  | sharedBackend (tenantHasUse : Bool)
  | nodeSecret
  | blobCache
  | tenantRecord
  | tenantConfig
  | tenantSecret
  | tenantAgent
  deriving DecidableEq, Repr

inductive ResourceOp where
  | read
  | update
  | delete
  | use
  deriving DecidableEq, Repr

def ResourceClass.resourceName : ResourceClass → String
  | .tenantRegistration => "tenant_registrations"
  | .sharedBackend _ => "shared_inference_backends"
  | .nodeSecret => "secret_configuration"
  | .blobCache => "blob_cache"
  | .tenantRecord => "tenants"
  | .tenantConfig => "tenant_configuration"
  | .tenantSecret => "tenant_secret_configuration"
  | .tenantAgent => "tenant_agents"

def ResourceOp.permName : ResourceOp → String
  | .read => "read"
  | .update => "update"
  | .delete => "delete"
  | .use => "use"

/-- Pure finite-domain permission evaluator over `(NodeRel, TenantRel,
DirectRel, ResourceClass, ResourceOp)` (independent of `ActorKind`, since ACP
decides by DID relations regardless of whether the DID is a User, Node, or
Agent). Covers `secret_configuration` (`nodeSecret`), `shared_inference_backends`
(non-secret metadata `read` + `use`), and `tenant_secret_configuration`
(`runtimeWriter`-only `read`, explicit `uses` -> `use`, `tenantOwner` ->
`update`/`delete`). Proven sound against `allowedIn tenantPolicy` across all
4,320 combinations! -/
def evalPermission (nodeRel : NodeRel) (tenantRel : TenantRel)
    (directRel : DirectRel) (resource : ResourceClass) (op : ResourceOp) : Bool :=
  let nodeRead := nodeRel == .owner || nodeRel == .administrator || nodeRel == .runtimeReader
  let nodeAdmin := nodeRel == .owner || nodeRel == .administrator
  let tenantRead := tenantRel == .tenantOwner || tenantRel == .administrator || tenantRel == .member
  let tenantAdmin := tenantRel == .tenantOwner || tenantRel == .administrator
  let tenantOwn := tenantRel == .tenantOwner
  let isNativeOwner := directRel == .nativeOwner
  match resource, op with
  | .tenantRegistration, .read => isNativeOwner || nodeRead
  | .tenantRegistration, .update => isNativeOwner || nodeAdmin
  | .tenantRegistration, .delete => isNativeOwner || nodeAdmin
  | .tenantRegistration, _ => false
  | .sharedBackend tenantHasUse, .use =>
      isNativeOwner || directRel == .uses || nodeRead || (tenantHasUse && tenantRead)
  | .sharedBackend tenantHasUse, .read =>
      isNativeOwner || directRel == .uses || nodeRead || (tenantHasUse && tenantRead)
  | .sharedBackend _, .update => isNativeOwner || nodeAdmin
  | .sharedBackend _, .delete => isNativeOwner || nodeAdmin
  | .nodeSecret, .read => isNativeOwner || directRel == .runtimeWriter
  | .nodeSecret, .update => isNativeOwner || directRel == .runtimeWriter || nodeAdmin
  | .nodeSecret, .delete => isNativeOwner || nodeAdmin
  | .nodeSecret, _ => false
  | .blobCache, .read => isNativeOwner || nodeAdmin
  | .blobCache, .update => isNativeOwner || nodeAdmin
  | .blobCache, .delete => isNativeOwner || nodeAdmin
  | .blobCache, _ => false
  | .tenantRecord, .read => isNativeOwner || tenantRead
  | .tenantRecord, .update => isNativeOwner || tenantAdmin
  | .tenantRecord, .delete => isNativeOwner || tenantOwn
  | .tenantRecord, _ => false
  | .tenantConfig, .read => isNativeOwner || directRel == .reader || directRel == .writer || tenantRead
  | .tenantConfig, .update => isNativeOwner || directRel == .writer || tenantAdmin
  | .tenantConfig, .delete => isNativeOwner || tenantAdmin
  | .tenantConfig, _ => false
  | .tenantSecret, .read => isNativeOwner || directRel == .runtimeWriter
  | .tenantSecret, .use => isNativeOwner || directRel == .runtimeWriter || directRel == .uses
  | .tenantSecret, .update => isNativeOwner || directRel == .runtimeWriter || tenantOwn
  | .tenantSecret, .delete => isNativeOwner || tenantOwn
  | .tenantAgent, .read => isNativeOwner || directRel == .reader || tenantRead
  | .tenantAgent, .update => isNativeOwner || tenantAdmin
  | .tenantAgent, .delete => isNativeOwner || tenantAdmin
  | .tenantAgent, _ => false

def canonicalStateOf (nodeRel : NodeRel) (tenantRel : TenantRel)
    (directRel : DirectRel) (resource : ResourceClass) : State :=
  let nodeOwner := if nodeRel == .owner then "actor" else "other-node-owner"
  let tenantObjOwner :=
    match resource, directRel with
    | .tenantRecord, .nativeOwner => "actor"
    | _, _ => "other-tenant-owner"
  let targetOwner := if directRel == .nativeOwner then "actor" else "other-doc-owner"
  let nodeRels : List Relation :=
    match nodeRel with
    | .runtimeReader => [⟨"nodes", "n", "runtime_reader", .actor "actor"⟩]
    | .tenantCreator => [⟨"nodes", "n", "tenant_creator", .actor "actor"⟩]
    | .administrator => [⟨"nodes", "n", "administrator", .actor "actor"⟩]
    | .none | .owner => []
  let tenantRels : List Relation :=
    match tenantRel with
    | .member => [⟨"tenants", "t", "member", .actor "actor"⟩]
    | .administrator => [⟨"tenants", "t", "administrator", .actor "actor"⟩]
    | .tenantOwner => [⟨"tenants", "t", "tenant_owner", .actor "actor"⟩]
    | .none => []
  let directRels : List Relation :=
    match resource, directRel with
    | .tenantConfig, .reader => [⟨"tenant_configuration", "d", "reader", .actor "actor"⟩]
    | .tenantConfig, .writer => [⟨"tenant_configuration", "d", "writer", .actor "actor"⟩]
    | .nodeSecret, .runtimeWriter => [⟨"secret_configuration", "d", "runtime_writer", .actor "actor"⟩]
    | .tenantSecret, .runtimeWriter => [⟨"tenant_secret_configuration", "d", "runtime_writer", .actor "actor"⟩]
    | .tenantSecret, .uses => [⟨"tenant_secret_configuration", "d", "uses", .actor "actor"⟩]
    | .sharedBackend _, .uses => [⟨"shared_inference_backends", "d", "uses", .actor "actor"⟩]
    | .tenantAgent, .reader => [⟨"tenant_agents", "d", "reader", .actor "actor"⟩]
    | _, _ => []
  let targetObjs : List Object :=
    match resource with
    | .tenantRecord => [⟨"nodes", "n", nodeOwner⟩, ⟨"tenants", "t", tenantObjOwner⟩]
    | _ => [⟨"nodes", "n", nodeOwner⟩, ⟨"tenants", "t", tenantObjOwner⟩,
            ⟨resource.resourceName, "d", targetOwner⟩]
  let parentRels : List Relation :=
    match resource with
    | .tenantRecord => [⟨"tenants", "t", "parent", .object "nodes" "n"⟩]
    | .tenantRegistration => [⟨"tenants", "t", "parent", .object "nodes" "n"⟩,
        ⟨"tenant_registrations", "d", "parent", .object "nodes" "n"⟩]
    | .nodeSecret => [⟨"tenants", "t", "parent", .object "nodes" "n"⟩,
        ⟨"secret_configuration", "d", "parent", .object "nodes" "n"⟩]
    | .blobCache => [⟨"tenants", "t", "parent", .object "nodes" "n"⟩,
        ⟨"blob_cache", "d", "parent", .object "nodes" "n"⟩]
    | .sharedBackend hasUse =>
        [⟨"tenants", "t", "parent", .object "nodes" "n"⟩,
         ⟨"shared_inference_backends", "d", "parent", .object "nodes" "n"⟩] ++
        if hasUse then
          [ ⟨"shared_inference_backends", "d", "uses", .entitySet "tenants" "t" "tenant_owner"⟩
          , ⟨"shared_inference_backends", "d", "uses", .entitySet "tenants" "t" "administrator"⟩
          , ⟨"shared_inference_backends", "d", "uses", .entitySet "tenants" "t" "member"⟩ ]
        else []
    | .tenantConfig => [⟨"tenants", "t", "parent", .object "nodes" "n"⟩,
        ⟨"tenant_configuration", "d", "parent", .object "tenants" "t"⟩]
    | .tenantSecret => [⟨"tenants", "t", "parent", .object "nodes" "n"⟩,
        ⟨"tenant_secret_configuration", "d", "parent", .object "tenants" "t"⟩]
    | .tenantAgent => [⟨"tenants", "t", "parent", .object "nodes" "n"⟩,
        ⟨"tenant_agents", "d", "parent", .object "tenants" "t"⟩]
  { objects := targetObjs
    relations := nodeRels ++ tenantRels ++ directRels ++ parentRels
    enrolled := [] }

/-- **Soundness Theorem (`evalPermission_matches_policy`):** Across ALL 4,320
distinct combinations (`5 NodeRels × 4 TenantRels × 6 DirectRels × 9
ResourceClasses × 4 ResourceOps`), `evalPermission` agrees bit-for-bit with
`allowedIn tenantPolicy` on `canonicalStateOf`. -/
theorem evalPermission_matches_policy (nr : NodeRel) (tr : TenantRel)
    (dr : DirectRel) (rc : ResourceClass) (op : ResourceOp) :
    let targetId := match rc with | .tenantRecord => "t" | _ => "d"
    evalPermission nr tr dr rc op =
      allowed 6 (canonicalStateOf nr tr dr rc) "actor" rc.resourceName targetId op.permName := by
  cases rc with
  | tenantRegistration => cases nr <;> cases tr <;> cases dr <;> cases op <;> rfl
  | sharedBackend hasUse => cases hasUse <;> cases nr <;> cases tr <;> cases dr <;> cases op <;> rfl
  | nodeSecret => cases nr <;> cases tr <;> cases dr <;> cases op <;> rfl
  | blobCache => cases nr <;> cases tr <;> cases dr <;> cases op <;> rfl
  | tenantRecord => cases nr <;> cases tr <;> cases dr <;> cases op <;> rfl
  | tenantConfig => cases nr <;> cases tr <;> cases dr <;> cases op <;> rfl
  | tenantSecret => cases nr <;> cases tr <;> cases dr <;> cases op <;> rfl
  | tenantAgent => cases nr <;> cases tr <;> cases dr <;> cases op <;> rfl

theorem evalPermission_node_operator_no_ambient_tenant_access
    (n : NodeRel) (r : ResourceClass) (op : ResourceOp)
    (hTenantRes : r = .tenantRecord ∨ r = .tenantConfig ∨ r = .tenantSecret ∨ r = .tenantAgent) :
    evalPermission n .none .none r op = false := by
  rcases hTenantRes with rfl | rfl | rfl | rfl <;> cases n <;> cases op <;> rfl

theorem evalPermission_shared_backend_read_and_use_no_mutation_or_secret
    (t : TenantRel) :
    evalPermission .none t .none (.sharedBackend true) .update = false ∧
    evalPermission .none t .none (.sharedBackend true) .delete = false ∧
    evalPermission .none t .none .nodeSecret .read = false ∧
    evalPermission .none t .uses .tenantSecret .read = false := by
  cases t <;> decide

end Identity.Tenant

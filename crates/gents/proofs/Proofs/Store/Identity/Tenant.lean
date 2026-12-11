import Proofs.Store.Identity.Household
import Proofs.Store.Identity.GrantSets
import Proofs.Store.Identity.State

/-!
# Two-Tier `Node` (`sudo`) + `Tenant` Access Control Policy

Formalizes the multi-tenant ACP policy underneath the existing `Node` (`sudo`)
tier without introducing a fourth actor kind:

* **Actors remain unchanged (`ActorKind`):** `User`, `Node`, `Agent`.
* **`Node` tier (`sudo` / Household Operator & `AdminEngineer`):**
  `nodes#owner` and `nodes#administrator` manage node infrastructure (peers,
  enrollment, `shared_inference_backends`, `blob_cache`, `command_task_runs`,
  `tool_service_registries`, and `tenant_registrations`).
  - **Bootstrap-only `nodes` creation:** `admittedCreate` refuses creating new
    `nodes` objects after bootstrap (`res ≠ "nodes"`), so an attacker cannot
    mint a fake self-owned Node to forge `create_tenant` or `nodes#update`.
  - **Narrow `nodes#tenant_creator`:** grants ONLY `create_tenant` (zero
    `nodes` read/update/delete), letting a founding tenant User legally create
    and natively own its `tenants` object while the Node operator never
    acquires native ownership of that tenant.
  - **Observable ACP tenant lifecycle (`tenant_registrations` + `tenantActive`):**
    Each active tenant on `hostingNodeId` requires an ACP-protected
    `tenant_registrations` document parented to `hostingNodeId`. Deleting that
    registration (authorized purely by `nodes#delete`) immediately suspends
    `effectiveTenantAllowed` for that tenant while leaving sibling tenants
    unaffected — without ever granting the Node operator ambient read on tenant
    data.
* **No ambient Node-operator tenant read (effective read boundary):**
  - `nodeOperatorUser` and `adminEngineer` hold `admin = false` and
    `bypass-dac = false`; their effective DefraDB read (`effectiveRead`) on any
    registered document of an unrelated tenant is `false`.
  - **External premises (`Household.readObserved`, `Household.nativeReadForExisting`):**
    1. An `initUser` holding native NAC `admin` (`bypass-dac`) bypasses
       document ACP unless its requests run with `RequestContext::with_dac_bypass_denied`.
    2. Every multi-tenant collection row must be ACP-registered (unregistered
       existing rows fail open in DefraDB).
    3. DefraDB's native creator `owner` is immutable; revocable ownership via
       `tenants#tenant_owner` applies to enrolled co-owners, whereas suspending
       a founding creator's access on a node acts via `tenant_registrations`
       deletion.
* **Complete create-gate, subject-type, and single-parent closure:**
  - Every tenant-owned AND every lineage-derived resource carries a native
    `create := some ("parent", ...)` gate, checked alongside `parentTypeAdmitted`
    (`parentRes` must match the declared `parent` relation's `types`).
  - `linkAllowed` enforces `mayManage`, `parentLinkAllowed`,
    `subjectAdmittedIn tenantPolicy` (no `.wildcard`, subject matches declared
    relation `types`), AND immutable single-parent (`relation ≠ "parent"` once
    an object already has a `"parent"` link, matching DefraDB `@immutable`
    `@policy(relation: "parent")`).
  - `admitted_step_preserves_single_parent` and
    `admitted_step_preserves_outsider_isolation` prove post-state invariant
    preservation directly over `AdmittedStep`!
* **Tenant-scoped NAC delegation (`applyTenantNacChanges`):**
  Every NAC delegation carries an explicit `targetDid` whose tenant is derived
  via `tenantOf`, and `tenantPolicyToolAdmits` enforces policy-category,
  no-self-lockout, and same-tenant scoping so a `TenantEngineer` can NEVER
  mutate NAC permissions of any actor outside its own tenant.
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
        , ⟨"tenant_creator", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["administrator", "runtime_reader"] []
        , permission "update" ["administrator"] []
        , permission "delete" ["administrator"] []
        , permission "manage_agents" ["administrator", "agent_manager"] []
        , permission "create_tenant" ["administrator", "tenant_creator"] [] ] }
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
        , ⟨"tenant_owner", ["actor"], ["tenant_owner", "administrator", "member", "agent_manager"]⟩
        , ⟨"administrator", ["actor"], ["administrator", "member", "agent_manager"]⟩
        , ⟨"member", ["actor"], []⟩
        , ⟨"agent_manager", ["tenants->owner", "tenants->tenant_owner", "tenants->administrator"], []⟩ ]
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
            ["actor", "tenants->owner", "tenants->tenant_owner", "tenants->administrator",
             "tenant_agents->config_writer"],
            ["selected_by"]⟩
        , ⟨"writer", ["actor", "tenant_agents->config_writer"], []⟩ ]
      permissions :=
        [ permission "read" ["reader", "writer", "selected_by"] [("parent", "read")]
        , permission "update" ["writer"] [("parent", "update")]
        , permission "delete" [] [("parent", "tenant_admin")] ]
      create := some ("parent", "update") }
  , { name := "tenant_workspace_roots"
      relations :=
        [ ⟨"parent", ["tenants"], []⟩
        , ⟨"reader", ["actor"], []⟩
        , ⟨"reader_manager", ["tenants->owner", "tenants->tenant_owner", "tenants->administrator"],
            ["reader"]⟩ ]
      permissions :=
        [ permission "read" ["reader"] [("parent", "read")]
        , permission "update" [] [("parent", "update")]
        , permission "delete" [] [("parent", "tenant_admin")] ]
      create := some ("parent", "update") }
  , { name := "tenant_secret_configuration"
      relations := [⟨"parent", ["tenants"], []⟩, ⟨"runtime_writer", ["actor"], []⟩]
      permissions :=
        [ permission "read" ["runtime_writer"] [("parent", "tenant_admin")]
        , permission "update" ["runtime_writer"] [("parent", "tenant_admin")]
        , permission "delete" [] [("parent", "tenant_admin")] ]
      create := some ("parent", "tenant_admin") }
  , { name := "tenant_agents"
      relations :=
        [ ⟨"parent", ["tenants"], []⟩
        , ⟨"reader", ["actor"], []⟩
        , ⟨"workspace_selected_by", ["tenant_configuration->reader", "tenant_agents->executor"], []⟩
        , ⟨"session_writer", ["actor"], []⟩
        , ⟨"administrator",
            ["actor", "tenants->owner", "tenants->tenant_owner", "tenants->administrator"],
            ["reader", "session_writer", "administrator", "executor", "config_writer",
             "memory_reader", "memory_fact_reader"]⟩
        , ⟨"executor", ["actor"], ["memory_reader"]⟩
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
        , permission "session_read" ["reader", "administrator"] [("parent", "tenant_admin")]
        , permission "session_admin" ["administrator"] [("parent", "tenant_admin")]
        , permission "memory_read" ["memory_reader", "reader", "administrator"] [("parent", "tenant_admin")]
        , permission "memory_fact_read" ["memory_fact_reader", "administrator"] [("parent", "tenant_admin")]
        , permission "memory_write" ["executor", "administrator"] [("parent", "tenant_admin")] ]
      create := some ("parent", "manage_agents") }
  , { name := "shared_inference_backends"
      relations :=
        [ ⟨"parent", ["nodes"], []⟩
        , ⟨"uses", ["actor", "tenants->owner", "tenants->tenant_owner",
            "tenants->administrator", "tenants->member"], []⟩
        , ⟨"uses_manager", ["nodes->owner", "nodes->administrator"], ["uses"]⟩ ]
      permissions :=
        [ permission "use" ["uses"] [("parent", "read")]
        , permission "read" [] [("parent", "read")]
        , permission "read_secret" [] [("parent", "update")]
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
      relations := [⟨"parent", ["nodes"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "read")]
        , permission "update" [] []
        , permission "delete" [] [] ]
      create := some ("parent", "update") }
  , { name := "owed_deliveries"
      relations := [⟨"parent", ["nodes"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "update")]
        , permission "update" [] []
        , permission "delete" [] [] ]
      create := some ("parent", "update") }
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
        , ⟨"reader", ["actor"], []⟩
        , ⟨"working_agent", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["reader", "working_agent"] [("parent", "session_read")]
        , permission "update" ["working_agent"] [("parent", "session_admin")]
        , permission "delete" [] [("parent", "session_admin")] ]
      create := some ("parent", "invoke") }
  , { name := "delivered_requests"
      relations :=
        [ ⟨"parent", ["tenant_agents"], []⟩
        , ⟨"session", ["sessions"], []⟩
        , ⟨"working_agent", ["actor"], []⟩
        , ⟨"reader", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["working_agent", "reader"] [("parent", "session_read"), ("session", "read")]
        , permission "update" ["working_agent"] [("parent", "session_admin"), ("session", "delete")]
        , permission "delete" [] [("parent", "session_admin"), ("session", "delete")] ]
      create := some ("parent", "invoke") }
  , { name := "request_retry_budgets"
      relations := [⟨"parent", ["delivered_requests"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "read")]
        , permission "update" [] []
        , permission "delete" [] [] ]
      create := some ("parent", "update") }
  , { name := "goal_controls"
      relations := [⟨"parent", ["sessions"], []⟩, ⟨"working_agent", ["actor"], []⟩]
      permissions :=
        [ permission "read" ["working_agent"] [("parent", "read")]
        , permission "update" ["working_agent"] [("parent", "delete")]
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "goal_policies"
      relations := [⟨"parent", ["tenant_agents"], []⟩, ⟨"reader", ["actor"], []⟩]
      permissions :=
        [ permission "read" ["reader"] [("parent", "session_read")]
        , permission "update" [] [("parent", "session_admin")]
        , permission "delete" [] [("parent", "session_admin")] ]
      create := some ("parent", "session_admin") }
  , { name := "goal_receipts"
      relations := [⟨"parent", ["goal_controls"], []⟩, ⟨"reader", ["actor"], []⟩]
      permissions :=
        [ permission "read" ["reader"] [("parent", "read")]
        , permission "update" [] []
        , permission "delete" [] [] ]
      create := some ("parent", "update") }
  , { name := "agent_children"
      relations := [⟨"parent", ["tenant_agents"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "session_read")]
        , permission "update" [] [("parent", "session_admin")]
        , permission "delete" [] [("parent", "session_admin")] ]
      create := some ("parent", "invoke") }
  , { name := "agent_memory"
      relations := [⟨"parent", ["tenant_agents"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "memory_read")]
        , permission "update" [] [("parent", "session_admin")]
        , permission "delete" [] [("parent", "session_admin")] ]
      create := some ("parent", "memory_write") }
  , { name := "agent_memory_facts"
      relations := [⟨"parent", ["tenant_agents"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "memory_fact_read")]
        , permission "update" [] [("parent", "session_admin")]
        , permission "delete" [] [("parent", "session_admin")] ]
      create := some ("parent", "memory_write") }
  , { name := "workspaces"
      relations :=
        [ ⟨"parent", ["tenant_agents"], []⟩
        , ⟨"reader", ["actor"], []⟩
        , ⟨"writer", ["actor"], []⟩
        , ⟨"integrator", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["reader", "writer", "integrator"] [("parent", "session_read")]
        , permission "update" ["writer", "integrator"] [("parent", "session_admin")]
        , permission "delete" [] [("parent", "session_admin")] ]
      create := some ("parent", "invoke") }
  , { name := "workspace_children"
      relations := [⟨"parent", ["workspaces"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "read")]
        , permission "update" [] [("parent", "update")]
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "children"
      relations :=
        [ ⟨"parent", ["sessions"], []⟩
        , ⟨"reader", ["actor"], []⟩
        , ⟨"working_agent", ["actor"], []⟩ ]
      permissions :=
        [ permission "read" ["reader", "working_agent"] [("parent", "read")]
        , permission "update" ["working_agent"] [("parent", "delete")]
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "session_interrupts"
      relations := [⟨"parent", ["sessions"], []⟩]
      permissions :=
        [ permission "read" [] [("parent", "read")]
        , permission "update" [] [("parent", "update")]
        , permission "delete" [] [("parent", "delete")] ]
      create := some ("parent", "update") }
  , { name := "mailbox_items"
      relations := [⟨"parent", ["tenant_agents"], []⟩, ⟨"recipient", ["actor"], []⟩]
      permissions :=
        [ permission "read" ["recipient"] []
        , permission "update" ["recipient"] []
        , permission "delete" [] [] ]
      create := some ("parent", "invoke") } ]

inductive Collection where
  | node | tenant | tenantRegistration | inferenceBackend | blobCache
  | toolServiceRegistry | peer | enrollment | nodeRuntime
  | owedDelivery | commandTaskRun
  | agent | tools | agentContext | agentTarget | task | trigger | eventSource
  | schedule | datastoreToolSurface | page | skill | sourceWorkspace | sourceReceipt
  | packInstallation | callbackBinding | compaction | inferenceProfile
  | inferenceSampling | inferenceExecution | inferenceRetryPolicy | pluginSource
  | oauthCredential | backendCredential | defaultAgentSelection | workspaceRoot
  | agentSession | agentRequest | sessionChild | callbackInvocation | callbackResult
  | agentMemory | agentMemoryFact | workspace | mailboxItem
  deriving DecidableEq, Repr

def Collection.policyResource : Collection → String
  | .node => "nodes"
  | .tenant => "tenants"
  | .tenantRegistration => "tenant_registrations"
  | .inferenceBackend => "shared_inference_backends"
  | .blobCache => "blob_cache"
  | .toolServiceRegistry => "tool_service_registries"
  | .peer => "discovery"
  | .enrollment => "enrollment_records"
  | .nodeRuntime => "operations"
  | .owedDelivery => "owed_deliveries"
  | .commandTaskRun => "command_task_runs"
  | .agent => "tenant_agents"
  | .tools | .agentContext | .agentTarget | .task | .trigger | .eventSource
  | .schedule | .datastoreToolSurface | .page | .skill | .sourceWorkspace
  | .sourceReceipt | .packInstallation | .callbackBinding | .compaction
  | .inferenceProfile | .inferenceSampling | .inferenceExecution
  | .inferenceRetryPolicy | .pluginSource => "tenant_configuration"
  | .oauthCredential | .backendCredential => "tenant_secret_configuration"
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
  ["tenant_default_agent_selections", "tenant_configuration", "tenant_workspace_roots",
   "tenant_secret_configuration", "tenant_agents"]

def tenantLineageResources : List String :=
  ["sessions", "delivered_requests", "request_retry_budgets", "goal_controls",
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

/-- Declared parent type check for `admittedCreate`: `parentRes` must be
admitted by the resource's `"parent"` relation `types`, and post-bootstrap
`nodes` creation is forbidden (`res ≠ "nodes"`). -/
def parentTypeAdmitted (res parentRes : String) : Bool :=
  res != "nodes" &&
    match (tenantPolicy.find? (·.name == res)).bind
        (fun r => r.relations.find? (·.name == "parent")) with
    | some rdef => rdef.types.contains parentRes
    | none => false

/-- Whether `(res, id)` already has an immutable `"parent"` link in `state`. -/
def hasParentLink (state : State) (res id : String) : Bool :=
  state.relations.any (fun f => f.resource == res && f.id == id && f.relation == "parent")

/-- Walk immutable `"parent"` edges from `(res, id)` up to its governing
`tenants` object ID (returning `none` for node-level or unbound objects). -/
def resolveOwningTenant : Nat → State → String → String → Option TenantId
  | 0, _, _, _ => none
  | fuel + 1, s, res, id =>
      if res == "tenants" then some id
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

/-- Fail-closed tenant-active check for `(res, id)` on `hostingNodeId`.
Uses fixed sufficient parent-chain depth `6` (independent of caller `fuel`, so
low caller `fuel` never fails open!) and returns `false` whenever a
tenant-scoped resource cannot resolve its owning tenant. -/
def objectTenantActive (s : State) (hostingNodeId : String) (res id : String) : Bool :=
  if isTenantScopedResource res then
    match resolveOwningTenant 6 s res id with
    | some t => tenantActive s hostingNodeId t
    | none => false
  else
    true

/-- Resolve the hosting Node governing tenant `t` from `t`'s verified ACP
`"parent"` relationship in `s`. -/
def tenantNodeId (s : State) (t : TenantId) : Option String :=
  match s.relations.find? (fun f =>
      f.resource == "tenants" && f.id == t && f.relation == "parent" &&
      match f.subject with | .object "nodes" _ => true | _ => false) with
  | some ⟨_, _, _, .object "nodes" n⟩ => some n
  | _ => none

/-- Complete link admission gate checking:
1. `mayManage` (native owner or declared manager),
2. `subjectAdmitted` (exact declared subject type, no `.wildcard`),
3. `parentLinkAllowed` (create-gate check on target parent),
4. Immutable single-parent (`relation != "parent"` if a `"parent"` already exists),
5. `delivered_requests#session` read check on the target session,
6. `mailbox_items#recipient` same-tenant check (recipient must hold `tenants#read`
   on the mailbox item's own governing tenant),
7. `tenant_agents#executor` same-tenant + unique-document + no-privilege-escalation
   binding check: executor DID must hold `tenants#read` on the agent document's
   own tenant, must not already execute a different `tenant_agents` document, AND
   if `execDid` holds `nodes#update` on the tenant's governing node then `actor`
   must ALSO hold `nodes#update` on that node (preventing a tenant owner from
   binding an unbound `node-admin` / `AdminEngineer` DID as executor on a
   tenant-owned agent document!),
8. Target existence and same-tenant boundary on ALL non-`"parent"` `.object`
   and `.entitySet` subjects (prevents forward-dangling ID hijacking,
   cross-tenant delete-pinning DoS, and cross-tenant session/config bridging). -/
def linkAllowed (fuel : Nat) (state : State) (actor : DID) (relation : Relation) : Bool :=
  let immutableParentOk :=
    !(relation.relation == "parent" && hasParentLink state relation.resource relation.id)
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
    else true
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
    executorCheck &&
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
`selected_by`, `uses`, and every other object-referencing relation). -/
def hasIncomingObjectRef (state : State) (res id : String) : Bool :=
  state.relations.any (fun f => subjectRefsObject res id f.subject)

/-- Whether a live `tenant_registrations` row exists for tenant ID `t`. -/
def hasTenantRegistration (state : State) (t : TenantId) : Bool :=
  state.objects.any (fun o => o.resource == "tenant_registrations" && o.id == t)

/-- Whether tenant `t` is parented to `hostingNodeId`. -/
def tenantParentedToNode (state : State) (hostingNodeId : String) (t : TenantId) : Bool :=
  state.relations.any (fun f =>
    f.resource == "tenants" && f.id == t &&
    f.relation == "parent" && f.subject == .object "nodes" hostingNodeId)

/-- Admitted gated document creation + atomic parent link on `hostingNodeId`:
forbids post-bootstrap `nodes` creation, checks `fresh`, `hasParentLink = false`,
`hasIncomingObjectRef = false`, `parentTypeAdmitted`, `objectTenantActive` on
the parent, and `gatedCreateAllowed`. -/
def admittedCreate (hostingNodeId : String) (state : State) (actor : DID)
    (resource id parentRes parentId : String) : State :=
  let fresh := !(state.objects.any (fun o => o.resource == resource && o.id == id))
  if fresh && !hasParentLink state resource id && !hasIncomingObjectRef state resource id &&
      parentTypeAdmitted resource parentRes &&
      objectTenantActive state hostingNodeId parentRes parentId &&
      gatedCreateAllowed tenantPolicy state actor resource parentRes parentId then
    { state with
      objects := ⟨resource, id, actor⟩ :: state.objects
      relations := ⟨resource, id, "parent", .object parentRes parentId⟩ :: state.relations }
  else state

def admittedGrant (hostingNodeId : String) (fuel : Nat) (state : State) (actor : DID)
    (rel : Relation) : State :=
  if objectTenantActive state hostingNodeId rel.resource rel.id &&
      linkAllowed fuel state actor rel then
    { state with relations := rel :: state.relations }
  else state

/-- Admitted relationship revocation on `hostingNodeId`: checks
`objectTenantActive`, forbids revoking an immutable `"parent"` link
(`rel.relation != "parent"`), and checks `mayManage`. -/
def admittedRevoke (hostingNodeId : String) (fuel : Nat) (state : State) (actor : DID)
    (rel : Relation) : State :=
  if objectTenantActive state hostingNodeId rel.resource rel.id &&
      rel.relation != "parent" && mayManage fuel state actor rel then
    { state with relations := state.relations.filter (· != rel) }
  else state

/-- Admitted document deletion on `hostingNodeId`:
- For `"tenants"` decommissioning: requires the tenant to be unregistered
  (`!hasTenantRegistration`), drained of all incoming references
  (`!hasIncomingObjectRef`), parented to `hostingNodeId`, and deleted by a
  Node operator holding `nodes#delete` on `hostingNodeId`.
- For all other resources: requires `objectTenantActive`,
  `!hasIncomingObjectRef`, and `allowed fuel state actor res id "delete"`. -/
def deletePermitted (hostingNodeId : String) (fuel : Nat) (state : State) (actor : DID)
    (res id : String) : Bool :=
  if res == "tenants" then
    !hasTenantRegistration state id &&
      !hasIncomingObjectRef state "tenants" id &&
      tenantParentedToNode state hostingNodeId id &&
      allowed fuel state actor "nodes" hostingNodeId "delete"
  else
    objectTenantActive state hostingNodeId res id &&
      !hasIncomingObjectRef state res id &&
      allowed fuel state actor res id "delete"

def admittedDelete (hostingNodeId : String) (fuel : Nat) (state : State) (actor : DID)
    (res id : String) : State :=
  if deletePermitted hostingNodeId fuel state actor res id then
    { state with
      objects := state.objects.filter (fun o => !(o.resource == res && o.id == id))
      relations := state.relations.filter (fun f => !(f.resource == res && f.id == id)) }
  else state

/-- Tenant-scoped effective ACP evaluation deriving the owning tenant from
`(res, id)` at fixed sufficient depth `6` and requiring `tenantActive` (failing
closed on `none` for every tenant-scoped resource!). -/
def effectiveTenantAllowed (s : State) (hostingNodeId : String)
    (fuel : Nat) (actor : DID) (res id perm : String) : Bool :=
  objectTenantActive s hostingNodeId res id && allowed fuel s actor res id perm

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
      | some ("parent", _) => true
      | _ => false) = true := by decide

/-- **Complete Policy Create-Gate Audit (`every_parented_resource_has_create_gate`):**
EVERY resource in `tenantPolicy` that declares a `"parent"` relation (including
all Node-tier operational/transport resources: `operations`, `owed_deliveries`,
`application_pairings`, `pairing_observations`, `discovery`, `scoped_discovery`,
`enrollment_records`, `command_task_runs`, `tenant_registrations`,
`shared_inference_backends`, `blob_cache`, `tool_service_registries`, `tenants`,
and every tenant-tier & lineage resource) has an explicit `create := some ("parent", _)`
gate; and every resource without a `"parent"` relation (`nodes`, `device_groups`)
is refused by `parentTypeAdmitted`! -/
theorem every_parented_resource_has_create_gate :
    tenantPolicy.all (fun defn =>
      if defn.relations.any (·.name == "parent") then
        match defn.create with
        | some ("parent", _) => true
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
    simp [parentTypeAdmitted, tenantPolicy, transportResource]
  simp [admittedCreate, hFalse]

/-! ## Single-Parent Invariant & General Isolation / Preservation Theorems -/

/-- Every object in `s` has at most one `"parent"` relation. -/
def SingleParent (s : State) : Prop :=
  ∀ f₁ ∈ s.relations, ∀ f₂ ∈ s.relations,
    f₁.resource = f₂.resource → f₁.id = f₂.id →
    f₁.relation = "parent" → f₂.relation = "parent" →
    f₁.subject = f₂.subject

theorem deletePermitted_implies_no_incoming_refs {hostingNodeId : String} {fuel : Nat}
    {s : State} {actor : DID} {res id : String}
    (hPerm : deletePermitted hostingNodeId fuel s actor res id = true) :
    hasIncomingObjectRef s res id = false := by
  unfold deletePermitted at hPerm
  split at hPerm
  · rename_i hEq
    have hT : res = "tenants" := beq_iff_eq.mp hEq
    subst hT
    simp only [Bool.and_eq_true, Bool.not_eq_true'] at hPerm
    exact hPerm.1.1.2
  · simp only [Bool.and_eq_true, Bool.not_eq_true'] at hPerm
    exact hPerm.1.2

/-- Single legally admitted ACP transition executed by `actor` on `hostingNodeId`
under `tenantPolicy`, aligned 1-to-1 with `admittedCreate`, `admittedGrant`,
`admittedRevoke`, and `admittedDelete` (including Node-operator decommissioning
of unregistered, unreferenced `"tenants"` via `deletePermitted`). -/
inductive AdmittedStep (hostingNodeId : String) : DID → State → State → Prop where
  | create (s : State) (actor : DID) (res id parentRes parentId : String)
      (hFresh : s.objects.any (fun o => o.resource == res && o.id == id) = false)
      (hNoParent : hasParentLink s res id = false)
      (hNoRefs : hasIncomingObjectRef s res id = false)
      (hParentType : parentTypeAdmitted res parentRes = true)
      (hActive : objectTenantActive s hostingNodeId parentRes parentId = true)
      (hGate : gatedCreateAllowed tenantPolicy s actor res parentRes parentId = true) :
      AdmittedStep hostingNodeId actor s
        { s with
          objects := ⟨res, id, actor⟩ :: s.objects
          relations := ⟨res, id, "parent", .object parentRes parentId⟩ :: s.relations }
  | grant (s : State) (actor : DID) (rel : Relation)
      (hActive : objectTenantActive s hostingNodeId rel.resource rel.id = true)
      (hLink : linkAllowed 6 s actor rel = true) :
      AdmittedStep hostingNodeId actor s { s with relations := rel :: s.relations }
  | revoke (s : State) (actor : DID) (rel : Relation)
      (hActive : objectTenantActive s hostingNodeId rel.resource rel.id = true)
      (hNotParent : rel.relation ≠ "parent")
      (hMgr : mayManage 6 s actor rel = true) :
      AdmittedStep hostingNodeId actor s { s with relations := s.relations.filter (· != rel) }
  | delete (s : State) (actor : DID) (res id : String)
      (hPerm : deletePermitted hostingNodeId 6 s actor res id = true) :
      AdmittedStep hostingNodeId actor s
        { s with
          objects := s.objects.filter (fun o => !(o.resource == res && o.id == id))
          relations := s.relations.filter (fun f => !(f.resource == res && f.id == id)) }

/-- **Executable-to-Relational Soundness Bridges:** Every call to
`admittedCreate`, `admittedGrant`, `admittedRevoke`, or `admittedDelete` either
returns `s` unchanged or executes a valid `AdmittedStep`. -/
theorem admittedCreate_is_step_or_noop (hostingNodeId : String) (s : State) (actor : DID)
    (res id parentRes parentId : String) :
    let s' := admittedCreate hostingNodeId s actor res id parentRes parentId
    s' = s ∨ AdmittedStep hostingNodeId actor s s' := by
  dsimp only [admittedCreate]
  split
  · rename_i hCond
    simp only [Bool.and_eq_true, Bool.not_eq_true'] at hCond
    exact Or.inr (.create s actor res id parentRes parentId
      hCond.1.1.1.1.1 hCond.1.1.1.1.2 hCond.1.1.1.2 hCond.1.1.2 hCond.1.2 hCond.2)
  · exact Or.inl rfl

theorem admittedGrant_is_step_or_noop (hostingNodeId : String) (s : State) (actor : DID)
    (rel : Relation) :
    let s' := admittedGrant hostingNodeId 6 s actor rel
    s' = s ∨ AdmittedStep hostingNodeId actor s s' := by
  dsimp only [admittedGrant]
  split
  · rename_i hCond
    simp only [Bool.and_eq_true] at hCond
    exact Or.inr (.grant s actor rel hCond.1 hCond.2)
  · exact Or.inl rfl

theorem admittedRevoke_is_step_or_noop (hostingNodeId : String) (s : State) (actor : DID)
    (rel : Relation) :
    let s' := admittedRevoke hostingNodeId 6 s actor rel
    s' = s ∨ AdmittedStep hostingNodeId actor s s' := by
  dsimp only [admittedRevoke]
  split
  · rename_i hCond
    simp only [Bool.and_eq_true, bne_iff_ne] at hCond
    exact Or.inr (.revoke s actor rel hCond.1.1 hCond.1.2 hCond.2)
  · exact Or.inl rfl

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

/-- **Single-Parent Preservation (`admitted_step_preserves_single_parent`):**
EVERY `AdmittedStep` by ANY actor (insider OR outsider!) preserves `SingleParent`
— making dual-parent cross-tenant bridging impossible across all reachable states! -/
theorem admitted_step_preserves_single_parent {hostingNodeId : String} {actor : DID} {s s' : State}
    (hSP : SingleParent s) (hStep : AdmittedStep hostingNodeId actor s s') :
    SingleParent s' := by
  cases hStep with
  | create _ _ res id parentRes parentId _ hNoParent _ _ _ _ =>
    intro f₁ h₁ f₂ h₂ hRes hId hP₁ hP₂
    simp only [List.mem_cons] at h₁ h₂
    have hNone : ∀ f ∈ s.relations, f.resource = res → f.id = id → f.relation = "parent" → False := by
      intro f hf hr hi hp
      simp only [hasParentLink, List.any_eq_false] at hNoParent
      have h := hNoParent f hf
      simp [hr, hi, hp] at h
    rcases h₁ with rfl | h₁' <;> rcases h₂ with rfl | h₂'
    · rfl
    · exact absurd hP₂ (hNone f₂ h₂' hRes.symm hId.symm)
    · exact absurd hP₁ (hNone f₁ h₁' hRes hId)
    · exact hSP f₁ h₁' f₂ h₂' hRes hId hP₁ hP₂
  | grant _ _ rel _ hLink =>
    intro f₁ h₁ f₂ h₂ hRes hId hP₁ hP₂
    simp only [List.mem_cons] at h₁ h₂
    simp only [linkAllowed, Bool.and_eq_true, Bool.not_eq_true'] at hLink
    have hImm := hLink.1.1.1.1.2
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
  | create _ _ cRes cId pRes pId _ _ _ _ _ _ =>
    refine ⟨fun _ => List.mem_cons_of_mem _ hParent, ?_⟩
    intro tRes tId _ ⟨o, hoMem, hoR, hoI⟩
    exact ⟨o, List.mem_cons_of_mem _ hoMem, hoR, hoI⟩
  | grant _ _ rel _ _ =>
    refine ⟨fun _ => List.mem_cons_of_mem _ hParent, ?_⟩
    intro tRes tId _ hEx; exact hEx
  | revoke _ _ rel _ hNotParent _ =>
    refine ⟨fun _ => ?_, fun _ _ _ hEx => hEx⟩
    rw [List.mem_filter]
    refine ⟨hParent, ?_⟩
    simp only [bne, Bool.not_eq_true']
    rcases rel with ⟨rRes, rId, rRel, rSubj⟩
    have hRelNe : ("parent" == rRel) = false := beq_false_of_ne (Ne.symm hNotParent)
    have hEqFalse :
        (({ resource := res, id := id, relation := "parent", subject := subj } : Relation) ==
          { resource := rRes, id := rId, relation := rRel, subject := rSubj }) =
        (res == rRes && (id == rId && ("parent" == rRel && subj == rSubj))) := rfl
    rw [hEqFalse, hRelNe]
    simp
  | delete _ _ dRes dId hPerm =>
    have hNoRefs := deletePermitted_implies_no_incoming_refs hPerm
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
        simp only [hasIncomingObjectRef, List.any_eq_false] at hNoRefs
        have h := hNoRefs ⟨res, id, "parent", subj⟩ hParent
        simp [subjectRefsObject, hSubj] at h
      refine ⟨o, List.mem_filter.mpr ⟨hoMem, ?_⟩, hoR, hoI⟩
      simp only [Bool.not_eq_true', Bool.and_eq_false_iff, beq_eq_false_iff_ne]
      by_cases hR : o.resource = dRes
      · right; intro hI; exact hNotTarget ⟨hoR ▸ hR, hoI ▸ hI⟩
      · left; exact hR

/-- Any `Reachable` trace along which object `(res, id)` is never deleted. -/
inductive ReachableWithoutDeleting (hostingNodeId res id : String) : State → State → Prop where
  | refl (s : State) : ReachableWithoutDeleting hostingNodeId res id s s
  | step {actor : DID} {s₁ s₂ s₃ : State}
      (hStep : AdmittedStep hostingNodeId actor s₁ s₂)
      (hSurv : s₂.objects.any (fun o => o.resource == res && o.id == id) = true)
      (hRest : ReachableWithoutDeleting hostingNodeId res id s₂ s₃) :
      ReachableWithoutDeleting hostingNodeId res id s₁ s₃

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
    parentLinkAllowed tenantPolicy s actor ⟨childRes, childId, "parent", .object parentRes parentId⟩ = false := by
  have hGate := every_tenant_child_resource_has_create_gate
  rw [List.all_eq_true] at hGate
  have hR := hGate childRes hChild
  cases hFind : (tenantPolicy.find? (·.name == childRes)).bind (·.create) with
  | none => simp [hFind] at hR
  | some gate =>
    rcases gate with ⟨parentRel, req⟩
    simp only [hFind] at hR
    split at hR
    · rename_i _ req' hEq
      have hPair : parentRel = "parent" ∧ req = req' := by simpa using hEq
      rcases hPair with ⟨rfl, rfl⟩
      have hNoPerm := tenant_subgraph_isolation s inSubgraph actor hClosed hNoStanding
        5 parentRes parentId req hParentIn
      constructor
      · simp [gatedCreateAllowed, hFind, hNoPerm]
      · simp [parentLinkAllowed, hFind, hNoPerm]
    · cases hR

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
  | create _ _ res id parentRes parentId hFresh _ _ _ _ _ =>
    have hNotIn : ¬inSubgraph res id := by
      intro hIn
      have hEx := hExistingOnly res id hIn
      rw [hFresh] at hEx; cases hEx
    refine ⟨?_, ?_, ?_⟩
    · refine ⟨hClosed.resourcesInSubgraph, ?_, ?_, ?_⟩
      · intro f hf hIn
        simp only [List.mem_cons] at hf
        rcases hf with rfl | hf'
        · exact absurd hIn hNotIn
        · exact hClosed.noWildcards f hf' hIn
      · intro f hf hIn t tid tr hSubj
        simp only [List.mem_cons] at hf
        rcases hf with rfl | hf'
        · exact absurd hIn hNotIn
        · exact hClosed.entitySetClosed f hf' hIn t tid tr hSubj
      · intro f hf hIn pRes pId hSubj
        simp only [List.mem_cons] at hf
        rcases hf with rfl | hf'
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
        rcases hf with rfl | hf'
        · exact absurd hIn hNotIn
        · exact hNoStanding.noDirectRelation f hf' hIn
    · intro r i hIn
      simp only [List.any_cons, Bool.or_eq_true]
      right; exact hExistingOnly r i hIn
  | grant _ _ rel _ hLink =>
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
        simp only [deletePermitted, hIsTF, Bool.false_eq_true, ↓reduceIte,
          Bool.and_eq_true] at hPerm
        have hNoDel := tenant_subgraph_isolation s inSubgraph actor hClosed hNoStanding 6 dRes dId "delete" hIn
        have hDel := hPerm.2
        unfold allowed at hDel
        rw [hNoDel] at hDel; cases hDel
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
    have hNoRefs := deletePermitted_implies_no_incoming_refs hPerm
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
        refine ⟨hClosed.entitySetClosed f hMem hIn.1 t tid tr hSubj, ?_⟩
        rintro ⟨rfl, rfl⟩
        simp only [hasIncomingObjectRef, List.any_eq_false] at hNoRefs
        have hRef := hNoRefs f hMem
        simp [subjectRefsObject, hSubj] at hRef
      · intro f hf hIn pRes pId hSubj
        have hMem := (List.mem_filter.mp hf).1
        rcases hClosed.objectEdgeClosed f hMem hIn.1 pRes pId hSubj with hT | hInP
        · exact Or.inl hT
        · refine Or.inr ⟨hInP, ?_⟩
          rintro ⟨rfl, rfl⟩
          simp only [hasIncomingObjectRef, List.any_eq_false] at hNoRefs
          have hRef := hNoRefs f hMem
          simp [subjectRefsObject, hSubj] at hRef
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
    parentLinkAllowed tenantPolicy s actor ⟨childRes, childId, "parent", .object res id⟩ = false ∧
    reparentAllowed fuel s actor res id targetParentRes targetParentId = false ∧
    reparentAllowed fuel s actor childRes childId res id = false ∧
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
  · simp [reparentAllowed, linkAllowed, hLink]

/-! ## NAC Recipients, Effective Native Read & Tenant-Scoped NAC Delegation -/

inductive TenantRecipient where
  | initUser
  | nodeOperatorUser
  | adminEngineer
  | tenantOwner
  | tenantMember
  | tenantEngineer
  | tenantAgent
  deriving DecidableEq, Repr

def TenantRecipient.isTenantScoped : TenantRecipient → Bool
  | .tenantOwner | .tenantMember | .tenantEngineer | .tenantAgent => true
  | .initUser | .nodeOperatorUser | .adminEngineer => false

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

/-- Exact NAC `Holder` for each multi-tenant recipient.
- `initUser`: native NAC `admin` (`bypass-dac`).
- `nodeOperatorUser` / `adminEngineer`: node-tier operators (`admin = false`,
  `bypass-dac = false`).
- ALL strictly tenant-scoped recipients (`tenantOwner`, `tenantMember`,
  `tenantEngineer`, `tenantAgent`): hold ZERO `adminClass` permissions (not
  even `add-nac-relation` or `delete-nac-relation`), so DefraDB's native
  `GrantSets.admits` directly refuses every native NAC change they submit! -/
def recipientHolder : TenantRecipient → Holder
  | .initUser => holderOf [.householdOwner]
  | .nodeOperatorUser => holderOf [.operatorUser]
  | .adminEngineer => holderOf [.policyDelegate, .agentBaseline]
  | .tenantOwner => { admin := false, held := tenantMemberNacPermissions }
  | .tenantMember => { admin := false, held := tenantMemberNacPermissions }
  | .tenantEngineer => { admin := false, held := tenantEngineerNacPermissions }
  | .tenantAgent => holderOf [.agentBaseline]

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

/-- Effective DefraDB read combining NAC `bypass-dac` (`Household.readObserved`)
with `tenantPolicy` document ACP (`allowed`). -/
def effectiveRead (holder : Holder) (fuel : Nat) (s : State) (actor : DID)
    (res id : String) : Bool :=
  Identity.Household.readObserved (holder.holds "bypass-dac")
    (allowed fuel s actor res id "read")

/-- Effective read on a hosting node enforcing runtime tenant-registration
admission (`effectiveTenantAllowed`) alongside `bypass-dac`: when a tenant's
registration is deleted on `hostingNodeId`, non-bypass actors (including the
tenant's founding owner and engineer) are denied read on every document in that
tenant's subgraph. -/
def effectiveReadOnNode (hostingNodeId : String) (holder : Holder) (fuel : Nat)
    (s : State) (actor : DID) (res id : String) : Bool :=
  Identity.Household.readObserved (holder.holds "bypass-dac")
    (effectiveTenantAllowed s hostingNodeId fuel actor res id "read")

/-- **Theorem 2 (`node_operator_no_ambient_tenant_read`):** For any non-`initUser`
Node operator (`nodeOperatorUser` or `adminEngineer`), BOTH document ACP
(`allowed`) AND effective native read (`effectiveRead`) return `false` on `t`
and every registered resource inside `t`'s closed subgraph. -/
theorem node_operator_no_ambient_tenant_read
    (s : State) (inSubgraph : String → String → Prop) (op : DID)
    (r : TenantRecipient) (hNonBypassOp : r = .nodeOperatorUser ∨ r = .adminEngineer)
    (t : TenantId)
    (hClosed : TenantSubgraphClosed s inSubgraph)
    (hNoStanding : NoStandingInSubgraph s inSubgraph op)
    (hTIn : inSubgraph "tenants" t)
    (fuel : Nat) (res id : String) (hDIn : inSubgraph res id)
    (childRes : String) (hChild : childRes ∈ tenantOwnedResources ++ tenantLineageResources)
    (relName : String) (subj : Subject) :
    effectiveRead (recipientHolder r) fuel s op "tenants" t = false ∧
    effectiveRead (recipientHolder r) fuel s op res id = false ∧
    allowed fuel s op res id "update" = false ∧
    allowed fuel s op res id "delete" = false ∧
    gatedCreateAllowed tenantPolicy s op childRes res id = false ∧
    mayManage fuel s op ⟨res, id, relName, subj⟩ = false := by
  have hNoBypass : (recipientHolder r).holds "bypass-dac" = false := by
    rcases hNonBypassOp with rfl | rfl <;> decide
  have hTRead := tenant_subgraph_isolation s inSubgraph op hClosed hNoStanding fuel "tenants" t "read" hTIn
  have ⟨hR, hU, hD, hC, _, _, _, hM, _⟩ :=
    tenant_isolation s inSubgraph op t hClosed hNoStanding hTIn fuel res id hDIn
      childRes "child" hChild "tenants" t relName subj
  refine ⟨?_, ?_, hU, hD, hC, hM⟩
  · simp [effectiveRead, Identity.Household.readObserved, allowed, hNoBypass, hTRead]
  · simp [effectiveRead, Identity.Household.readObserved, hNoBypass, hR]

/-- A tenant-scoped NAC delegation request identifying the concrete target DID. -/
structure TenantNacChange where
  targetDid : DID
  change : Change
  deriving DecidableEq, Repr

/-- Tenant-scoped NAC policy tool admission: derives both actor's and target's
tenants via `tenantOf`, enforces the `policy` self-config category, enforces
no-self-lockout when deleting a permission on oneself, and requires
`tenantOf targetDid = some actorTenant` before consulting `GrantSets.admits`. -/
def tenantPolicyToolAdmits (tenantOf : DID → Option TenantId) (actorDid : DID)
    (categories : List String) (noLockout : Bool) (actor : Holder)
    (req : TenantNacChange) : Bool :=
  categories.contains "policy" &&
    !(noLockout && req.change.delete && req.targetDid == actorDid) &&
    match tenantOf actorDid, tenantOf req.targetDid with
    | some tA, some tTarget => (tTarget == tA) && admits actor req.change
    | _, _ => false

/-- Apply a sequence of tenant-scoped NAC changes to a DID-indexed NAC store. -/
def applyTenantNacChanges (tenantOf : DID → Option TenantId) (actorDid : DID)
    (categories : List String) (noLockout : Bool) (actor : Holder) :
    List TenantNacChange → (DID → Holder) → (DID → Holder)
  | [], store => store
  | req :: rest, store =>
      let nextStore :=
        if tenantPolicyToolAdmits tenantOf actorDid categories noLockout actor req then
          fun d => if d == req.targetDid then Identity.GrantSets.grant (store d) req.change else store d
        else store
      applyTenantNacChanges tenantOf actorDid categories noLockout actor rest nextStore

/-- **Theorem (`tenant_nac_changes_never_mutate_foreign_actor`):**
NO finite sequence of `applyTenantNacChanges` issued by an actor in `tenantA`
can EVER mutate the NAC `Holder` of any target `foreignDid` whose tenant
`≠ some tenantA` (whether a sibling tenant's agent or a node-level identity)! -/
theorem tenant_nac_changes_never_mutate_foreign_actor
    (tenantOf : DID → Option TenantId) (actorDid foreignDid : DID) (tenantA : TenantId)
    (hActorT : tenantOf actorDid = some tenantA)
    (hForeignNotA : tenantOf foreignDid ≠ some tenantA)
    (categories : List String) (noLockout : Bool) (actor : Holder)
    (reqs : List TenantNacChange) (store : DID → Holder) :
    applyTenantNacChanges tenantOf actorDid categories noLockout actor reqs store foreignDid =
      store foreignDid := by
  induction reqs generalizing store with
  | nil => rfl
  | cons req rest ih =>
    simp only [applyTenantNacChanges]
    rw [ih]
    by_cases hAdm : tenantPolicyToolAdmits tenantOf actorDid categories noLockout actor req = true
    · simp only [hAdm, ↓reduceIte]
      by_cases hEq : foreignDid = req.targetDid
      · subst hEq
        unfold tenantPolicyToolAdmits at hAdm
        rw [hActorT] at hAdm
        cases hFT : tenantOf req.targetDid with
        | none => simp [hFT] at hAdm
        | some tF =>
          simp only [hFT, Bool.and_eq_true, beq_iff_eq] at hAdm
          exact absurd (by rw [hFT, hAdm.2.1]) hForeignNotA
      · have hNe : (foreignDid == req.targetDid) = false := beq_false_of_ne hEq
        simp [hNe]
    · simp [hAdm]

def applyNacChanges (actor : Holder) : List Change → Holder → Holder
  | [], target => target
  | c :: rest, target =>
      let next := if admits actor c then Identity.GrantSets.grant target c else target
      applyNacChanges actor rest next

private theorem non_admin_admits_never_grants_admin_or_withheld
    (actor target : Holder) (c : Change)
    (hActorNoAdmin : actor.admin = false)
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
      have hQNotAdminClass : q ∉ adminClass := by
        have hNotC := hAdmit.1.1.1.1
        simpa [List.contains_iff_mem] using hNotC
      have hWithheldSub : ∀ p ∈ withheldFromNode, p ∈ adminClass := by
        intro p hp
        simp only [withheldFromNode, List.mem_cons, List.not_mem_nil, or_false] at hp
        rcases hp with rfl | rfl | rfl | rfl | rfl | rfl | rfl <;> decide
      refine ⟨?_, ?_⟩
      · simp only [Identity.GrantSets.grant, hRel]
        cases c.delete <;> simp [hTargetNoAdmin]
      · intro p hp
        have hNe : p ≠ q := fun hEq => hQNotAdminClass (hEq ▸ hWithheldSub p hp)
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

/-- **Theorem 3 (`no_tenant_reachable_actor_holds_bypass_dac`):** No actor
enrolled strictly at the tenant tier holds `bypass-dac`, native `admin`, or any
`withheldFromNode` permission — and no finite sequence of admitted NAC changes
issued by any tenant-scoped actor can ever introduce `bypass-dac` or `admin`. -/
theorem no_tenant_reachable_actor_holds_bypass_dac
    (r : TenantRecipient) (hTenant : r.isTenantScoped = true) :
    (recipientHolder r).admin = false ∧
    (recipientHolder r).holds "bypass-dac" = false ∧
    (∀ p ∈ withheldFromNode, (recipientHolder r).holds p = false) ∧
    (∀ (changes : List Change) (target : Holder),
      target.admin = false →
      (∀ p ∈ withheldFromNode, target.holds p = false) →
      (applyNacChanges (recipientHolder r) changes target).admin = false ∧
      (applyNacChanges (recipientHolder r) changes target).holds "bypass-dac" = false) := by
  have hBase : (recipientHolder r).admin = false ∧
      ∀ p ∈ withheldFromNode, (recipientHolder r).holds p = false := by
    cases r <;> simp [TenantRecipient.isTenantScoped] at hTenant
    all_goals
      constructor
      · decide
      · intro p hp
        simp only [withheldFromNode, List.mem_cons, List.not_mem_nil, or_false] at hp
        rcases hp with rfl | rfl | rfl | rfl | rfl | rfl | rfl <;> decide
  have hBypass : (recipientHolder r).holds "bypass-dac" = false :=
    hBase.2 "bypass-dac" (by simp [withheldFromNode])
  refine ⟨hBase.1, hBypass, hBase.2, ?_⟩
  intro changes
  induction changes with
  | nil =>
    intro target hTAdmin hTWithheld
    exact ⟨hTAdmin, hTWithheld "bypass-dac" (by simp [withheldFromNode])⟩
  | cons c rest ih =>
    intro target hTAdmin hTWithheld
    have hStep := non_admin_admits_never_grants_admin_or_withheld
      (recipientHolder r) target c hBase.1 hTAdmin hTWithheld
    exact ih _ hStep.1 hStep.2

/-! ## Legally Reachable Two-Tenant Witness (Both Tenants Registered!) -/

def initialNodeState : State :=
  { objects := [⟨"nodes", "node-1", "op"⟩]
    relations := [⟨"nodes", "node-1", "administrator", .actor "node-admin"⟩]
    enrolled := [] }

/-- Legally reachable two-tenant state with BOTH `tenant-a` and `tenant-b`
registered via `tenant_registrations` on `node-1` BEFORE tenant grants/children
so EVERY `AdmittedStep "node-1"` satisfies `objectTenantActive = true`! -/
def twoTenantWitness : State :=
  { objects :=
      [ ⟨"blob_cache", "blob-1", "op"⟩
      , ⟨"shared_inference_backends", "backend-1", "op"⟩
      , ⟨"sessions", "sess-b", "user-b"⟩
      , ⟨"sessions", "sess-a", "user-a"⟩
      , ⟨"tenant_secret_configuration", "secret-b", "user-b"⟩
      , ⟨"tenant_secret_configuration", "secret-a", "user-a"⟩
      , ⟨"tenant_configuration", "tools-b", "user-b"⟩
      , ⟨"tenant_configuration", "tools-a", "user-a"⟩
      , ⟨"tenant_agents", "eng-b", "user-b"⟩
      , ⟨"tenant_agents", "eng-a", "user-a"⟩
      , ⟨"tenant_registrations", "tenant-b", "op"⟩
      , ⟨"tenant_registrations", "tenant-a", "op"⟩
      , ⟨"tenants", "tenant-b", "user-b"⟩
      , ⟨"tenants", "tenant-a", "user-a"⟩
      , ⟨"nodes", "node-1", "op"⟩ ]
    relations :=
      [ ⟨"blob_cache", "blob-1", "parent", .object "nodes" "node-1"⟩
      , ⟨"shared_inference_backends", "backend-1", "uses", .entitySet "tenants" "tenant-a" "member"⟩
      , ⟨"shared_inference_backends", "backend-1", "uses", .entitySet "tenants" "tenant-a" "administrator"⟩
      , ⟨"shared_inference_backends", "backend-1", "uses", .entitySet "tenants" "tenant-a" "tenant_owner"⟩
      , ⟨"shared_inference_backends", "backend-1", "parent", .object "nodes" "node-1"⟩
      , ⟨"sessions", "sess-b", "parent", .object "tenant_agents" "eng-b"⟩
      , ⟨"sessions", "sess-a", "parent", .object "tenant_agents" "eng-a"⟩
      , ⟨"tenant_secret_configuration", "secret-b", "parent", .object "tenants" "tenant-b"⟩
      , ⟨"tenant_secret_configuration", "secret-a", "parent", .object "tenants" "tenant-a"⟩
      , ⟨"tenant_configuration", "tools-b", "parent", .object "tenants" "tenant-b"⟩
      , ⟨"tenant_configuration", "tools-a", "parent", .object "tenants" "tenant-a"⟩
      , ⟨"tenant_agents", "eng-b", "executor", .actor "eng-b"⟩
      , ⟨"tenant_agents", "eng-b", "parent", .object "tenants" "tenant-b"⟩
      , ⟨"tenant_agents", "eng-a", "executor", .actor "eng-a"⟩
      , ⟨"tenant_agents", "eng-a", "parent", .object "tenants" "tenant-a"⟩
      , ⟨"tenants", "tenant-b", "member", .actor "member-b"⟩
      , ⟨"tenants", "tenant-b", "administrator", .actor "eng-b"⟩
      , ⟨"tenants", "tenant-b", "tenant_owner", .actor "user-b"⟩
      , ⟨"tenants", "tenant-a", "member", .actor "member-a"⟩
      , ⟨"tenants", "tenant-a", "administrator", .actor "eng-a"⟩
      , ⟨"tenants", "tenant-a", "tenant_owner", .actor "user-a"⟩
      , ⟨"tenant_registrations", "tenant-b", "parent", .object "nodes" "node-1"⟩
      , ⟨"tenant_registrations", "tenant-a", "parent", .object "nodes" "node-1"⟩
      , ⟨"tenants", "tenant-b", "parent", .object "nodes" "node-1"⟩
      , ⟨"tenants", "tenant-a", "parent", .object "nodes" "node-1"⟩
      , ⟨"nodes", "node-1", "administrator", .actor "node-admin"⟩ ]
    enrolled := [] }

/-- **Reachability Theorem (`two_tenant_witness_is_reachable`):**
`twoTenantWitness` is legally reached from `initialNodeState` via 29 verified
`AdmittedStep "node-1"` transitions, every one checking `objectTenantActive`,
`parentTypeAdmitted`, `subjectAdmitted`, `gatedCreateAllowed`, `linkAllowed`,
and `hasParentLink = false`! -/
theorem two_tenant_witness_is_reachable :
    Reachable "node-1" initialNodeState twoTenantWitness := by
  refine .step (.grant _ "op" ⟨"nodes", "node-1", "tenant_creator", .actor "user-a"⟩ (by decide) (by decide)) ?_
  refine .step (.grant _ "op" ⟨"nodes", "node-1", "tenant_creator", .actor "user-b"⟩ (by decide) (by decide)) ?_
  refine .step (.create _ "user-a" "tenants" "tenant-a" "nodes" "node-1" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.create _ "user-b" "tenants" "tenant-b" "nodes" "node-1" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.create _ "op" "tenant_registrations" "tenant-a" "nodes" "node-1" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.create _ "op" "tenant_registrations" "tenant-b" "nodes" "node-1" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.revoke _ "op" ⟨"nodes", "node-1", "tenant_creator", .actor "user-a"⟩ (by decide) (by decide) (by decide)) ?_
  refine .step (.revoke _ "op" ⟨"nodes", "node-1", "tenant_creator", .actor "user-b"⟩ (by decide) (by decide) (by decide)) ?_
  refine .step (.grant _ "user-a" ⟨"tenants", "tenant-a", "tenant_owner", .actor "user-a"⟩ (by decide) (by decide)) ?_
  refine .step (.grant _ "user-a" ⟨"tenants", "tenant-a", "administrator", .actor "eng-a"⟩ (by decide) (by decide)) ?_
  refine .step (.grant _ "user-a" ⟨"tenants", "tenant-a", "member", .actor "member-a"⟩ (by decide) (by decide)) ?_
  refine .step (.grant _ "user-b" ⟨"tenants", "tenant-b", "tenant_owner", .actor "user-b"⟩ (by decide) (by decide)) ?_
  refine .step (.grant _ "user-b" ⟨"tenants", "tenant-b", "administrator", .actor "eng-b"⟩ (by decide) (by decide)) ?_
  refine .step (.grant _ "user-b" ⟨"tenants", "tenant-b", "member", .actor "member-b"⟩ (by decide) (by decide)) ?_
  refine .step (.create _ "user-a" "tenant_agents" "eng-a" "tenants" "tenant-a" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.grant _ "user-a" ⟨"tenant_agents", "eng-a", "executor", .actor "eng-a"⟩ (by decide) (by decide)) ?_
  refine .step (.create _ "user-b" "tenant_agents" "eng-b" "tenants" "tenant-b" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.grant _ "user-b" ⟨"tenant_agents", "eng-b", "executor", .actor "eng-b"⟩ (by decide) (by decide)) ?_
  refine .step (.create _ "user-a" "tenant_configuration" "tools-a" "tenants" "tenant-a" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.create _ "user-b" "tenant_configuration" "tools-b" "tenants" "tenant-b" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.create _ "user-a" "tenant_secret_configuration" "secret-a" "tenants" "tenant-a" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.create _ "user-b" "tenant_secret_configuration" "secret-b" "tenants" "tenant-b" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.create _ "user-a" "sessions" "sess-a" "tenant_agents" "eng-a" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.create _ "user-b" "sessions" "sess-b" "tenant_agents" "eng-b" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.create _ "op" "shared_inference_backends" "backend-1" "nodes" "node-1" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  refine .step (.grant _ "op" ⟨"shared_inference_backends", "backend-1", "uses",
    .entitySet "tenants" "tenant-a" "tenant_owner"⟩ (by decide) (by decide)) ?_
  refine .step (.grant _ "op" ⟨"shared_inference_backends", "backend-1", "uses",
    .entitySet "tenants" "tenant-a" "administrator"⟩ (by decide) (by decide)) ?_
  refine .step (.grant _ "op" ⟨"shared_inference_backends", "backend-1", "uses",
    .entitySet "tenants" "tenant-a" "member"⟩ (by decide) (by decide)) ?_
  refine .step (.create _ "op" "blob_cache" "blob-1" "nodes" "node-1" (by decide) (by decide) (by decide) (by decide) (by decide) (by decide)) ?_
  exact .refl twoTenantWitness

/-- **Fuel-Independent Suspension Denial (`effective_read_on_suspended_tenant_denied_at_any_fuel`):**
Because `objectTenantActive` always resolves parent chains at fixed sufficient
depth `6` and fails closed on `none`, deleting `tenant_registrations` `"tenant-a"`
denies `effectiveTenantAllowed` and `effectiveReadOnNode` for ALL `fuel : Nat`
(including `fuel = 1`, directly preventing low-fuel fail-open!). -/
theorem effective_read_on_suspended_tenant_denied_at_any_fuel (fuel : Nat) :
    let sSuspA := admittedDelete "node-1" 6 twoTenantWitness "node-admin" "tenant_registrations" "tenant-a"
    effectiveTenantAllowed sSuspA "node-1" fuel "user-a" "tenant_secret_configuration" "secret-a" "read" = false ∧
    effectiveReadOnNode "node-1" (recipientHolder .tenantOwner) fuel sSuspA "user-a" "tenant_secret_configuration" "secret-a" = false ∧
    effectiveTenantAllowed sSuspA "node-1" fuel "user-a" "tenant_configuration" "tools-a" "read" = false := by
  have hObjFalse :
      objectTenantActive
        (admittedDelete "node-1" 6 twoTenantWitness "node-admin" "tenant_registrations" "tenant-a")
        "node-1" "tenant_secret_configuration" "secret-a" = false := by decide
  have hToolsFalse :
      objectTenantActive
        (admittedDelete "node-1" 6 twoTenantWitness "node-admin" "tenant_registrations" "tenant-a")
        "node-1" "tenant_configuration" "tools-a" = false := by decide
  have hNoBypass : (recipientHolder .tenantOwner).holds "bypass-dac" = false := by decide
  simp [effectiveTenantAllowed, effectiveReadOnNode, Identity.Household.readObserved,
    hObjFalse, hToolsFalse, hNoBypass]

/-- Runtime admission suspension, referential integrity, cross-tenant mailbox
injection rejection, and Node-tier create-gate witnesses:
1. Deleting `tenant_registrations` `"tenant-a"` suspends ALL reads AND ALL
   `admittedCreate`/`admittedGrant`/`admittedRevoke`/`admittedDelete` mutations
   for Tenant A while sibling Tenant B stays active.
2. Deleting `"sessions"` `"sess-a"` while `"delivered_requests"` `"ra"` holds a
   `session` edge to it is REFUSED (no dangling `session` ID reuse!).
3. Deleting `"tenant_agents"` `"eng-a"` while `"tenant_configuration"` `"tools-a"`
   holds a `selected_by` entitySet edge to it is REFUSED (no dangling
   `selected_by` ID reuse!).
4. Tenant B cannot grant `mailbox_items#recipient -> .actor "user-a"` on a
   Tenant B mailbox item (no cross-tenant mailbox injection!).
5. No tenant actor (`member-a`, `user-a`, `eng-a`) can create Node-tier
   operational/transport resources (`operations`, `owed_deliveries`,
   `application_pairings`, `pairing_observations`, `discovery`,
   `scoped_discovery`, `enrollment_records`). -/
theorem deleting_registration_suspends_only_target_tenant :
    let s0 := twoTenantWitness
    let sSuspA := admittedDelete "node-1" 6 s0 "node-admin" "tenant_registrations" "tenant-a"
    effectiveTenantAllowed s0 "node-1" 6 "user-a" "tenant_configuration" "tools-a" "read" = true ∧
    effectiveReadOnNode "node-1" (recipientHolder .tenantOwner) 6 s0 "user-a" "tenant_configuration" "tools-a" = true ∧
    effectiveTenantAllowed sSuspA "node-1" 6 "user-a" "tenant_configuration" "tools-a" "read" = false ∧
    effectiveTenantAllowed sSuspA "node-1" 6 "eng-a" "tenant_configuration" "tools-a" "update" = false ∧
    admittedCreate "node-1" sSuspA "user-a" "tenant_configuration" "tools-a2" "tenants" "tenant-a" = sSuspA ∧
    admittedGrant "node-1" 6 sSuspA "user-a" ⟨"tenants", "tenant-a", "member", .actor "member-a2"⟩ = sSuspA ∧
    admittedDelete "node-1" 6 sSuspA "user-a" "sessions" "sess-a" = sSuspA ∧
    effectiveTenantAllowed sSuspA "node-1" 6 "user-b" "tenant_configuration" "tools-b" "read" = true ∧
    allowed 6 s0 "user-a" "tenant_registrations" "tenant-b" "delete" = false ∧
    admittedRevoke "node-1" 6 s0 "user-a" ⟨"tenant_agents", "eng-a", "parent", .object "tenants" "tenant-a"⟩ = s0 ∧
    admittedDelete "node-1" 6 s0 "user-a" "tenant_agents" "eng-a" = s0 :=
  ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

/-- Referential integrity (`session` + `selected_by` incoming refs block delete)
and cross-tenant `mailbox_items#recipient` rejection witness. -/
theorem dangling_ref_and_mailbox_injection_witness :
    let s0 := twoTenantWitness
    let sReq := admittedCreate "node-1" s0 "user-a" "delivered_requests" "ra" "tenant_agents" "eng-a"
    let sLinked := admittedGrant "node-1" 6 sReq "user-a" ⟨"delivered_requests", "ra", "session", .object "sessions" "sess-a"⟩
    let sSel := admittedGrant "node-1" 6 s0 "user-a" ⟨"tenant_configuration", "tools-a", "selected_by", .entitySet "tenant_agents" "eng-a" "executor"⟩
    let sSelNoSess := admittedDelete "node-1" 6 sSel "user-a" "sessions" "sess-a"
    let sMbB := admittedCreate "node-1" s0 "user-b" "mailbox_items" "mb-b" "tenant_agents" "eng-b"
    deletePermitted "node-1" 6 sLinked "user-a" "sessions" "sess-a" = false ∧
    deletePermitted "node-1" 6 sSelNoSess "user-a" "tenant_agents" "eng-a" = false ∧
    linkAllowed 6 sMbB "user-b" ⟨"mailbox_items", "mb-b", "recipient", .actor "user-a"⟩ = false := by
  refine ⟨by decide, by decide, by decide⟩

/-- Cross-tenant executor hijacking, forward-dangling references, cross-tenant
delete-pinning DoS, Node-tier create gates, and empty-tenant decommissioning
witnesses on `twoTenantWitness` / `initialNodeState`. -/
theorem cross_tenant_ref_executor_and_decommission_witness :
    let s0 := twoTenantWitness
    let sEmptyTenant := admittedCreate "node-1" initialNodeState "op" "tenants" "tenant-empty" "nodes" "node-1"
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
  (res = "tenant_configuration" ∧ id = "tools-a") ∨
  (res = "tenant_secret_configuration" ∧ id = "secret-a") ∨
  (res = "sessions" ∧ id = "sess-a")

def inTenantABool (res id : String) : Bool :=
  (res == "tenants" && id == "tenant-a") ||
  (res == "tenant_agents" && id == "eng-a") ||
  (res == "tenant_configuration" && id == "tools-a") ||
  (res == "tenant_secret_configuration" && id == "secret-a") ||
  (res == "sessions" && id == "sess-a")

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
    rcases h with ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩ <;> decide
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
    effectiveRead (recipientHolder .nodeOperatorUser) 6 twoTenantWitness "node-admin"
      "tenant_secret_configuration" "secret-a" = false ∧
    gatedCreateAllowed tenantPolicy twoTenantWitness "user-b" "sessions" "tenant_agents" "eng-a" = false ∧
    parentLinkAllowed tenantPolicy twoTenantWitness "user-b"
      ⟨"sessions", "sess-b", "parent", .object "tenant_agents" "eng-a"⟩ = false ∧
    allowed 6 twoTenantWitness "user-a" "tenant_configuration" "tools-a" "read" = true ∧
    allowed 6 twoTenantWitness "member-a" "tenant_secret_configuration" "secret-a" "read" = false := by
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
    by decide, by decide, by decide, by decide, by decide, by decide, by decide, by decide⟩

theorem shared_backend_use_grants_no_secret_or_mutation :
    allowed 6 twoTenantWitness "user-a" "shared_inference_backends" "backend-1" "use" = true ∧
    allowed 6 twoTenantWitness "eng-a" "shared_inference_backends" "backend-1" "use" = true ∧
    allowed 6 twoTenantWitness "member-a" "shared_inference_backends" "backend-1" "use" = true ∧
    allowed 6 twoTenantWitness "user-a" "shared_inference_backends" "backend-1" "read_secret" = false ∧
    allowed 6 twoTenantWitness "user-a" "shared_inference_backends" "backend-1" "update" = false ∧
    allowed 6 twoTenantWitness "user-a" "shared_inference_backends" "backend-1" "delete" = false ∧
    allowed 6 twoTenantWitness "eng-a" "shared_inference_backends" "backend-1" "read_secret" = false ∧
    allowed 6 twoTenantWitness "user-b" "shared_inference_backends" "backend-1" "use" = false ∧
    mayManage 6 twoTenantWitness "user-a"
      ⟨"shared_inference_backends", "backend-1", "uses", .actor "user-b"⟩ = false ∧
    allowed 6 twoTenantWitness "node-admin" "shared_inference_backends" "backend-1" "read_secret" = true ∧
    allowed 6 twoTenantWitness "user-a" "blob_cache" "blob-1" "read" = false ∧
    allowed 6 twoTenantWitness "node-admin" "blob_cache" "blob-1" "read" = true := by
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
      , ⟨"session_interrupts", "sint", "user"⟩ ]
    relations :=
      [ ⟨"nodes", "node", "administrator", .actor "admin-eng"⟩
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
      , ⟨"session_interrupts", "sint", "parent", .object "sessions" "sess"⟩ ]
    enrolled := [] }

def singleTenantState : State :=
  { objects :=
      [ ⟨"nodes", "node", "user"⟩
      , ⟨"tenants", "default-tenant", "user"⟩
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
      , ⟨"tenant_default_agent_selections", "sel", "user"⟩
      , ⟨"tenant_configuration", "cfg", "user"⟩
      , ⟨"tenant_workspace_roots", "root", "user"⟩
      , ⟨"tenant_secret_configuration", "sec", "user"⟩
      , ⟨"tenant_agents", "worker", "user"⟩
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
      , ⟨"session_interrupts", "sint", "user"⟩ ]
    relations :=
      [ ⟨"nodes", "node", "administrator", .actor "admin-eng"⟩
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
      , ⟨"tenant_secret_configuration", "sec", "parent", .object "tenants" "default-tenant"⟩
      , ⟨"tenant_agents", "worker", "parent", .object "tenants" "default-tenant"⟩
      , ⟨"tenant_agents", "worker", "executor", .actor "worker"⟩
      , ⟨"sessions", "sess", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"sessions", "sess", "working_agent", .actor "worker"⟩
      , ⟨"delivered_requests", "req", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"delivered_requests", "req", "session", .object "sessions" "sess"⟩
      , ⟨"delivered_requests", "req", "working_agent", .actor "worker"⟩
      , ⟨"request_retry_budgets", "budget", "parent", .object "delivered_requests" "req"⟩
      , ⟨"goal_controls", "gctrl", "parent", .object "sessions" "sess"⟩
      , ⟨"goal_controls", "gctrl", "working_agent", .actor "worker"⟩
      , ⟨"goal_policies", "gpol", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"goal_policies", "gpol", "reader", .actor "worker"⟩
      , ⟨"goal_receipts", "grcpt", "parent", .object "goal_controls" "gctrl"⟩
      , ⟨"agent_children", "achild", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"agent_memory", "mem", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"agent_memory_facts", "fact", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"workspaces", "ws", "parent", .object "tenant_agents" "worker"⟩
      , ⟨"workspace_children", "wschild", "parent", .object "workspaces" "ws"⟩
      , ⟨"children", "child", "parent", .object "sessions" "sess"⟩
      , ⟨"session_interrupts", "sint", "parent", .object "sessions" "sess"⟩ ]
    enrolled := [] }

def householdToTenantResource : String → String
  | "default_agent_selections" => "tenant_default_agent_selections"
  | "configuration" => "tenant_configuration"
  | "workspace_roots" => "tenant_workspace_roots"
  | "secret_configuration" => "tenant_secret_configuration"
  | "agents" => "tenant_agents"
  | other => other

def householdRefinementMatrix : List (String × String × List String) :=
  [ ("nodes", "node", ["read", "update", "delete", "manage_agents"])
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
  , ("session_interrupts", "sint", ["read", "update", "delete"]) ]

/-- Every single resource of `Household.policy` appears in
`householdRefinementMatrix` (zero omitted resource families!). -/
theorem refinement_matrix_covers_all_household_resources :
    Identity.Household.policy.all (fun r =>
      householdRefinementMatrix.any (fun entry => entry.1 == r.name)) = true := by
  decide

/-- **Theorem 4 (`single_tenant_refines_household`):** Across ALL 28 resource
families of `Household.policy` (proven exhaustive by
`refinement_matrix_covers_all_household_resources`) and all 5 canonical roles
(`user`, `admin-eng`, `worker`, `runtime`, `stranger`), the 1-node, 1-tenant
policy reproduces `Household.policy` permissions bit-for-bit without ambient
`bypass-dac`. -/
theorem single_tenant_refines_household :
    (["user", "admin-eng", "worker", "runtime", "stranger"].all fun actor =>
      householdRefinementMatrix.all fun (res, id, perms) =>
        perms.all fun perm =>
          allowed 7 singleTenantState actor (householdToTenantResource res) id perm ==
            Identity.Household.allowed 7 singleHouseholdState actor res id perm) = true := by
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
  | nativeOwner
  deriving DecidableEq, Repr

inductive ResourceClass where
  | tenantRegistration
  | sharedBackend (tenantHasUse : Bool)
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
  | readSecret
  deriving DecidableEq, Repr

def ResourceClass.resourceName : ResourceClass → String
  | .tenantRegistration => "tenant_registrations"
  | .sharedBackend _ => "shared_inference_backends"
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
  | .readSecret => "read_secret"

/-- Pure finite-domain permission evaluator over `(NodeRel, TenantRel,
DirectRel, ResourceClass, ResourceOp)` (independent of `ActorKind`, since ACP
decides by DID relations regardless of whether the DID is a User, Node, or
Agent). Includes `runtimeWriter` on `tenant_secret_configuration`. Proven sound
against `allowedIn tenantPolicy` across all 4,000 combinations. -/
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
  | .sharedBackend tenantHasUse, .use => isNativeOwner || nodeRead || (tenantHasUse && tenantRead)
  | .sharedBackend _, .read => isNativeOwner || nodeRead
  | .sharedBackend _, .readSecret => isNativeOwner || nodeAdmin
  | .sharedBackend _, .update => isNativeOwner || nodeAdmin
  | .sharedBackend _, .delete => isNativeOwner || nodeAdmin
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
  | .tenantSecret, .read => isNativeOwner || directRel == .runtimeWriter || tenantAdmin
  | .tenantSecret, .update => isNativeOwner || directRel == .runtimeWriter || tenantAdmin
  | .tenantSecret, .delete => isNativeOwner || tenantAdmin
  | .tenantSecret, _ => false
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
    | .tenantSecret, .runtimeWriter => [⟨"tenant_secret_configuration", "d", "runtime_writer", .actor "actor"⟩]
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

/-- **Soundness Theorem (`evalPermission_matches_policy`):** Across ALL 4,000
distinct combinations (`5 NodeRels × 4 TenantRels × 5 DirectRels × 8
ResourceClasses × 5 ResourceOps`), `evalPermission` agrees bit-for-bit with
`allowedIn tenantPolicy` on `canonicalStateOf`. -/
theorem evalPermission_matches_policy (nr : NodeRel) (tr : TenantRel)
    (dr : DirectRel) (rc : ResourceClass) (op : ResourceOp) :
    let targetId := match rc with | .tenantRecord => "t" | _ => "d"
    evalPermission nr tr dr rc op =
      allowed 6 (canonicalStateOf nr tr dr rc) "actor" rc.resourceName targetId op.permName := by
  cases rc with
  | tenantRegistration => cases nr <;> cases tr <;> cases dr <;> cases op <;> rfl
  | sharedBackend hasUse => cases hasUse <;> cases nr <;> cases tr <;> cases dr <;> cases op <;> rfl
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

theorem evalPermission_shared_backend_use_only
    (t : TenantRel) (op : ResourceOp) (hNotUse : op ≠ .use) :
    evalPermission .none t .none (.sharedBackend true) op = false := by
  cases t <;> cases op <;> first | exact absurd rfl hNotUse | rfl

end Identity.Tenant

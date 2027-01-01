import Proofs.Store.Identity.Tenant
import Proofs.Store.Identity.TenantEnrollment
import Proofs.Tools.SelfConfig.Types
import Proofs.Tools.SelfConfig.ToolsSave
import Proofs.Tools.Identity.Configuration

/-!
# `TenantEngineer` Positive Tool Allowlist, Authenticated Catalogs, Task/Hook & Plugin Guards, Creation-Time Incarnation Provenance & `Configuration.toolOperationSources` Projection

Enforces the `AdminEngineer` (`sudo`) vs `TenantEngineer` (pure-DB builder)
capability boundary across ALL consumers using ONLY independently authenticated
ACP & catalog facts (never trusting tenant-writable assertions!):

1. **Positive Allowlist Constructed Field-By-Field (`clampToTenantCeiling`, ZERO `{ p with ... }`!):**
   Every field of `ToolsProfile` is constructed explicitly so Lean's compiler
   enforces that any newly added field must be explicitly clamped.
   Plugin approvals, manifest host-effect flags, and datastore ownership /
   protected-collection checks come ONLY from independently authenticated
   `TrustedCatalog` + ACP parent links (never writable in `ToolsPatch`), and
   empty digests (`some ""`) are always rejected (`isValidDigest`).
2. **Physical Incarnation Creation-Time Provenance (`AgentProvenanceState`):**
   `createAgentWithProvenance` assigns a fresh monotonic physical incarnation
   ID and records `provisionedAsNodeAdmin inc := allowed 6 acp creator "nodes" hostingNodeId "update"`
   at creation time. Proven preserved across `promoteActorToNodeAdmin` AND
   `deleteAgentWithProvenance` + recreate!
3. **Node-Tier Tools Document Requirement (`effectiveToolSurface`):**
   An unclamped `AdminEngineer` surface requires ALL FOUR of:
   - immutable creation-time provenance `isAdminProvisionedAgent`,
   - `isPinnedHostingNodeAdmin`,
   - active tenant + authenticated executor, AND
   - the bound `Tools` document itself is node-tier (`"tool_service_registries"`
     parented to `hostingNodeId`, NEVER tenant-writable `tenant_configuration`!).
4. **`Task.command` AND `Task.hooks` Require BOTH `host.bash` AND Node-Tier Task Provenance (`decideTaskLaunch`):**
   A tenant-authored or tenant-writable `Task` document with `hasCommand` or
   `hasHooks` is REFUSED even if presented to a bash-capable `AdminEngineer`!
5. **Native Permission Projection Derived From `Tools.Identity.Configuration.toolOperationSources`:**
   Zero divergent hand-rolled permission table: projects strictly from the
   existing Lean owner `Tools.Identity.Configuration.toolOperationSources` on
   the clamped surface, revoking stale elevated permissions while preserving
   `NodeProvisioning.requiredPermissions` baseline!
-/

namespace SelfConfig.TenantToolsCeiling

open Identity (DID)
open Identity.Household (State)
open Identity.Tenant (TenantId ActorKind allowed tenantActive tenantNodeId
  actorTenantActive admittedCreate admittedDelete)

inductive SchemaScope where
  | none
  | tenantScoped
  | nodeWide
  deriving DecidableEq, Repr

/-- Non-empty digest validator (rejects `some ""` for both plugin digests and
sealed WASM task bundles). -/
def isValidDigest (d : String) : Bool := !d.isEmpty

/-- Tenant-writable plugin reference in `Tools`: contains ONLY the requested
coordinate and optional digest — NEVER self-declared approval or host-effect
flags! -/
structure PluginSelection where
  pluginId : String
  pinnedDigest : Option String
  deriving DecidableEq, Repr

/-- Immutable manifest properties derived by the host from the installed plugin
bundle digest (never writable by tenants!). -/
structure PluginManifest where
  requestsHostEffect : Bool
  requestsUnapprovedNetwork : Bool
  deriving DecidableEq, Repr

/-- Independently authenticated catalog & schema facts (never writable via
`ToolsPatch`!):
- `pluginManifest pluginId digest`: trusted manifest of an installed bundle
- `tenantApprovedPlugin tenantId pluginId digest`: read exclusively from
  `tenant_pack_approvals` (`Collection.packInstallation` / `Collection.pluginSource`),
  whose `create`/`update`/`delete` require `tenants#delete` (`tenant_owner` ONLY —
  `TenantEngineer` has ZERO write access, proven in `Identity.Tenant`!)
- `surfaceTouchesProtected surfaceId`: trusted schema classifier for protected collections. -/
structure TrustedCatalog where
  pluginManifest : String → String → Option PluginManifest
  tenantApprovedPlugin : TenantId → String → String → Bool
  surfaceTouchesProtected : String → Bool

structure ToolsProfile where
  hostFiles : Bool
  hostBash : Bool
  hostCli : Bool
  hostLsp : Bool
  hostRoot : Option String
  agentsEnabled : Bool
  selfTarget : Bool
  enableExternalImportTool : Bool
  enableProviderLimitsTool : Bool
  enableP2pTool : Bool
  enableP2pMutations : Bool
  schemaScope : SchemaScope
  enableGoalTools : Bool
  enableGoalCreation : Bool
  enableSessionHistoryTool : Bool
  enableMemoryTool : Bool
  enableWorkflowJobs : Bool
  enableMcpServices : Bool
  enableUnrestrictedDatastore : Bool
  datastoreSurfaceIds : List String
  hasDeleteSurface : Bool := false
  enableUnapprovedPlugins : Bool
  allowUnpinnedPluginRun : Bool
  pluginSelections : List PluginSelection
  enableScriptPlugin : Bool
  selfConfigCategories : List String
  enablePackInstall : Bool
  enablePackAuthority : Bool
  selfConfigPreview : Bool
  selfConfigNoLockout : Bool
  deriving DecidableEq, Repr

structure ToolsPatch where
  hostFiles : Option Bool := none
  hostBash : Option Bool := none
  hostCli : Option Bool := none
  hostLsp : Option Bool := none
  hostRoot : Option (Option String) := none
  agentsEnabled : Option Bool := none
  selfTarget : Option Bool := none
  enableExternalImportTool : Option Bool := none
  enableProviderLimitsTool : Option Bool := none
  enableP2pTool : Option Bool := none
  enableP2pMutations : Option Bool := none
  schemaScope : Option SchemaScope := none
  enableGoalTools : Option Bool := none
  enableGoalCreation : Option Bool := none
  enableSessionHistoryTool : Option Bool := none
  enableMemoryTool : Option Bool := none
  enableWorkflowJobs : Option Bool := none
  enableMcpServices : Option Bool := none
  enableUnrestrictedDatastore : Option Bool := none
  datastoreSurfaceIds : Option (List String) := none
  hasDeleteSurface : Option Bool := none
  enableUnapprovedPlugins : Option Bool := none
  allowUnpinnedPluginRun : Option Bool := none
  pluginSelections : Option (List PluginSelection) := none
  enableScriptPlugin : Option Bool := none
  selfConfigCategories : Option (List String) := none
  enablePackInstall : Option Bool := none
  enablePackAuthority : Option Bool := none
  selfConfigPreview : Option Bool := none
  selfConfigNoLockout : Option Bool := none
  deriving DecidableEq, Repr

def applyPatch (stored : ToolsProfile) (patch : ToolsPatch) : ToolsProfile :=
  { hostFiles := patch.hostFiles.getD stored.hostFiles
  , hostBash := patch.hostBash.getD stored.hostBash
  , hostCli := patch.hostCli.getD stored.hostCli
  , hostLsp := patch.hostLsp.getD stored.hostLsp
  , hostRoot := patch.hostRoot.getD stored.hostRoot
  , agentsEnabled := patch.agentsEnabled.getD stored.agentsEnabled
  , selfTarget := patch.selfTarget.getD stored.selfTarget
  , enableExternalImportTool := patch.enableExternalImportTool.getD stored.enableExternalImportTool
  , enableProviderLimitsTool := patch.enableProviderLimitsTool.getD stored.enableProviderLimitsTool
  , enableP2pTool := patch.enableP2pTool.getD stored.enableP2pTool
  , enableP2pMutations := patch.enableP2pMutations.getD stored.enableP2pMutations
  , schemaScope := patch.schemaScope.getD stored.schemaScope
  , enableGoalTools := patch.enableGoalTools.getD stored.enableGoalTools
  , enableGoalCreation := patch.enableGoalCreation.getD stored.enableGoalCreation
  , enableSessionHistoryTool := patch.enableSessionHistoryTool.getD stored.enableSessionHistoryTool
  , enableMemoryTool := patch.enableMemoryTool.getD stored.enableMemoryTool
  , enableWorkflowJobs := patch.enableWorkflowJobs.getD stored.enableWorkflowJobs
  , enableMcpServices := patch.enableMcpServices.getD stored.enableMcpServices
  , enableUnrestrictedDatastore := patch.enableUnrestrictedDatastore.getD stored.enableUnrestrictedDatastore
  , datastoreSurfaceIds := patch.datastoreSurfaceIds.getD stored.datastoreSurfaceIds
  , hasDeleteSurface := patch.hasDeleteSurface.getD stored.hasDeleteSurface
  , enableUnapprovedPlugins := patch.enableUnapprovedPlugins.getD stored.enableUnapprovedPlugins
  , allowUnpinnedPluginRun := patch.allowUnpinnedPluginRun.getD stored.allowUnpinnedPluginRun
  , pluginSelections := patch.pluginSelections.getD stored.pluginSelections
  , enableScriptPlugin := patch.enableScriptPlugin.getD stored.enableScriptPlugin
  , selfConfigCategories := patch.selfConfigCategories.getD stored.selfConfigCategories
  , enablePackInstall := patch.enablePackInstall.getD stored.enablePackInstall
  , enablePackAuthority := patch.enablePackAuthority.getD stored.enablePackAuthority
  , selfConfigPreview := patch.selfConfigPreview.getD stored.selfConfigPreview
  , selfConfigNoLockout := patch.selfConfigNoLockout.getD stored.selfConfigNoLockout }

def allowedTenantSelfConfigCategories : List String :=
  ["agent", "tools", "automation", "policy"]

def nodeOnlySelfConfigCategories : List String :=
  ["node", "backend", "profile", "mcp_service"]

theorem tenant_and_node_categories_exhaustively_partition_self_config :
    (∀ c, c ∈ SelfConfig.selfConfigCategories ↔
      c ∈ allowedTenantSelfConfigCategories ∨ c ∈ nodeOnlySelfConfigCategories) ∧
    (∀ c, c ∈ allowedTenantSelfConfigCategories → c ∉ nodeOnlySelfConfigCategories) := by
  constructor
  · intro c
    simp [SelfConfig.selfConfigCategories, allowedTenantSelfConfigCategories,
      nodeOnlySelfConfigCategories]
    tauto
  · intro c hc
    simp only [allowedTenantSelfConfigCategories, List.mem_cons, List.not_mem_nil, or_false] at hc
    rcases hc with rfl | rfl | rfl | rfl <;> decide

/-- Whether the `config` tool exposes agent-catalog operations (`agent create` /
`clone` / `disable` / `default`, exact-ID `context`/`tools`, and foreign-agent
edits within the caller's ACP scope).

Decision:
- Node-tier actors (`tenantBounded = false`) require the explicit `"node"`
  catalog category (`SelfConfig.Scope`).
- Tenant-bounded actors (`TenantEngineer`) never hold `"node"`
  (`nodeOnlySelfConfigCategories`), so they receive tenant-scoped agent-catalog
  exposure iff their `Tools` grants the `"agent"` category AND native DefraDB
  ACP confirms `tenants#manage_agents` (`holdsTenantCatalogAcp = true`).
Node-only categories (`node`, `backend`, `profile`, `mcp_service`) remain
strictly excluded from `allowedTenantSelfConfigCategories` and are never
unlocked by tenant catalog exposure. -/
def effectiveAgentCatalogExposure
    (hasNodeCategory hasAgentCategory tenantBounded holdsTenantCatalogAcp : Bool) : Bool :=
  hasNodeCategory || (tenantBounded && hasAgentCategory && holdsTenantCatalogAcp)

theorem node_tier_catalog_requires_node_category
    (hasNode hasAgent holdsTenantAcp : Bool) :
    effectiveAgentCatalogExposure hasNode hasAgent false holdsTenantAcp = hasNode := by
  simp [effectiveAgentCatalogExposure]

theorem tenant_agent_without_acp_catalog_never_gets_catalog
    (hasAgent : Bool) :
    effectiveAgentCatalogExposure false hasAgent true false = false := by
  simp [effectiveAgentCatalogExposure]

theorem tenant_engineer_with_acp_catalog_gets_catalog_without_node_category :
    effectiveAgentCatalogExposure false true true true = true := rfl

theorem tenant_catalog_exposure_requires_agent_category
    (holdsTenantAcp : Bool) :
    effectiveAgentCatalogExposure false false true holdsTenantAcp = false := by
  simp [effectiveAgentCatalogExposure]

def adminEngineerTools : ToolsProfile :=
  { hostFiles := true
  , hostBash := true
  , hostCli := true
  , hostLsp := true
  , hostRoot := some "/workspace"
  , agentsEnabled := true
  , selfTarget := true
  , enableExternalImportTool := false
  , enableProviderLimitsTool := true
  , enableP2pTool := true
  , enableP2pMutations := true
  , schemaScope := .nodeWide
  , enableGoalTools := true
  , enableGoalCreation := true
  , enableSessionHistoryTool := true
  , enableMemoryTool := true
  , enableWorkflowJobs := true
  , enableMcpServices := true
  , enableUnrestrictedDatastore := true
  , datastoreSurfaceIds := []
  , enableUnapprovedPlugins := false
  , allowUnpinnedPluginRun := false
  , pluginSelections := []
  , enableScriptPlugin := true
  , selfConfigCategories := SelfConfig.selfConfigCategories
  , enablePackInstall := true
  , enablePackAuthority := true
  , selfConfigPreview := true
  , selfConfigNoLockout := true }

def tenantEngineerTools (tenantCatalogEnforced : Bool) : ToolsProfile :=
  { hostFiles := false
  , hostBash := false
  , hostCli := false
  , hostLsp := false
  , hostRoot := none
  , agentsEnabled := false
  , selfTarget := false
  , enableExternalImportTool := false
  , enableProviderLimitsTool := false
  , enableP2pTool := false
  , enableP2pMutations := false
  , schemaScope := if tenantCatalogEnforced then .tenantScoped else .none
  , enableGoalTools := true
  , enableGoalCreation := true
  , enableSessionHistoryTool := true
  , enableMemoryTool := true
  , enableWorkflowJobs := false
  , enableMcpServices := false
  , enableUnrestrictedDatastore := false
  , datastoreSurfaceIds := []
  , enableUnapprovedPlugins := false
  , allowUnpinnedPluginRun := false
  , pluginSelections := []
  , enableScriptPlugin := false
  , selfConfigCategories := allowedTenantSelfConfigCategories
  , enablePackInstall := false
  , enablePackAuthority := false
  , selfConfigPreview := true
  , selfConfigNoLockout := true }

/-! ## Governing `(tenantId, hostingNodeId)` & Authenticated Catalog Predicates -/

def docParentTenant (s : State) (res id : String) : Option TenantId :=
  match s.relations.find? (fun f =>
      f.resource == res && f.id == id && f.relation == "parent" &&
      match f.subject with | .object "tenants" _ => true | _ => false) with
  | some ⟨_, _, _, .object "tenants" t⟩ => some t
  | _ => none

def docParentIsNode (s : State) (res id hostingNodeId : String) : Bool :=
  s.objects.any (fun o => o.resource == res && o.id == id) &&
  s.relations.any (fun f =>
    f.resource == res && f.id == id && f.relation == "parent" &&
    f.subject == .object "nodes" hostingNodeId)

/-- Independently authenticated plugin check: requires a non-empty pinned
digest, a trusted host manifest declaring zero host/unapproved-network effects,
AND explicit tenant-owner approval! -/
def pluginSelectionAllowedForTenant (cat : TrustedCatalog) (t : TenantId)
    (sel : PluginSelection) : Bool :=
  match sel.pinnedDigest with
  | some d =>
      isValidDigest d &&
      cat.tenantApprovedPlugin t sel.pluginId d &&
      match cat.pluginManifest sel.pluginId d with
      | some m => !m.requestsHostEffect && !m.requestsUnapprovedNetwork
      | none => false
  | none => false

/-- Independently authenticated datastore surface check: derives ownership
directly from ACP `docParentTenant` (never a tenant-writable flag!) AND checks
the trusted schema classifier `surfaceTouchesProtected`! -/
def datastoreSurfaceAllowedForTenant (s : State) (cat : TrustedCatalog)
    (t : TenantId) (surfaceId : String) : Bool :=
  (docParentTenant s "tenant_configuration" surfaceId == some t) &&
    !cat.surfaceTouchesProtected surfaceId

/-- Positive allowlist ceiling over the FULL `ToolsProfile` surface using ONLY
independently authenticated ACP & `TrustedCatalog` facts! -/
def tenantToolCeiling (s : State) (cat : TrustedCatalog) (t : TenantId)
    (tenantCatalogEnforced : Bool) (p : ToolsProfile) : Bool :=
  !p.hostFiles &&
  !p.hostBash &&
  !p.hostCli &&
  !p.hostLsp &&
  p.hostRoot.isNone &&
  !p.agentsEnabled &&
  !p.selfTarget &&
  !p.enableExternalImportTool &&
  !p.enableProviderLimitsTool &&
  !p.enableP2pTool &&
  !p.enableP2pMutations &&
  (if tenantCatalogEnforced then p.schemaScope != .nodeWide else p.schemaScope == .none) &&
  !p.enableWorkflowJobs &&
  !p.enableMcpServices &&
  !p.enableUnrestrictedDatastore &&
  p.datastoreSurfaceIds.all (datastoreSurfaceAllowedForTenant s cat t) &&
  !p.enableUnapprovedPlugins &&
  !p.allowUnpinnedPluginRun &&
  p.pluginSelections.all (pluginSelectionAllowedForTenant cat t) &&
  !p.enableScriptPlugin &&
  !p.enablePackInstall &&
  !p.enablePackAuthority &&
  p.selfConfigNoLockout &&
  p.selfConfigCategories.all (fun c => allowedTenantSelfConfigCategories.contains c)

/-- Explicit field-by-field runtime consumption clamp (NO `{ p with ... }` record
update syntax, so Lean's compiler forces any newly added `ToolsProfile` field
to be explicitly handled here!): projects ANY stored `ToolsProfile` down into
the positive tenant allowlist ceiling using authenticated ACP & `TrustedCatalog`! -/
def clampToTenantCeiling (s : State) (cat : TrustedCatalog) (t : TenantId)
    (tenantCatalogEnforced : Bool) (p : ToolsProfile) : ToolsProfile :=
  { hostFiles := false
  , hostBash := false
  , hostCli := false
  , hostLsp := false
  , hostRoot := none
  , agentsEnabled := false
  , selfTarget := false
  , enableExternalImportTool := false
  , enableProviderLimitsTool := false
  , enableP2pTool := false
  , enableP2pMutations := false
  , schemaScope :=
      if tenantCatalogEnforced then
        match p.schemaScope with | .nodeWide => .tenantScoped | sc => sc
      else .none
  , enableGoalTools := p.enableGoalTools
  , enableGoalCreation := p.enableGoalTools && p.enableGoalCreation
  , enableSessionHistoryTool := p.enableSessionHistoryTool
  , enableMemoryTool := p.enableMemoryTool
  , enableWorkflowJobs := false
  , enableMcpServices := false
  , enableUnrestrictedDatastore := false
  , datastoreSurfaceIds := p.datastoreSurfaceIds.filter (datastoreSurfaceAllowedForTenant s cat t)
  , enableUnapprovedPlugins := false
  , allowUnpinnedPluginRun := false
  , pluginSelections := p.pluginSelections.filter (pluginSelectionAllowedForTenant cat t)
  , enableScriptPlugin := false
  , selfConfigCategories := p.selfConfigCategories.filter
      (fun c => allowedTenantSelfConfigCategories.contains c)
  , enablePackInstall := false
  , enablePackAuthority := false
  , selfConfigPreview := p.selfConfigPreview
  , selfConfigNoLockout := true }

theorem clampToTenantCeiling_always_satisfies_ceiling
    (s : State) (cat : TrustedCatalog) (t : TenantId)
    (tenantCatalogEnforced : Bool) (p : ToolsProfile) :
    tenantToolCeiling s cat t tenantCatalogEnforced
      (clampToTenantCeiling s cat t tenantCatalogEnforced p) = true := by
  have hCats :
      (p.selfConfigCategories.filter
        (fun c => allowedTenantSelfConfigCategories.contains c)).all
        (fun c => allowedTenantSelfConfigCategories.contains c) = true := by
    rw [List.all_eq_true]; intro c hc; exact (List.mem_filter.mp hc).2
  have hPlug :
      (p.pluginSelections.filter (pluginSelectionAllowedForTenant cat t)).all
        (pluginSelectionAllowedForTenant cat t) = true := by
    rw [List.all_eq_true]; intro x hx; exact (List.mem_filter.mp hx).2
  have hDs :
      (p.datastoreSurfaceIds.filter (datastoreSurfaceAllowedForTenant s cat t)).all
        (datastoreSurfaceAllowedForTenant s cat t) = true := by
    rw [List.all_eq_true]; intro x hx; exact (List.mem_filter.mp hx).2
  cases tenantCatalogEnforced with
  | false =>
    simp [tenantToolCeiling, clampToTenantCeiling, hCats, hPlug, hDs]
  | true =>
    cases hS : p.schemaScope <;>
      simp [tenantToolCeiling, clampToTenantCeiling, hS, hCats, hPlug, hDs]

/-! ## Physical Incarnation Creation-Time Provenance (Closed Over Promotion, Delete & Reuse!) -/

/-- State pairing live ACP `acp` with an immutable physical-incarnation table
for `tenant_agents` documents:
- `incarnationOf agentDocId`: current physical incarnation ID (`Nat`), cleared
  on deletion and freshly incremented on every creation (`nextIncarnation`)!
- `provisionedAsNodeAdmin inc`: immutable boolean recorded ONLY at
  `createAgentWithProvenance` from `allowed 6 acp creator "nodes" hostingNodeId "update"`. -/
structure TaskSpec where
  taskDocRes : String
  taskDocId : String
  taskAuthor : DID
  taskRevision : String
  hasCommand : Bool
  hasHooks : Bool
  usesWasmBundle : Bool := false
  wasmBundlePinnedDigest : Option String := none
  deriving DecidableEq, Repr

/-- Physical creation-time provenance AND authenticated document bindings:
- `incarnationOf agentDocId`: physical incarnation assigned at creation and
  detached upon deletion (so deleting & recreating an agent ID NEVER inherits
  prior admin provenance!).
- `nextIncarnation`: strictly increasing fresh incarnation counter.
- `provisionedAsNodeAdmin inc`: immutable boolean recorded ONLY at
  `createAgentWithProvenance` from `allowed 6 acp creator "nodes" hostingNodeId "update"`.
- `selectedToolsOf agentDocId`: the agent's authenticated bound `(toolsDocRes, toolsDocId)`!
- `toolsDocOf res id`: the physical `ToolsProfile` stored at `(res, id)`!
- `taskDocOf res id`: the physical `TaskSpec` stored at `(res, id)`! -/
structure AgentProvenanceState where
  acp : State
  incarnationOf : String → Option Nat
  nextIncarnation : Nat
  provisionedAsNodeAdmin : Nat → Bool
  selectedToolsOf : String → Option (String × String)
  toolsDocOf : String → String → Option ToolsProfile
  taskDocOf : String → String → Option TaskSpec

/-- **Global Provenance Freshness & Uniqueness Invariant (`WellFormedProvenance`):**
Every live agent incarnation is strictly below `nextIncarnation`, AND distinct
agent doc IDs never share an incarnation ID! -/
def WellFormedProvenance (ps : AgentProvenanceState) : Prop :=
  (∀ id inc, ps.incarnationOf id = some inc → inc < ps.nextIncarnation) ∧
  (∀ id1 id2 inc, ps.incarnationOf id1 = some inc → ps.incarnationOf id2 = some inc → id1 = id2)

def isAdminProvisionedAgent (ps : AgentProvenanceState) (agentDocId : String) : Bool :=
  match ps.incarnationOf agentDocId with
  | some inc => ps.provisionedAsNodeAdmin inc
  | none => false

/-- Create a `tenant_agents` document and atomically record immutable
creation-time provenance against a fresh physical `incarnationId`. -/
def createAgentWithProvenance (ps : AgentProvenanceState) (hostingNodeId : String)
    (creator : DID) (agentDocId : String) (tenantId : TenantId) : AgentProvenanceState :=
  let fresh := !(ps.acp.objects.any (fun o => o.resource == "tenant_agents" && o.id == agentDocId))
  let nextAcp := admittedCreate hostingNodeId ps.acp creator "tenant_agents" agentDocId "tenants" tenantId
  if fresh && nextAcp.objects.any (fun o => o.resource == "tenant_agents" && o.id == agentDocId) then
    let inc := ps.nextIncarnation
    let wasNodeAdmin := allowed 6 ps.acp creator "nodes" hostingNodeId "update"
    { ps with
      acp := nextAcp
      incarnationOf := fun id => if id == agentDocId then some inc else ps.incarnationOf id
      nextIncarnation := inc + 1
      provisionedAsNodeAdmin := fun k => if k == inc then wasNodeAdmin else ps.provisionedAsNodeAdmin k }
  else ps

/-- Promote an actor to `nodes#administrator` in ACP WITHOUT touching any
existing incarnation's creation-time provenance! -/
def promoteActorToNodeAdmin (ps : AgentProvenanceState) (hostingNodeId : String)
    (nodeOp target : DID) : AgentProvenanceState :=
  { ps with
    acp := Identity.Tenant.admittedGrant hostingNodeId 6 ps.acp nodeOp
      ⟨"nodes", hostingNodeId, "administrator", .actor target⟩ }

/-- Delete a `tenant_agents` document and detach its current incarnation binding
(previous incarnation provenance is never inherited by a future reuse of `agentDocId`!). -/
def deleteAgentWithProvenance (ps : AgentProvenanceState) (hostingNodeId : String)
    (actor : DID) (agentDocId : String) : AgentProvenanceState :=
  let nextAcp := admittedDelete hostingNodeId 6 ps.acp actor "tenant_agents" agentDocId
  if !(nextAcp.objects.any (fun o => o.resource == "tenant_agents" && o.id == agentDocId)) then
    { ps with
      acp := nextAcp
      incarnationOf := fun id => if id == agentDocId then none else ps.incarnationOf id }
  else ps

/-- **Theorem (`createAgentWithProvenance_preserves_wellFormed`):**
`WellFormedProvenance` is preserved across `createAgentWithProvenance`, AND
creating `agentDocId` NEVER overwrites any OTHER live agent's provenance! -/
theorem createAgentWithProvenance_preserves_wellFormed
    (ps : AgentProvenanceState) (hostingNodeId : String)
    (creator : DID) (agentDocId : String) (tenantId : TenantId)
    (hWF : WellFormedProvenance ps) :
    let ps' := createAgentWithProvenance ps hostingNodeId creator agentDocId tenantId
    WellFormedProvenance ps' ∧
    (∀ otherId, otherId ≠ agentDocId →
      isAdminProvisionedAgent ps' otherId = isAdminProvisionedAgent ps otherId) := by
  unfold createAgentWithProvenance
  dsimp only
  split
  · refine ⟨⟨?_, ?_⟩, ?_⟩
    · intro id inc hInc
      by_cases hEq : id = agentDocId
      · simp [hEq] at hInc; subst hInc; dsimp only; omega
      · have hF : (id == agentDocId) = false := beq_false_of_ne hEq
        simp [hF] at hInc
        have hLt := hWF.1 id inc hInc
        dsimp only; omega
    · intro id1 id2 inc h1 h2
      by_cases hEq1 : id1 = agentDocId <;> by_cases hEq2 : id2 = agentDocId
      · rw [hEq1, hEq2]
      · simp [hEq1] at h1
        have hF2 : (id2 == agentDocId) = false := beq_false_of_ne hEq2
        simp [hF2] at h2
        have hLt := hWF.1 id2 inc h2
        omega
      · have hF1 : (id1 == agentDocId) = false := beq_false_of_ne hEq1
        simp [hF1] at h1; simp [hEq2] at h2
        have hLt := hWF.1 id1 inc h1
        omega
      · have hF1 : (id1 == agentDocId) = false := beq_false_of_ne hEq1
        have hF2 : (id2 == agentDocId) = false := beq_false_of_ne hEq2
        simp [hF1] at h1; simp [hF2] at h2
        exact hWF.2 id1 id2 inc h1 h2
    · intro otherId hNe
      have hF : (otherId == agentDocId) = false := beq_false_of_ne hNe
      unfold isAdminProvisionedAgent
      simp only [hF, Bool.false_eq_true, ↓reduceIte]
      cases hInc : ps.incarnationOf otherId with
      | none => rfl
      | some k =>
        have hLt := hWF.1 otherId k hInc
        have hKNe : (k == ps.nextIncarnation) = false := beq_false_of_ne (by omega)
        simp [hKNe]
  · exact ⟨hWF, fun _ _ => rfl⟩

theorem deleteAgentWithProvenance_preserves_wellFormed
    (ps : AgentProvenanceState) (hostingNodeId : String) (actor : DID) (agentDocId : String)
    (hWF : WellFormedProvenance ps) :
    WellFormedProvenance (deleteAgentWithProvenance ps hostingNodeId actor agentDocId) := by
  unfold deleteAgentWithProvenance
  dsimp only
  split
  · refine ⟨?_, ?_⟩
    · intro id inc hInc
      by_cases hEq : id = agentDocId
      · simp [hEq] at hInc
      · have hF : (id == agentDocId) = false := beq_false_of_ne hEq
        simp [hF] at hInc; exact hWF.1 id inc hInc
    · intro id1 id2 inc h1 h2
      by_cases hEq1 : id1 = agentDocId
      · simp [hEq1] at h1
      · by_cases hEq2 : id2 = agentDocId
        · simp [hEq2] at h2
        · have hF1 : (id1 == agentDocId) = false := beq_false_of_ne hEq1
          have hF2 : (id2 == agentDocId) = false := beq_false_of_ne hEq2
          simp [hF1] at h1; simp [hF2] at h2
          exact hWF.2 id1 id2 inc h1 h2
  · exact hWF

theorem promoteActorToNodeAdmin_preserves_wellFormed
    (ps : AgentProvenanceState) (hostingNodeId : String) (nodeOp target : DID)
    (hWF : WellFormedProvenance ps) :
    WellFormedProvenance (promoteActorToNodeAdmin ps hostingNodeId nodeOp target) := hWF

/-- **Theorem (`promotion_preserves_creation_time_provenance`):**
Promoting ANY actor (including the creator of `agentDocId` and `agentDocId`'s
executor!) to `nodes#administrator` NEVER changes `isAdminProvisionedAgent`! -/
theorem promotion_preserves_creation_time_provenance
    (ps : AgentProvenanceState) (hostingNodeId : String) (nodeOp target : DID)
    (agentDocId : String) :
    isAdminProvisionedAgent (promoteActorToNodeAdmin ps hostingNodeId nodeOp target) agentDocId =
      isAdminProvisionedAgent ps agentDocId := rfl

/-- **Theorem (`create_by_non_node_admin_records_false_provenance`):**
Whenever `creator` lacked `nodes#update` on `hostingNodeId` at creation time,
`createAgentWithProvenance` records `isAdminProvisionedAgent = false` — even if
a previous deleted incarnation of `agentDocId` had `true`! -/
theorem create_by_non_node_admin_records_false_provenance
    (ps : AgentProvenanceState) (hostingNodeId : String)
    (creator : DID) (agentDocId : String) (tenantId : TenantId)
    (hNotAdminAtCreate : allowed 6 ps.acp creator "nodes" hostingNodeId "update" = false)
    (hPriorFalseOrAbsent : isAdminProvisionedAgent ps agentDocId = false) :
    isAdminProvisionedAgent
      (createAgentWithProvenance ps hostingNodeId creator agentDocId tenantId) agentDocId = false := by
  unfold createAgentWithProvenance
  dsimp only
  split
  · simp [isAdminProvisionedAgent, hNotAdminAtCreate]
  · exact hPriorFalseOrAbsent

def isPinnedHostingNodeAdmin (s : State) (hostingNodeId : String)
    (t : TenantId) (actor : DID) : Bool :=
  (tenantNodeId s t == some hostingNodeId) &&
    allowed 6 s actor "nodes" hostingNodeId "update"

/-- **Physically Grounded Runtime Consumption Enforcement (`effectiveToolSurface`):**
NEVER accepts caller-supplied `toolsDocRes`, `toolsDocId`, or `stored`!
Looks up `(toolsDocRes, toolsDocId) := ps.selectedToolsOf agentDocId` AND
`stored := ps.toolsDocOf toolsDocRes toolsDocId`, verifies the Tools document
physically exists in `ps.acp.objects`, and requires ALL FOUR conditions before
returning unclamped `stored`:
1. `isAdminProvisionedAgent ps agentDocId = true` (immutable creation-time provenance),
2. `isPinnedHostingNodeAdmin ps.acp hostingNodeId t agentDid = true`,
3. `toolsDocRes == "tool_service_registries"` AND `docParentIsNode ps.acp toolsDocRes toolsDocId hostingNodeId`
   (the agent's ACTUAL bound Tools doc is node-tier, NEVER tenant-writable `tenant_configuration`!),
4. active tenant + authenticated executor (`tenant_agents#executor` & `tenants#read`)!
Otherwise ALWAYS clamps through `clampToTenantCeiling`! -/
def effectiveToolSurface (ps : AgentProvenanceState) (cat : TrustedCatalog)
    (hostingNodeId : String) (agentDocId : String) (agentDid : DID)
    (tenantCatalogEnforced : Bool) : Option ToolsProfile :=
  match docParentTenant ps.acp "tenant_agents" agentDocId, ps.selectedToolsOf agentDocId with
  | some t, some (toolsDocRes, toolsDocId) =>
      let nodeOwnedTools :=
        toolsDocRes == "tool_service_registries" &&
        docParentIsNode ps.acp toolsDocRes toolsDocId hostingNodeId
      let tenantOwnedTools :=
        toolsDocRes == "tenant_configuration" &&
        docParentTenant ps.acp "tenant_configuration" toolsDocId == some t
      if !tenantActive ps.acp hostingNodeId t then none
      else if !(allowed 6 ps.acp agentDid "tenant_agents" agentDocId "executor" &&
          allowed 6 ps.acp agentDid "tenants" t "read") then none
      else if !(ps.acp.objects.any (fun o => o.resource == toolsDocRes && o.id == toolsDocId) &&
          allowed 6 ps.acp agentDid toolsDocRes toolsDocId "read" &&
          (nodeOwnedTools || tenantOwnedTools)) then none
      else
        match ps.toolsDocOf toolsDocRes toolsDocId with
        | none => none
        | some stored =>
            if isAdminProvisionedAgent ps agentDocId &&
                isPinnedHostingNodeAdmin ps.acp hostingNodeId t agentDid &&
                nodeOwnedTools then
              some stored
            else
              some (clampToTenantCeiling ps.acp cat t tenantCatalogEnforced stored)
  | _, _ => none

/-- **Tenant-Writable Tools Doc Always Clamped Even For AdminEngineer
(`tenant_writable_tools_doc_always_clamped`):**
Whenever an agent's bound `selectedToolsOf agentDocId = some (toolsDocRes, toolsDocId)`
has `toolsDocRes ≠ "tool_service_registries"` (in particular, any tenant-writable
`tenant_configuration` Tools doc!), `effectiveToolSurface` ALWAYS clamps to
`tenantToolCeiling` — even for an admin-provisioned agent holding `nodes#update`! -/
theorem tenant_writable_tools_doc_always_clamped
    (ps : AgentProvenanceState) (cat : TrustedCatalog) (hostingNodeId : String)
    (agentDocId : String) (agentDid : DID) (toolsDocRes toolsDocId : String)
    (hSel : ps.selectedToolsOf agentDocId = some (toolsDocRes, toolsDocId))
    (hNotNodeTools : toolsDocRes ≠ "tool_service_registries")
    (tenantCatalogEnforced : Bool) (eff : ToolsProfile)
    (hEff : effectiveToolSurface ps cat hostingNodeId agentDocId agentDid
      tenantCatalogEnforced = some eff) :
    ∃ t, docParentTenant ps.acp "tenant_agents" agentDocId = some t ∧
      tenantToolCeiling ps.acp cat t tenantCatalogEnforced eff = true := by
  unfold effectiveToolSurface at hEff
  rw [hSel] at hEff
  cases hT : docParentTenant ps.acp "tenant_agents" agentDocId with
  | none => simp [hT] at hEff
  | some t =>
    simp only [hT] at hEff
    split at hEff
    · cases hEff
    · split at hEff
      · cases hEff
      · split at hEff
        · cases hEff
        · cases hDoc : ps.toolsDocOf toolsDocRes toolsDocId with
          | none => simp [hDoc] at hEff
          | some stored =>
            simp only [hDoc] at hEff
            have hF : (toolsDocRes == "tool_service_registries") = false := beq_false_of_ne hNotNodeTools
            simp only [hF, Bool.false_and, Bool.and_false, Bool.false_eq_true, ↓reduceIte] at hEff
            injection hEff with hEq
            rw [← hEq]
            exact ⟨t, rfl, clampToTenantCeiling_always_satisfies_ceiling ps.acp cat t tenantCatalogEnforced stored⟩

theorem effective_tool_surface_clamped_when_non_admin_or_tenant_provenance
    (ps : AgentProvenanceState) (cat : TrustedCatalog) (hostingNodeId : String)
    (agentDocId : String) (agentDid : DID)
    (hBounded : allowed 6 ps.acp agentDid "nodes" hostingNodeId "update" = false ∨
      isAdminProvisionedAgent ps agentDocId = false)
    (tenantCatalogEnforced : Bool) (eff : ToolsProfile)
    (hEff : effectiveToolSurface ps cat hostingNodeId agentDocId agentDid
      tenantCatalogEnforced = some eff) :
    ∃ t, docParentTenant ps.acp "tenant_agents" agentDocId = some t ∧
      tenantToolCeiling ps.acp cat t tenantCatalogEnforced eff = true := by
  unfold effectiveToolSurface at hEff
  cases hT : docParentTenant ps.acp "tenant_agents" agentDocId with
  | none => simp [hT] at hEff
  | some t =>
    cases hSel : ps.selectedToolsOf agentDocId with
    | none => simp [hT, hSel] at hEff
    | some pair =>
      rcases pair with ⟨toolsDocRes, toolsDocId⟩
      simp only [hT, hSel] at hEff
      split at hEff
      · cases hEff
      · split at hEff
        · cases hEff
        · split at hEff
          · cases hEff
          · cases hDoc : ps.toolsDocOf toolsDocRes toolsDocId with
            | none => simp [hDoc] at hEff
            | some stored =>
              simp only [hDoc] at hEff
              have hGuardFalse : (isAdminProvisionedAgent ps agentDocId &&
                    isPinnedHostingNodeAdmin ps.acp hostingNodeId t agentDid &&
                    (toolsDocRes == "tool_service_registries" &&
                      docParentIsNode ps.acp toolsDocRes toolsDocId hostingNodeId)) = false := by
                rcases hBounded with hNoAdmin | hNoProv
                · simp [isPinnedHostingNodeAdmin, hNoAdmin]
                · simp [hNoProv]
              simp only [hGuardFalse, Bool.false_eq_true, ↓reduceIte] at hEff
              injection hEff with hEq
              rw [← hEq]
              exact ⟨t, rfl, clampToTenantCeiling_always_satisfies_ceiling ps.acp cat t tenantCatalogEnforced stored⟩

/-! ## Physically Grounded `Task.command` & `Task.hooks` Gate -/

/-- Pure capability + physical task-document provenance gate:
1. Verifies `task.taskDocRes == taskDocRes`, `task.taskDocId == taskDocId`,
   `task.taskRevision == expectedRevision`, and `isValidDigest expectedRevision`!
2. If `task.hasCommand || task.hasHooks`: requires ALL FOUR of:
   - `eff.hostBash = true`,
   - `taskDocRes == "command_task_runs"` AND `docParentIsNode s taskDocRes taskDocId hostingNodeId`,
   - the physical `command_task_runs` row in `s.objects` has `o.owner == task.taskAuthor`
     (binding `taskAuthor` physically to the document's recorded owner — NEVER spoofable!),
   - `allowed 6 s task.taskAuthor "nodes" hostingNodeId "update" = true`!
3. If `task.usesWasmBundle`: requires a non-empty pinned digest (`isValidDigest d`)! -/
def taskSpecAllowedForSurface (s : State) (hostingNodeId : String)
    (eff : ToolsProfile) (taskDocRes taskDocId expectedRevision : String)
    (task : TaskSpec) : Bool :=
  let identityOk :=
    task.taskDocRes == taskDocRes &&
    task.taskDocId == taskDocId &&
    task.taskRevision == expectedRevision &&
    isValidDigest expectedRevision &&
    s.objects.any (fun o => o.resource == taskDocRes && o.id == taskDocId)
  let hostExecOk :=
    !(task.hasCommand || task.hasHooks) ||
      (eff.hostBash &&
       taskDocRes == "command_task_runs" &&
       docParentIsNode s taskDocRes taskDocId hostingNodeId &&
       s.objects.any (fun o => o.resource == "command_task_runs" && o.id == taskDocId && o.owner == task.taskAuthor) &&
       allowed 6 s task.taskAuthor "nodes" hostingNodeId "update")
  let wasmOk :=
    !task.usesWasmBundle ||
      match task.wasmBundlePinnedDigest with
      | some d => isValidDigest d
      | none => false
  identityOk && hostExecOk && wasmOk

def taskDocAccessibleForAgent (s : State) (hostingNodeId : String) (t : TenantId)
    (agentDid : DID) (taskDocRes taskDocId : String) : Bool :=
  allowed 6 s agentDid taskDocRes taskDocId "read" &&
  ((taskDocRes == "command_task_runs" && docParentIsNode s taskDocRes taskDocId hostingNodeId) ||
    (taskDocRes == "tenant_configuration" &&
      docParentTenant s "tenant_configuration" taskDocId == some t))

def decideTaskAuthoring (ps : AgentProvenanceState) (cat : TrustedCatalog)
    (hostingNodeId : String) (agentDocId : String) (actor : DID)
    (tenantCatalogEnforced : Bool) (taskDocRes taskDocId expectedRevision : String)
    (task : TaskSpec) : Bool :=
  match docParentTenant ps.acp "tenant_agents" agentDocId,
        effectiveToolSurface ps cat hostingNodeId agentDocId actor tenantCatalogEnforced with
  | some t, some eff =>
      actor == task.taskAuthor &&
      allowed 6 ps.acp actor taskDocRes taskDocId "update" &&
      taskDocAccessibleForAgent ps.acp hostingNodeId t actor taskDocRes taskDocId &&
      taskSpecAllowedForSurface ps.acp hostingNodeId eff taskDocRes taskDocId expectedRevision task
  | _, _ => false

/-- Physically grounded Task launch gate: reads `task` directly from
`ps.taskDocOf taskDocRes taskDocId` (NO caller-supplied `TaskSpec`!), verifying
ACP `read` + same-tenant/node-tier scope (`taskDocAccessibleForAgent`), exact
revision `expectedRevision`, and physical document ownership! -/
def decideTaskLaunch (ps : AgentProvenanceState) (cat : TrustedCatalog)
    (hostingNodeId : String) (agentDocId : String) (agentDid : DID)
    (tenantCatalogEnforced : Bool) (taskDocRes taskDocId expectedRevision : String) : Bool :=
  match docParentTenant ps.acp "tenant_agents" agentDocId,
        effectiveToolSurface ps cat hostingNodeId agentDocId agentDid tenantCatalogEnforced,
        ps.taskDocOf taskDocRes taskDocId with
  | some t, some eff, some task =>
      taskDocAccessibleForAgent ps.acp hostingNodeId t agentDid taskDocRes taskDocId &&
      taskSpecAllowedForSurface ps.acp hostingNodeId eff taskDocRes taskDocId expectedRevision task
  | _, _, _ => false

/-- **Unreadable or Cross-Tenant Tools & Task Documents Refused (Codex H6):**
1. If `agentDid` lacks ACP `"read"` on its selected Tools doc (or a tenant Tools
   doc belongs to another tenant), `effectiveToolSurface` returns `none`.
2. If `agentDid` lacks ACP `"read"` on the Task doc (or a tenant Task doc belongs
   to another tenant), `decideTaskLaunch` returns `false`! -/
theorem unreadable_or_cross_tenant_tools_and_task_refused
    (ps : AgentProvenanceState) (cat : TrustedCatalog) (hostingNodeId : String)
    (agentDocId : String) (agentDid : DID) (tenantCatalogEnforced : Bool) (t : TenantId)
    (hAgentTen : docParentTenant ps.acp "tenant_agents" agentDocId = some t) :
    (∀ toolsDocRes toolsDocId,
      ps.selectedToolsOf agentDocId = some (toolsDocRes, toolsDocId) →
      (allowed 6 ps.acp agentDid toolsDocRes toolsDocId "read" = false ∨
        (toolsDocRes = "tenant_configuration" ∧
          docParentTenant ps.acp "tenant_configuration" toolsDocId ≠ some t)) →
      effectiveToolSurface ps cat hostingNodeId agentDocId agentDid tenantCatalogEnforced = none) ∧
    (∀ taskDocRes taskDocId expectedRevision,
      (allowed 6 ps.acp agentDid taskDocRes taskDocId "read" = false ∨
        (taskDocRes = "tenant_configuration" ∧
          docParentTenant ps.acp "tenant_configuration" taskDocId ≠ some t)) →
      decideTaskLaunch ps cat hostingNodeId agentDocId agentDid
        tenantCatalogEnforced taskDocRes taskDocId expectedRevision = false) := by
  constructor
  · intro toolsDocRes toolsDocId hSel hBad
    unfold effectiveToolSurface
    rw [hAgentTen, hSel]
    dsimp only
    split
    · rfl
    · split
      · rfl
      · rcases hBad with hNoRead | ⟨rfl, hCross⟩
        · simp [hNoRead]
        · have hNe : (docParentTenant ps.acp "tenant_configuration" toolsDocId == some t) = false :=
            beq_false_of_ne hCross
          simp [hNe]
  · intro taskDocRes taskDocId expectedRevision hBad
    unfold decideTaskLaunch
    rw [hAgentTen]
    cases effectiveToolSurface ps cat hostingNodeId agentDocId agentDid tenantCatalogEnforced with
    | none => rfl
    | some eff =>
      cases ps.taskDocOf taskDocRes taskDocId with
      | none => rfl
      | some task =>
        rcases hBad with hNoRead | ⟨rfl, hCross⟩
        · simp [taskDocAccessibleForAgent, hNoRead]
        · have hNe : (docParentTenant ps.acp "tenant_configuration" taskDocId == some t) = false :=
            beq_false_of_ne hCross
          simp [taskDocAccessibleForAgent, hNe]

/-- **Theorem (`task_authoring_requires_author_and_update`):**
Any admitted `decideTaskAuthoring` call entails BOTH `actor = task.taskAuthor`
AND live ACP `"update"` permission for `actor` on `(taskDocRes, taskDocId)`! -/
theorem task_authoring_requires_author_and_update
    (ps : AgentProvenanceState) (cat : TrustedCatalog) (hostingNodeId : String)
    (agentDocId : String) (actor : DID) (tenantCatalogEnforced : Bool)
    (taskDocRes taskDocId expectedRevision : String) (task : TaskSpec)
    (h : decideTaskAuthoring ps cat hostingNodeId agentDocId actor
           tenantCatalogEnforced taskDocRes taskDocId expectedRevision task = true) :
    actor = task.taskAuthor ∧ allowed 6 ps.acp actor taskDocRes taskDocId "update" = true := by
  unfold decideTaskAuthoring at h
  split at h
  · simp only [Bool.and_eq_true, beq_iff_eq] at h
    exact h.1.1
  · cases h

/-- **Theorem (`non_bash_agent_cannot_author_or_launch_task_command_or_hooks`):**
For ANY tenant-bounded agent, BOTH `decideTaskAuthoring` AND `decideTaskLaunch`
return `false` whenever the task has `hasCommand = true` OR `hasHooks = true`! -/
theorem non_bash_agent_cannot_author_or_launch_task_command_or_hooks
    (ps : AgentProvenanceState) (cat : TrustedCatalog) (hostingNodeId : String)
    (agentDocId : String) (agentDid : DID) (tenantCatalogEnforced : Bool)
    (taskDocRes taskDocId expectedRevision : String) (task : TaskSpec)
    (hStored : ps.taskDocOf taskDocRes taskDocId = some task)
    (hTenantBounded : allowed 6 ps.acp agentDid "nodes" hostingNodeId "update" = false ∨
      isAdminProvisionedAgent ps agentDocId = false)
    (hHostExec : task.hasCommand = true ∨ task.hasHooks = true) :
    decideTaskAuthoring ps cat hostingNodeId agentDocId agentDid
      tenantCatalogEnforced taskDocRes taskDocId expectedRevision task = false ∧
    decideTaskLaunch ps cat hostingNodeId agentDocId agentDid
      tenantCatalogEnforced taskDocRes taskDocId expectedRevision = false := by
  have hOr : (task.hasCommand || task.hasHooks) = true := by
    rcases hHostExec with h | h <;> simp [h]
  have hOne : (match docParentTenant ps.acp "tenant_agents" agentDocId,
      effectiveToolSurface ps cat hostingNodeId agentDocId agentDid tenantCatalogEnforced with
    | some t, some eff =>
        taskDocAccessibleForAgent ps.acp hostingNodeId t agentDid taskDocRes taskDocId &&
        taskSpecAllowedForSurface ps.acp hostingNodeId eff taskDocRes taskDocId expectedRevision task
    | _, _ => false) = false := by
    cases hT : docParentTenant ps.acp "tenant_agents" agentDocId with
    | none => rfl
    | some t0 =>
      cases hEff : effectiveToolSurface ps cat hostingNodeId agentDocId agentDid
          tenantCatalogEnforced with
      | none => rfl
      | some eff =>
        have ⟨t, _, hCeil⟩ := effective_tool_surface_clamped_when_non_admin_or_tenant_provenance
          ps cat hostingNodeId agentDocId agentDid hTenantBounded tenantCatalogEnforced eff hEff
        have hNoBash : eff.hostBash = false := by
          simp only [tenantToolCeiling, Bool.and_eq_true, Bool.not_eq_true'] at hCeil
          exact hCeil.1.1.1.1.1.1.1.1.1.1.1.1.1.1.1.1.1.1.1.1.1.1.2
        simp [taskSpecAllowedForSurface, hOr, hNoBash]
  refine ⟨?_, ?_⟩
  · unfold decideTaskAuthoring
    cases hT : docParentTenant ps.acp "tenant_agents" agentDocId with
    | none => rfl
    | some t0 =>
      cases hEff : effectiveToolSurface ps cat hostingNodeId agentDocId agentDid tenantCatalogEnforced with
      | none => rfl
      | some eff =>
        have hSub : (taskDocAccessibleForAgent ps.acp hostingNodeId t0 agentDid taskDocRes taskDocId &&
            taskSpecAllowedForSurface ps.acp hostingNodeId eff taskDocRes taskDocId expectedRevision task) = false := by
          simpa [hT, hEff] using hOne
        dsimp only
        rw [Bool.and_assoc, Bool.and_assoc]
        simp [hSub]
  · unfold decideTaskLaunch
    rw [hStored]
    cases hT : docParentTenant ps.acp "tenant_agents" agentDocId with
    | none => rfl
    | some t0 =>
      cases hEff : effectiveToolSurface ps cat hostingNodeId agentDocId agentDid tenantCatalogEnforced with
      | none => rfl
      | some eff => simpa [hT, hEff] using hOne

/-- **Theorem (`tenant_authored_command_or_hook_task_refused_even_for_admin_engineer`):**
Even when presented to a bash-capable `AdminEngineer` with `eff.hostBash = true`,
ANY `Task` document that is NOT node-tier `"command_task_runs"`, whose physical
author lacks `nodes#update`, OR whose `expectedRevision` doesn't match is REFUSED! -/
theorem tenant_authored_command_or_hook_task_refused_even_for_admin_engineer
    (ps : AgentProvenanceState) (cat : TrustedCatalog) (hostingNodeId : String)
    (agentDocId : String) (agentDid : DID) (tenantCatalogEnforced : Bool)
    (taskDocRes taskDocId expectedRevision : String) (task : TaskSpec)
    (hStored : ps.taskDocOf taskDocRes taskDocId = some task)
    (hHostExec : task.hasCommand = true ∨ task.hasHooks = true)
    (hBad : taskDocRes ≠ "command_task_runs" ∨
      allowed 6 ps.acp task.taskAuthor "nodes" hostingNodeId "update" = false ∨
      task.taskRevision ≠ expectedRevision) :
    decideTaskLaunch ps cat hostingNodeId agentDocId agentDid
      tenantCatalogEnforced taskDocRes taskDocId expectedRevision = false := by
  have hOr : (task.hasCommand || task.hasHooks) = true := by
    rcases hHostExec with h | h <;> simp [h]
  unfold decideTaskLaunch
  rw [hStored]
  cases docParentTenant ps.acp "tenant_agents" agentDocId with
  | none => rfl
  | some t =>
    cases effectiveToolSurface ps cat hostingNodeId agentDocId agentDid tenantCatalogEnforced with
    | none => rfl
    | some eff =>
      rcases hBad with hNotRes | hNotAuth | hBadRev
      · have hF : (taskDocRes == "command_task_runs") = false := beq_false_of_ne hNotRes
        simp [taskSpecAllowedForSurface, hOr, hF]
      · simp [taskSpecAllowedForSurface, hOr, hNotAuth]
      · have hF : (task.taskRevision == expectedRevision) = false := beq_false_of_ne hBadRev
        simp [taskSpecAllowedForSurface, hF]

/-! ## Normal & One-Off Plugin Invocation Gate (Exact Non-Empty Pinned Digest + Trusted Manifest!) -/

structure PluginInvocation where
  pluginId : String
  digest : Option String
  isOneOffRun : Bool
  deriving DecidableEq, Repr

/-- Plugin execution gate covering BOTH normal tool calls AND one-off `for_run`
invocations using ONLY `TrustedCatalog` manifests and physically bound
`effectiveToolSurface`! -/
def decidePluginInvocation (ps : AgentProvenanceState) (cat : TrustedCatalog)
    (hostingNodeId : String) (agentDocId : String) (agentDid : DID)
    (tenantCatalogEnforced : Bool) (req : PluginInvocation) : Bool :=
  match req.digest, docParentTenant ps.acp "tenant_agents" agentDocId,
      ps.selectedToolsOf agentDocId,
      effectiveToolSurface ps cat hostingNodeId agentDocId agentDid tenantCatalogEnforced with
  | some d, some t, some (toolsDocRes, toolsDocId), some eff =>
      if !isValidDigest d then false
      else
        let nodeOwnedTools :=
          toolsDocRes == "tool_service_registries" &&
          docParentIsNode ps.acp toolsDocRes toolsDocId hostingNodeId
        let isAdminSurface :=
          isAdminProvisionedAgent ps agentDocId &&
          isPinnedHostingNodeAdmin ps.acp hostingNodeId t agentDid &&
          nodeOwnedTools
        if isAdminSurface then
          eff.enableUnapprovedPlugins || (cat.pluginManifest req.pluginId d).isSome
        else
          eff.pluginSelections.any fun sel =>
            sel.pluginId == req.pluginId &&
            sel.pinnedDigest == some d &&
            pluginSelectionAllowedForTenant cat t sel
  | _, _, _, _ => false

theorem unpinned_or_empty_digest_plugin_invocation_always_refused
    (ps : AgentProvenanceState) (cat : TrustedCatalog) (hostingNodeId : String)
    (agentDocId : String) (agentDid : DID) (tenantCatalogEnforced : Bool)
    (req : PluginInvocation)
    (hBadDigest : req.digest = none ∨ req.digest = some "") :
    decidePluginInvocation ps cat hostingNodeId agentDocId agentDid
      tenantCatalogEnforced req = false := by
  rcases hBadDigest with hEq | hEq
  · unfold decidePluginInvocation
    cases docParentTenant ps.acp "tenant_agents" agentDocId <;>
      cases ps.selectedToolsOf agentDocId <;>
      cases effectiveToolSurface ps cat hostingNodeId agentDocId agentDid tenantCatalogEnforced <;>
      simp [hEq]
  · have hDig : isValidDigest "" = false := by decide
    unfold decidePluginInvocation
    cases docParentTenant ps.acp "tenant_agents" agentDocId <;>
      cases ps.selectedToolsOf agentDocId <;>
      cases effectiveToolSurface ps cat hostingNodeId agentDocId agentDid tenantCatalogEnforced <;>
      simp [hEq, hDig]

/-! ## Native DefraDB Permission Projection Derived From `Identity.Configuration` -/

/-- Exact projection of `ToolsProfile` to `ToolPolicy.Surface` used SOLELY as
input to `Identity.Configuration.toolOperationSources` (DefraDB native NAC
permission projection, which never inspects `file` or `bash`; host bash
execution is gated strictly by `eff.hostBash`!). -/
def toToolPolicySurface (eff : ToolsProfile) : ToolPolicy.Surface :=
  { file := if eff.hostFiles then .readWrite else .off
  , bash :=
      { mode := if eff.hostBash then .unrestricted else .readOnly
      , network := .disabled
      , forbidden := ∅
      , allowed := .none
      , readOnly := .none
      , sandbox := !eff.hostBash }
  , goalTools := eff.enableGoalTools
  , goalCreate := eff.enableGoalCreation
  , defraQuery := eff.enableUnrestrictedDatastore || !eff.datastoreSurfaceIds.isEmpty
  , selfConfig := !eff.selfConfigCategories.isEmpty
  , schemaManagement := eff.schemaScope == .nodeWide
  , p2pRead := eff.enableP2pTool
  , p2pMutate := eff.enableP2pMutations
  , sessionHistory := eff.enableSessionHistoryTool
  , memory := eff.enableMemoryTool
  , contextBudget := false
  , sessionMessages := eff.agentsEnabled
  , skills := true
  , lsp := eff.hostLsp
  , cliTools := .none
  , mcpServices := .none
  , defraCollections := .none
  , selfConfigCategories :=
      if eff.selfConfigCategories.isEmpty then .none
      else .only eff.selfConfigCategories.toFinset (fun _ => ())
  , agentTargets := .none
  , backgroundTools := .none
  , writeTools :=
      if eff.enableUnrestrictedDatastore || !eff.datastoreSurfaceIds.isEmpty then .all else .none
  , deleteTools :=
      if eff.hasDeleteSurface then .all else .none
  , queryTools :=
      if eff.enableUnrestrictedDatastore || !eff.datastoreSurfaceIds.isEmpty then .all else .none
  , pluginTools := .none }

/-- Native tool-derived permissions computed directly by the canonical owner
`Identity.Configuration.toolOperationSources`! -/
def nativePermissionsForSurface (eff : ToolsProfile) : List String :=
  (Identity.Configuration.toolOperationSources
    (toToolPolicySurface eff) eff.enablePackInstall).map Prod.snd

theorem query_only_datastore_surface_does_not_grant_delete_document
    (eff : ToolsProfile)
    (hNoDelete : eff.hasDeleteSurface = false)
    (hNoGoalCreate : eff.enableGoalCreation = false)
    (hNoSelfConfig : eff.selfConfigCategories = [])
    (hNoPack : eff.enablePackInstall = false)
    (hNoP2p : eff.enableP2pMutations = false) :
    "delete-document" ∉ nativePermissionsForSurface eff := by
  simp [nativePermissionsForSurface, Identity.Configuration.toolOperationSources,
    toToolPolicySurface, Identity.Configuration.datastoreScopeEnabled,
    Identity.Configuration.selfConfigScopeEnabled, Identity.Configuration.selfConfigCategoryEnabled,
    Identity.Configuration.schemaToolPermissions,
    hNoDelete, hNoGoalCreate, hNoSelfConfig, hNoPack, hNoP2p]

structure ProjectionDelta where
  granted : List String
  revoked : List String
  deriving DecidableEq, Repr

private def dedupStrings : List String → List String
  | [] => []
  | x :: xs => if xs.contains x then dedupStrings xs else x :: dedupStrings xs

private theorem mem_of_mem_dedupStrings {xs : List String} {p : String}
    (h : p ∈ dedupStrings xs) : p ∈ xs := by
  induction xs with
  | nil => simp [dedupStrings] at h
  | cons x xs ih =>
    dsimp only [dedupStrings] at h
    split at h
    · exact List.mem_cons_of_mem x (ih h)
    · rcases List.mem_cons.mp h with rfl | hTail
      · exact List.mem_cons_self _ _
      · exact List.mem_cons_of_mem x (ih hTail)

/-- **Second Consumer (`projectNativeToolPermissions`):**
Computes native NAC permission projection directly from
`Identity.Configuration.toolOperationSources` on `effectiveToolSurface`
(never raw unclamped `Tools`), revoking stale elevated tool-projected
permissions while NEVER revoking `NodeProvisioning.requiredPermissions`
baseline permissions (which live on the separate agent-baseline source!). -/
def projectNativeToolPermissions (ps : AgentProvenanceState) (cat : TrustedCatalog)
    (hostingNodeId : String) (agentDocId : String) (agentDid : DID)
    (tenantCatalogEnforced : Bool) (previouslyProjected : List String) : ProjectionDelta :=
  match effectiveToolSurface ps cat hostingNodeId agentDocId agentDid tenantCatalogEnforced with
  | none =>
      { granted := []
        revoked := previouslyProjected.filter (!Identity.NodeProvisioning.requiredPermissions.contains ·) }
  | some eff =>
      let wanted := dedupStrings (nativePermissionsForSurface eff)
      { granted := wanted
        revoked := previouslyProjected.filter fun p =>
          !wanted.contains p && !Identity.NodeProvisioning.requiredPermissions.contains p }

/-- **Theorem (`tenant_projection_matches_configuration_owner_and_grants_no_schema_change`):**
For ANY tenant-bounded agent, `projectNativeToolPermissions` (delegating
directly to `Identity.Configuration.toolOperationSources` on the clamped
physically bound surface):
1. NEVER grants ANY `schemaChangePermissions` (`patch-collection`,
   `truncate-collection`, `set-migration`, `add-view`),
2. NEVER grants `bypass-dac`, AND
3. REVOKES every stale non-baseline elevated permission (`patch-collection`,
   `truncate-collection`, `set-migration`, `add-view`) in `previouslyProjected`! -/
theorem tenant_projection_matches_configuration_owner_and_grants_no_schema_change
    (ps : AgentProvenanceState) (cat : TrustedCatalog) (hostingNodeId : String)
    (agentDocId : String) (agentDid : DID)
    (tenantCatalogEnforced : Bool) (previouslyProjected : List String)
    (hTenantBounded : allowed 6 ps.acp agentDid "nodes" hostingNodeId "update" = false ∨
      isAdminProvisionedAgent ps agentDocId = false) :
    let delta := projectNativeToolPermissions ps cat hostingNodeId agentDocId agentDid
      tenantCatalogEnforced previouslyProjected
    (∀ p ∈ Identity.GrantSets.schemaChangePermissions, p ∉ delta.granted) ∧
    "bypass-dac" ∉ delta.granted ∧
    (∀ p ∈ previouslyProjected, p ∉ delta.granted →
      p ∉ Identity.NodeProvisioning.requiredPermissions → p ∈ delta.revoked) := by
  dsimp only [projectNativeToolPermissions]
  cases hEff : effectiveToolSurface ps cat hostingNodeId agentDocId agentDid
      tenantCatalogEnforced with
  | none =>
    simp only [List.not_mem_nil, not_false_eq_true, implies_true, true_and]
    intro p hp _ hNotBase
    rw [List.mem_filter]
    refine ⟨hp, ?_⟩
    simp only [Bool.not_eq_true', Bool.eq_false_iff]
    intro hCont
    exact hNotBase (List.contains_iff_mem.mp hCont)
  | some eff =>
    simp only
    have ⟨t, _, hCeil⟩ := effective_tool_surface_clamped_when_non_admin_or_tenant_provenance
      ps cat hostingNodeId agentDocId agentDid hTenantBounded
      tenantCatalogEnforced eff hEff
    have hSc : (if tenantCatalogEnforced then eff.schemaScope != .nodeWide
                else eff.schemaScope == .none) = true := by
      simp only [tenantToolCeiling, Bool.and_eq_true] at hCeil
      tauto
    have hNotNodeWide : (eff.schemaScope == .nodeWide) = false := by
      cases tenantCatalogEnforced
      · simp only [Bool.false_eq_true, ↓reduceIte, beq_iff_eq] at hSc
        rw [hSc]; rfl
      · simp only [↓reduceIte, bne_iff_ne] at hSc
        exact beq_false_of_ne hSc
    have hNoSchema : (toToolPolicySurface eff).schemaManagement = false := by
      simp [toToolPolicySurface, hNotNodeWide]
    have hInAllowed : ∀ p ∈ nativePermissionsForSurface eff,
        p ∈ ["get-collection", "read-document", "update-document",
             "add-dac-relation", "delete-dac-relation", "delete-document"] := by
      intro p hp
      simp only [nativePermissionsForSurface, List.mem_map,
        Identity.Configuration.toolOperationSources, hNoSchema, Bool.false_eq_true,
        ↓reduceIte, List.nil_append] at hp
      rcases hp with ⟨⟨_, q⟩, hQMem, rfl⟩
      simp only [List.mem_append, List.mem_flatMap] at hQMem
      have hEmit : ∀ {pur : String} {en : Bool} {ps : List String} {a b : String},
          (a, b) ∈ (if en then ps.map (fun x => (pur, x)) else []) → b ∈ ps := by
        intro pur en ps a b h
        cases en
        · simp at h
        · simp only [↓reduceIte, List.mem_map, Prod.mk.injEq] at h
          rcases h with ⟨x, hx, _, rfl⟩
          exact hx
      rcases hQMem with (((((((((h | h) | h) | h) | h) | h) | h) | h) | h) | h)
      · have := hEmit h; simp only [List.mem_cons, List.not_mem_nil, or_false] at this ⊢; tauto
      · have := hEmit h; simp only [List.mem_cons, List.not_mem_nil, or_false] at this ⊢; tauto
      · have := hEmit h; simp only [List.mem_cons, List.not_mem_nil, or_false] at this ⊢; tauto
      · have := hEmit h; simp only [List.mem_cons, List.not_mem_nil, or_false] at this ⊢; tauto
      · have := hEmit h; simp only [List.mem_cons, List.not_mem_nil, or_false] at this ⊢; tauto
      · have := hEmit h; simp only [List.mem_cons, List.not_mem_nil, or_false] at this ⊢; tauto
      · rcases h with ⟨⟨_, _⟩, _, hSub⟩; have := hEmit hSub; simp only [List.mem_cons, List.not_mem_nil, or_false] at this ⊢; tauto
      · rcases h with ⟨⟨_, _⟩, _, hSub⟩; have := hEmit hSub; simp only [List.mem_cons, List.not_mem_nil, or_false] at this ⊢; tauto
      · have := hEmit h; simp only [List.mem_cons, List.not_mem_nil, or_false] at this ⊢; tauto
      · have := hEmit h; simp only [List.mem_cons, List.not_mem_nil, or_false] at this ⊢; tauto
    refine ⟨?_, ?_, ?_⟩
    · intro p hp hIn
      have hMem : p ∈ nativePermissionsForSurface eff := mem_of_mem_dedupStrings hIn
      have hSix := hInAllowed p hMem
      have hDisj :
          ∀ q ∈ Identity.GrantSets.schemaChangePermissions,
            q ∉ ["get-collection", "read-document", "update-document",
                 "add-dac-relation", "delete-dac-relation", "delete-document"] := by
        decide
      exact hDisj p hp hSix
    · intro hIn
      have hSix := hInAllowed "bypass-dac" (mem_of_mem_dedupStrings hIn)
      simp at hSix
    · intro p hp hNotIn hNotBase
      rw [List.mem_filter]
      refine ⟨hp, ?_⟩
      simp only [Bool.and_eq_true, Bool.not_eq_true', Bool.eq_false_iff]
      constructor
      · intro hCont; exact hNotIn (List.contains_iff_mem.mp hCont)
      · intro hCont; exact hNotBase (List.contains_iff_mem.mp hCont)

/-! ## ACP-Pinned `ToolsSave` & `Tools` Binding (With `actorTenantActive`!) -/

inductive ToolsTarget where
  | selfTools (toolsDocId : String)
  | specialistTools (agentId : String) (toolsDocId : String)
  deriving DecidableEq, Repr

def ToolsTarget.docId : ToolsTarget → String
  | .selfTools id => id
  | .specialistTools _ id => id

inductive TenantSaveOutcome where
  | saved (merged : ToolsProfile)
  | refusedUnauthorized
  | refusedUnboundTenant
  | refusedTenantSuspended
  | refusedBase (reason : SelfConfig.ToolsSave.Outcome)
  | refusedExceedsTenantCeiling
  deriving DecidableEq, Repr

/-- Multi-tenant `ToolsSave` admission pinned to `hostingNodeId`, enforcing
BOTH `actorTenantActive` (initiating tenant active!) AND `tenantActive` on the
target document's tenant, AND `tenantToolCeiling` with authenticated `TrustedCatalog`!

Precedence: for a non-node-admin actor, `tenantToolCeiling` is checked before
`baseOutcome` so a tenant actor requesting a capability hard-forbidden by the
ceiling (such as `enable_pack_install` or `host.bash`) always receives
`refusedExceedsTenantCeiling` instead of a misleading `refusedGrantNotHeld`
asking the operator to grant it. Tenant-permitted operator grants (such as
`policy`) pass the ceiling check and defer to `baseOutcome`. -/
def decideTenantToolsSave (s : State) (cat : TrustedCatalog) (hostingNodeId : String)
    (actor : DID) (actingTenant : Option TenantId) (target : ToolsTarget)
    (tenantCatalogEnforced : Bool)
    (stored : ToolsProfile) (patch : ToolsPatch)
    (baseOutcome : SelfConfig.ToolsSave.Outcome) : TenantSaveOutcome :=
  if !actorTenantActive s hostingNodeId actor actingTenant then
    .refusedTenantSuspended
  else if !allowed 6 s actor "tenant_configuration" target.docId "update" then
    .refusedUnauthorized
  else
    match docParentTenant s "tenant_configuration" target.docId with
    | none => .refusedUnboundTenant
    | some t =>
        if tenantNodeId s t != some hostingNodeId then
          .refusedUnboundTenant
        else if !tenantActive s hostingNodeId t then
          .refusedTenantSuspended
        else
          let merged := applyPatch stored patch
          if !isPinnedHostingNodeAdmin s hostingNodeId t actor &&
              !tenantToolCeiling s cat t tenantCatalogEnforced merged then
            .refusedExceedsTenantCeiling
          else
            match baseOutcome with
            | .saved => .saved merged
            | other => .refusedBase other

/-- State-grounded Tools-document binding check: reads `selectedTools` directly
from `ps.toolsDocOf "tenant_configuration" toolsDocId` (never caller-supplied!)
and verifies same-tenant, active-tenant, pinned hosting node, and tenant ceiling! -/
def decideTenantToolsBinding (ps : AgentProvenanceState) (cat : TrustedCatalog)
    (hostingNodeId : String) (actor : DID) (actingTenant : Option TenantId)
    (targetAgentDocId toolsDocId : String) (tenantCatalogEnforced : Bool) : Bool :=
  let s := ps.acp
  actorTenantActive s hostingNodeId actor actingTenant &&
  allowed 6 s actor "tenant_agents" targetAgentDocId "update" &&
  allowed 6 s actor "tenant_configuration" toolsDocId "read" &&
    match ps.toolsDocOf "tenant_configuration" toolsDocId,
          docParentTenant s "tenant_agents" targetAgentDocId,
          docParentTenant s "tenant_configuration" toolsDocId with
    | some selectedTools, some tAg, some tTools =>
        (tAg == tTools) &&
        (tenantNodeId s tAg == some hostingNodeId) &&
        tenantActive s hostingNodeId tAg &&
        (isPinnedHostingNodeAdmin s hostingNodeId tAg actor ||
          tenantToolCeiling s cat tAg tenantCatalogEnforced selectedTools)
    | _, _, _ => false

theorem tenant_engineer_cannot_self_escalate
    (s : State) (cat : TrustedCatalog) (hostingNodeId : String) (actor : DID)
    (actingTenant : Option TenantId)
    (hNoNodeAdmin : allowed 6 s actor "nodes" hostingNodeId "update" = false)
    (target : ToolsTarget) (tenantCatalogEnforced : Bool)
    (stored : ToolsProfile) (patch : ToolsPatch)
    (baseOutcome : SelfConfig.ToolsSave.Outcome) (merged : ToolsProfile)
    (hSaved : decideTenantToolsSave s cat hostingNodeId actor actingTenant target
      tenantCatalogEnforced stored patch baseOutcome = .saved merged) :
    ∃ t, docParentTenant s "tenant_configuration" target.docId = some t ∧
      tenantToolCeiling s cat t tenantCatalogEnforced merged = true := by
  unfold decideTenantToolsSave at hSaved
  split at hSaved
  · cases hSaved
  · split at hSaved
    · cases hSaved
    · cases hT : docParentTenant s "tenant_configuration" target.docId with
      | none => simp [hT] at hSaved
      | some t =>
        simp only [hT] at hSaved
        split at hSaved
        · cases hSaved
        · split at hSaved
          · cases hSaved
          · simp only [isPinnedHostingNodeAdmin, hNoNodeAdmin, Bool.and_false,
              Bool.not_false, Bool.true_and] at hSaved
            split at hSaved
            · cases hSaved
            · rename_i hNotFail
              cases baseOutcome with
              | saved =>
                have hEq : applyPatch stored patch = merged := by injection hSaved
                rw [← hEq]
                refine ⟨t, rfl, ?_⟩
                cases hC : tenantToolCeiling s cat t tenantCatalogEnforced (applyPatch stored patch) with
                | true => rfl
                | false => simp [hC] at hNotFail
              | refusedShared | refusedGrantNotHeld | refusedDropsSettings
              | refusedPluginNotInstalled | refusedLosesOwnControl =>
                cases hSaved

theorem tenant_ceiling_precedes_base_refusal
    (s : State) (cat : TrustedCatalog) (hostingNodeId : String) (actor : DID)
    (actingTenant : Option TenantId) (target : ToolsTarget) (t : TenantId)
    (tenantCatalogEnforced : Bool) (stored : ToolsProfile) (patch : ToolsPatch)
    (baseOutcome : SelfConfig.ToolsSave.Outcome)
    (hActorActive : actorTenantActive s hostingNodeId actor actingTenant = true)
    (hAllowed : allowed 6 s actor "tenant_configuration" target.docId "update" = true)
    (hParent : docParentTenant s "tenant_configuration" target.docId = some t)
    (hNode : tenantNodeId s t = some hostingNodeId)
    (hActive : tenantActive s hostingNodeId t = true)
    (hNotAdmin : isPinnedHostingNodeAdmin s hostingNodeId t actor = false)
    (hExceeds : tenantToolCeiling s cat t tenantCatalogEnforced (applyPatch stored patch) = false) :
    decideTenantToolsSave s cat hostingNodeId actor actingTenant target
      tenantCatalogEnforced stored patch baseOutcome = .refusedExceedsTenantCeiling := by
  simp [decideTenantToolsSave, hActorActive, hAllowed, hParent, hNode, hActive, hNotAdmin, hExceeds]

/-- End-to-end hardened witness covering ALL Codex & Opus tool-ceiling findings:
1. Self-declared plugin/datastore claims are ignored: unapproved or empty-digest
   (`some ""`) plugins and host-effect plugins in `TrustedCatalog` are REFUSED!
2. Creation-time provenance recorded via `createAgentWithProvenance` survives
   `promoteActorToNodeAdmin` (zero retroactive unclamping!) AND deleting +
   recreating an admin agent ID by a tenant User never inherits admin provenance!
3. Even for an admin-provisioned agent with `nodes#update`, a tenant-writable
   `tenant_configuration` Tools doc is STILL clamped, AND a tenant-authored
   `Task.command`/`Task.hooks` is STILL REFUSED at launch!
4. `projectNativeToolPermissions` delegates to `Configuration.toolOperationSources`,
   never grants `schemaChangePermissions`, revokes stale `patch-collection`,
   and preserves baseline `read-document`! -/
theorem two_tenant_tools_ceiling_and_fake_node_witness :
    let s := Identity.Tenant.twoTenantWitness
    let cat : TrustedCatalog :=
      { pluginManifest := fun pid dig =>
          if pid == "calc" && dig == "sha256:abc" then some ⟨false, false⟩
          else if pid == "evil-host" && dig == "sha256:evil" then some ⟨true, false⟩
          else none
        tenantApprovedPlugin := fun t pid dig =>
          t == "tenant-a" && pid == "calc" && dig == "sha256:abc"
        surfaceTouchesProtected := fun sid => sid == "protected-surf" }
    let pureDbTools := { tenantEngineerTools false with
      pluginSelections := [⟨"calc", some "sha256:abc"⟩] }
    let evilTools := { pureDbTools with
      pluginSelections := [⟨"evil-host", some "sha256:evil"⟩] }
    let emptyDigestTask : TaskSpec := ⟨"tenant_configuration", "tools-a", "eng-a", "rev-1", false, false, true, some ""⟩
    let validWasmTask : TaskSpec := ⟨"tenant_configuration", "tools-a", "eng-a", "rev-1", false, false, true, some "sha256:w1"⟩
    let tenantHookTask : TaskSpec := ⟨"tenant_configuration", "tools-a", "eng-a", "rev-1", false, true, false, none⟩
    let spoofedCmdTask : TaskSpec := ⟨"command_task_runs", "cmd-1", "node-admin", "rev-1", true, false, false, none⟩
    let validCmdTask : TaskSpec := ⟨"command_task_runs", "cmd-1", "op", "rev-1", true, false, false, none⟩
    let ps0 : AgentProvenanceState :=
      { acp := s
        incarnationOf := fun id => if id == "eng-a" then some 0 else none
        nextIncarnation := 1
        provisionedAsNodeAdmin := fun _ => false
        selectedToolsOf := fun id => if id == "eng-a" then some ("tenant_configuration", "tools-a") else none
        toolsDocOf := fun res id =>
          if res == "tenant_configuration" && id == "tools-a" then some pureDbTools else none
        taskDocOf := fun res id =>
          if res == "tenant_configuration" && id == "tools-a" then some validWasmTask else none }
    let psEvil : AgentProvenanceState :=
      { ps0 with
        toolsDocOf := fun res id =>
          if res == "tenant_configuration" && id == "tools-a" then some evilTools else none }
    let psEmptyWasm : AgentProvenanceState :=
      { ps0 with
        taskDocOf := fun res id =>
          if res == "tenant_configuration" && id == "tools-a" then some emptyDigestTask else none }
    let psPromoted := promoteActorToNodeAdmin (promoteActorToNodeAdmin ps0 "node-1" "op" "user-a") "node-1" "op" "eng-a"
    let psPromotedAdminTools : AgentProvenanceState :=
      { psPromoted with
        toolsDocOf := fun res id =>
          if res == "tenant_configuration" && id == "tools-a" then some adminEngineerTools else none }
    -- Admin-provisioned agent with a REAL node-tier tool_service_registries & command_task_runs owned by "op"!
    let acpWithNodeDocs : State :=
      { s with
        objects :=
          ⟨"command_task_runs", "cmd-1", "op"⟩ ::
          ⟨"tool_service_registries", "admin-tools", "op"⟩ :: s.objects
        relations :=
          ⟨"command_task_runs", "cmd-1", "parent", .object "nodes" "node-1"⟩ ::
          ⟨"tool_service_registries", "admin-tools", "parent", .object "nodes" "node-1"⟩ ::
          ⟨"nodes", "node-1", "administrator", .actor "eng-a"⟩ :: s.relations }
    let psAdminOnTenantTools : AgentProvenanceState :=
      { acp := acpWithNodeDocs
        incarnationOf := fun id => if id == "eng-a" then some 0 else none
        nextIncarnation := 1
        provisionedAsNodeAdmin := fun inc => inc == 0
        selectedToolsOf := fun id => if id == "eng-a" then some ("tenant_configuration", "tools-a") else none
        toolsDocOf := fun res id =>
          if res == "tenant_configuration" && id == "tools-a" then some adminEngineerTools else none
        taskDocOf := fun _ _ => none }
    let psAdminOnNodeTools : AgentProvenanceState :=
      { psAdminOnTenantTools with
        selectedToolsOf := fun id => if id == "eng-a" then some ("tool_service_registries", "admin-tools") else none
        toolsDocOf := fun res id =>
          if res == "tool_service_registries" && id == "admin-tools" then some adminEngineerTools else none
        taskDocOf := fun res id =>
          if res == "tenant_configuration" && id == "tools-a" then some tenantHookTask
          else if res == "command_task_runs" && id == "cmd-1" then some spoofedCmdTask
          else none }
    let psAdminValidCmd : AgentProvenanceState :=
      { psAdminOnNodeTools with
        taskDocOf := fun res id =>
          if res == "command_task_runs" && id == "cmd-1" then some validCmdTask else none }
    -- Actual delete & recreate of an admin-provisioned agent by tenant User "user-a" (Opus M4!):
    let psCleanAg : AgentProvenanceState :=
      { psAdminOnNodeTools with
        acp := admittedCreate "node-1"
          (Identity.Tenant.admittedGrant "node-1" 6 acpWithNodeDocs "user-a"
            ⟨"tenants", "tenant-a", "administrator", .actor "op"⟩)
          "op" "tenant_agents" "adm-temp" "tenants" "tenant-a"
        incarnationOf := fun id => if id == "adm-temp" then some 5 else none
        nextIncarnation := 6
        provisionedAsNodeAdmin := fun inc => inc == 5 }
    let psDeleted := deleteAgentWithProvenance psCleanAg "node-1" "user-a" "adm-temp"
    let psRecreatedByTenant := createAgentWithProvenance psDeleted "node-1" "user-a" "adm-temp" "tenant-a"
    let psCrossTools : AgentProvenanceState :=
      { ps0 with
        selectedToolsOf := fun id => if id == "eng-a" then some ("tenant_configuration", "tools-b") else none
        toolsDocOf := fun res id =>
          if res == "tenant_configuration" && id == "tools-b" then some pureDbTools else none }
    let psCrossTask : AgentProvenanceState :=
      { ps0 with
        taskDocOf := fun res id =>
          if res == "tenant_configuration" && id == "tools-b" then
            some ⟨"tenant_configuration", "tools-b", "eng-b", "rev-1", false, false, true, some "sha256:w1"⟩
          else none }
    let delta := projectNativeToolPermissions psPromotedAdminTools cat "node-1" "eng-a" "eng-a"
      false ["patch-collection", "read-document", "delete-document"]
    -- Cross-tenant Tools and cross-tenant Task documents refused (Codex H6)!
    effectiveToolSurface psCrossTools cat "node-1" "eng-a" "eng-a" false = none ∧
    decideTaskLaunch psCrossTask cat "node-1" "eng-a" "eng-a" false "tenant_configuration" "tools-b" "rev-1" = false ∧
    -- Unapproved, empty-digest, and host-effect plugins refused!
    decidePluginInvocation ps0 cat "node-1" "eng-a" "eng-a" false ⟨"calc", some "", true⟩ = false ∧
    decidePluginInvocation ps0 cat "node-1" "eng-a" "eng-a" false ⟨"calc", none, true⟩ = false ∧
    decidePluginInvocation psEvil cat "node-1" "eng-a" "eng-a" false ⟨"evil-host", some "sha256:evil", false⟩ = false ∧
    decidePluginInvocation ps0 cat "node-1" "eng-a" "eng-a" false ⟨"calc", some "sha256:abc", true⟩ = true ∧
    -- Empty WASM digest & wrong revision refused; valid pinned WASM digest allowed!
    decideTaskLaunch psEmptyWasm cat "node-1" "eng-a" "eng-a" false "tenant_configuration" "tools-a" "rev-1" = false ∧
    decideTaskLaunch ps0 cat "node-1" "eng-a" "eng-a" false "tenant_configuration" "tools-a" "wrong-rev" = false ∧
    decideTaskLaunch ps0 cat "node-1" "eng-a" "eng-a" false "tenant_configuration" "tools-a" "rev-1" = true ∧
    -- Promoting creator & agent never retroactively unclamps!
    isAdminProvisionedAgent psPromoted "eng-a" = false ∧
    effectiveToolSurface psPromotedAdminTools cat "node-1" "eng-a" "eng-a" false =
      some (clampToTenantCeiling psPromotedAdminTools.acp cat "tenant-a" false adminEngineerTools) ∧
    -- Delete + recreate of admin agent ID by tenant User NEVER inherits prior admin provenance!
    isAdminProvisionedAgent psCleanAg "adm-temp" = true ∧
    isAdminProvisionedAgent psDeleted "adm-temp" = false ∧
    isAdminProvisionedAgent psRecreatedByTenant "adm-temp" = false ∧
    -- Even admin-provisioned agent is clamped on tenant-writable Tools doc!
    effectiveToolSurface psAdminOnTenantTools cat "node-1" "eng-a" "eng-a" false =
      some (clampToTenantCeiling psAdminOnTenantTools.acp cat "tenant-a" false adminEngineerTools) ∧
    -- Tenant-authored hook Task AND spoofed-author command_task_runs BOTH refused; genuine op-owned command task allowed!
    decideTaskLaunch psAdminOnNodeTools cat "node-1" "eng-a" "eng-a" false "tenant_configuration" "tools-a" "rev-1" = false ∧
    decideTaskLaunch psAdminOnNodeTools cat "node-1" "eng-a" "eng-a" false "command_task_runs" "cmd-1" "rev-1" = false ∧
    decideTaskLaunch psAdminValidCmd cat "node-1" "eng-a" "eng-a" false "command_task_runs" "cmd-1" "rev-1" = true ∧
    -- Native projection from Configuration.toolOperationSources revokes patch-collection & preserves baseline read-document!
    !("patch-collection" ∈ delta.granted) ∧
    ("patch-collection" ∈ delta.revoked) ∧
    !("read-document" ∈ delta.revoked) := by
  decide

end SelfConfig.TenantToolsCeiling

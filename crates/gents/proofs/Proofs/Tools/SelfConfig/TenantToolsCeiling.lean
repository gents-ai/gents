import Proofs.Store.Identity.Tenant
import Proofs.Store.Identity.TenantEnrollment
import Proofs.Tools.SelfConfig.Types
import Proofs.Tools.SelfConfig.ToolsSave

/-!
# `TenantEngineer` Tool Policy Ceiling, Runtime Consumption Clamp & Pinned-Node Authority

Enforces the `AdminEngineer` (`sudo`) vs `TenantEngineer` (pure-DB builder)
capability boundary at THREE defense-in-depth points — all deriving the
governing `(tenantId, hostingNodeId)` directly from verified ACP `parent`
links in `Identity.Tenant.tenantPolicy` (never trusting a caller-supplied
`nodeId` or `AuthorRole`!):

1. **Runtime Consumption Clamp (`effectiveToolSurface`, closes direct-DefraDB
   bypass!):**
   Even if a malicious tenant User bypasses `ToolsSave` and writes
   `hostBash = true` directly to DefraDB via `update-document`, the runtime's
   `effectiveToolSurface` derives the agent's governing `(tenantId, nodeId)`
   from ACP and checks `allowed 6 s agentDid "nodes" hostingNodeId "update"`
   against the **pinned runtime `hostingNodeId`**! Unless the agent holds
   `nodes#update` on the pinned hosting node AND the agent's tenant is parented
   to that same `hostingNodeId`, `effectiveToolSurface` clamps the stored
   `ToolsProfile` through `clampToTenantCeiling` — mathematically guaranteeing
   `tenantToolCeiling tenantCatalogEnforced (effectiveToolSurface ...) = true`
   for **EVERY** possible stored `ToolsProfile`!
2. **ACP-Pinned `ToolsSave` (`decideTenantToolsSave`):**
   Resolves `tenantId` from the target `tenant_configuration` document's ACP
   `parent`, verifies `tenantId`'s `parent` is the pinned `hostingNodeId`, and
   checks `allowed 6 s actor "nodes" hostingNodeId "update"` on THAT pinned
   node — so forging a fake self-owned `node-evil` NEVER elevates an actor to
   `adminEngineer`!
3. **ACP-Pinned `Tools` Binding (`decideTenantToolsBinding`):**
   Resolves the target agent's tenant and verifies the selected `toolsDocId`
   belongs to the same tenant and satisfies `tenantToolCeiling` unless the
   actor holds `nodes#update` on the pinned `hostingNodeId`!
-/

namespace SelfConfig.TenantToolsCeiling

open Identity (DID)
open Identity.Household (State)
open Identity.Tenant (TenantId ActorKind allowed tenantActive tenantNodeId admittedDelete)

inductive SchemaScope where
  | none
  | tenantScoped
  | nodeWide
  deriving DecidableEq, Repr

structure ToolsProfile where
  hostFiles : Bool
  hostBash : Bool
  hostCli : Bool
  hostLsp : Bool
  agentsEnabled : Bool
  selfTarget : Bool
  enableExternalImportTool : Bool
  enableP2pTool : Bool
  enableP2pMutations : Bool
  schemaScope : SchemaScope
  enableGoalTools : Bool
  enableGoalCreation : Bool
  enableSessionHistoryTool : Bool
  enableMemoryTool : Bool
  enableEngineerMailbox : Bool
  enableWorkflowJobs : Bool
  enableMcpServices : Bool
  enableUnrestrictedDatastore : Bool
  enableUnapprovedPlugins : Bool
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
  agentsEnabled : Option Bool := none
  selfTarget : Option Bool := none
  enableExternalImportTool : Option Bool := none
  enableP2pTool : Option Bool := none
  enableP2pMutations : Option Bool := none
  schemaScope : Option SchemaScope := none
  enableGoalTools : Option Bool := none
  enableGoalCreation : Option Bool := none
  enableSessionHistoryTool : Option Bool := none
  enableMemoryTool : Option Bool := none
  enableEngineerMailbox : Option Bool := none
  enableWorkflowJobs : Option Bool := none
  enableMcpServices : Option Bool := none
  enableUnrestrictedDatastore : Option Bool := none
  enableUnapprovedPlugins : Option Bool := none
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
  , agentsEnabled := patch.agentsEnabled.getD stored.agentsEnabled
  , selfTarget := patch.selfTarget.getD stored.selfTarget
  , enableExternalImportTool := patch.enableExternalImportTool.getD stored.enableExternalImportTool
  , enableP2pTool := patch.enableP2pTool.getD stored.enableP2pTool
  , enableP2pMutations := patch.enableP2pMutations.getD stored.enableP2pMutations
  , schemaScope := patch.schemaScope.getD stored.schemaScope
  , enableGoalTools := patch.enableGoalTools.getD stored.enableGoalTools
  , enableGoalCreation := patch.enableGoalCreation.getD stored.enableGoalCreation
  , enableSessionHistoryTool := patch.enableSessionHistoryTool.getD stored.enableSessionHistoryTool
  , enableMemoryTool := patch.enableMemoryTool.getD stored.enableMemoryTool
  , enableEngineerMailbox := patch.enableEngineerMailbox.getD stored.enableEngineerMailbox
  , enableWorkflowJobs := patch.enableWorkflowJobs.getD stored.enableWorkflowJobs
  , enableMcpServices := patch.enableMcpServices.getD stored.enableMcpServices
  , enableUnrestrictedDatastore := patch.enableUnrestrictedDatastore.getD stored.enableUnrestrictedDatastore
  , enableUnapprovedPlugins := patch.enableUnapprovedPlugins.getD stored.enableUnapprovedPlugins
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

def adminEngineerTools : ToolsProfile :=
  { hostFiles := true
  , hostBash := true
  , hostCli := true
  , hostLsp := true
  , agentsEnabled := true
  , selfTarget := true
  , enableExternalImportTool := false
  , enableP2pTool := true
  , enableP2pMutations := true
  , schemaScope := .nodeWide
  , enableGoalTools := true
  , enableGoalCreation := true
  , enableSessionHistoryTool := true
  , enableMemoryTool := true
  , enableEngineerMailbox := true
  , enableWorkflowJobs := true
  , enableMcpServices := true
  , enableUnrestrictedDatastore := true
  , enableUnapprovedPlugins := false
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
  , agentsEnabled := false
  , selfTarget := false
  , enableExternalImportTool := false
  , enableP2pTool := false
  , enableP2pMutations := false
  , schemaScope := if tenantCatalogEnforced then .tenantScoped else .none
  , enableGoalTools := true
  , enableGoalCreation := true
  , enableSessionHistoryTool := true
  , enableMemoryTool := true
  , enableEngineerMailbox := false
  , enableWorkflowJobs := false
  , enableMcpServices := false
  , enableUnrestrictedDatastore := false
  , enableUnapprovedPlugins := false
  , enableScriptPlugin := true
  , selfConfigCategories := allowedTenantSelfConfigCategories
  , enablePackInstall := false
  , enablePackAuthority := false
  , selfConfigPreview := true
  , selfConfigNoLockout := true }

def tenantToolCeiling (tenantCatalogEnforced : Bool) (p : ToolsProfile) : Bool :=
  !p.hostFiles &&
  !p.hostBash &&
  !p.hostCli &&
  !p.hostLsp &&
  !p.agentsEnabled &&
  !p.selfTarget &&
  !p.enableExternalImportTool &&
  !p.enableP2pTool &&
  !p.enableP2pMutations &&
  (if tenantCatalogEnforced then p.schemaScope != .nodeWide else p.schemaScope == .none) &&
  !p.enableEngineerMailbox &&
  !p.enableWorkflowJobs &&
  !p.enableMcpServices &&
  !p.enableUnrestrictedDatastore &&
  !p.enableUnapprovedPlugins &&
  !p.enablePackInstall &&
  !p.enablePackAuthority &&
  p.selfConfigCategories.all (fun c => allowedTenantSelfConfigCategories.contains c)

/-- Runtime consumption clamp: projects ANY stored `ToolsProfile` (even one
written directly to DefraDB bypassing `ToolsSave`!) down into the tenant
tool-policy ceiling. -/
def clampToTenantCeiling (tenantCatalogEnforced : Bool) (p : ToolsProfile) : ToolsProfile :=
  { p with
    hostFiles := false
    hostBash := false
    hostCli := false
    hostLsp := false
    agentsEnabled := false
    selfTarget := false
    enableExternalImportTool := false
    enableP2pTool := false
    enableP2pMutations := false
    schemaScope :=
      if tenantCatalogEnforced then
        match p.schemaScope with | .nodeWide => .tenantScoped | s => s
      else .none
    enableEngineerMailbox := false
    enableWorkflowJobs := false
    enableMcpServices := false
    enableUnrestrictedDatastore := false
    enableUnapprovedPlugins := false
    enablePackInstall := false
    enablePackAuthority := false
    selfConfigCategories := p.selfConfigCategories.filter
      (fun c => allowedTenantSelfConfigCategories.contains c) }

theorem clampToTenantCeiling_always_satisfies_ceiling
    (tenantCatalogEnforced : Bool) (p : ToolsProfile) :
    tenantToolCeiling tenantCatalogEnforced (clampToTenantCeiling tenantCatalogEnforced p) = true := by
  have hCats :
      (p.selfConfigCategories.filter
        (fun c => allowedTenantSelfConfigCategories.contains c)).all
        (fun c => allowedTenantSelfConfigCategories.contains c) = true := by
    rw [List.all_eq_true]
    intro c hc
    exact (List.mem_filter.mp hc).2
  cases tenantCatalogEnforced with
  | false =>
    simp [tenantToolCeiling, clampToTenantCeiling, hCats]
  | true =>
    cases hS : p.schemaScope <;> simp [tenantToolCeiling, clampToTenantCeiling, hS, hCats]

/-! ## Governing `(tenantId, hostingNodeId)` Resolution From ACP -/

/-- Resolve the tenant owning a document `(res, id)` from its verified ACP
`parent` relationship in `s`. -/
def docParentTenant (s : State) (res id : String) : Option TenantId :=
  match s.relations.find? (fun f =>
      f.resource == res && f.id == id && f.relation == "parent" &&
      match f.subject with | .object "tenants" _ => true | _ => false) with
  | some ⟨_, _, _, .object "tenants" t⟩ => some t
  | _ => none

/-- Whether `actor` holds `nodes#update` on the exact governing Node of
tenant `t` AND that governing Node equals the runtime's pinned `hostingNodeId`.
Creating a fake attacker-owned `node-evil` never satisfies this predicate. -/
def isPinnedHostingNodeAdmin (s : State) (hostingNodeId : String)
    (t : TenantId) (actor : DID) : Bool :=
  (tenantNodeId s t == some hostingNodeId) &&
    allowed 6 s actor "nodes" hostingNodeId "update"

/-- Whether `agentDocId` itself was provisioned by a Node operator holding
`nodes#update` on `hostingNodeId` (so a tenant-owned `tenant_agents` document
created by a tenant user can NEVER obtain an unclamped `AdminEngineer` tool
surface, even if an unbound privileged DID were ever named on it!). -/
def isNodeProvisionedAdminAgent (s : State) (hostingNodeId : String)
    (agentDocId : String) : Bool :=
  s.objects.any (fun o =>
    o.resource == "tenant_agents" && o.id == agentDocId &&
    allowed 6 s o.owner "nodes" hostingNodeId "update")

/-- **Runtime Consumption Enforcement (`effectiveToolSurface`):**
When the runtime materializes an agent's tool surface from ANY stored
`ToolsProfile` (even one written directly to DefraDB by a tenant User bypassing
`ToolsSave`!), it resolves the agent's governing tenant from ACP, checks
`tenantActive s hostingNodeId t` (returning `none` for suspended or unbound
tenants), checks that `agentDid` is an authenticated `executor` of `agentDocId`
with `tenants#read` on `t`, AND requires BOTH `isNodeProvisionedAdminAgent`
(the agent document itself was created by a Node operator holding
`nodes#update` on `hostingNodeId`) AND `isPinnedHostingNodeAdmin` before
skipping `clampToTenantCeiling`! -/
def effectiveToolSurface (s : State) (hostingNodeId : String)
    (agentDocId : String) (agentDid : DID) (tenantCatalogEnforced : Bool)
    (stored : ToolsProfile) : Option ToolsProfile :=
  match docParentTenant s "tenant_agents" agentDocId with
  | some t =>
      if !tenantActive s hostingNodeId t then none
      else if !(allowed 6 s agentDid "tenant_agents" agentDocId "executor" &&
          allowed 6 s agentDid "tenants" t "read") then none
      else if isNodeProvisionedAdminAgent s hostingNodeId agentDocId &&
          isPinnedHostingNodeAdmin s hostingNodeId t agentDid then some stored
      else some (clampToTenantCeiling tenantCatalogEnforced stored)
  | none => none

/-- **Theorem (`suspended_tenant_has_no_effective_tool_surface`):**
If tenant `t` is suspended on `hostingNodeId` (or the agent has no tenant
parent), `effectiveToolSurface` returns `none` (zero runtime tool surface!). -/
theorem suspended_tenant_has_no_effective_tool_surface
    (s : State) (hostingNodeId : String) (agentDocId : String) (agentDid : DID)
    (tenantCatalogEnforced : Bool) (stored : ToolsProfile)
    (hInactive : ∀ t, docParentTenant s "tenant_agents" agentDocId = some t →
      tenantActive s hostingNodeId t = false) :
    effectiveToolSurface s hostingNodeId agentDocId agentDid tenantCatalogEnforced stored = none := by
  unfold effectiveToolSurface
  cases hT : docParentTenant s "tenant_agents" agentDocId with
  | none => rfl
  | some t =>
    simp [hInactive t hT]

/-- **Theorem (`unbound_executor_has_no_effective_tool_surface`):**
If `agentDid` is NOT an authenticated `executor` of `agentDocId` (for example,
passing a node-admin DID against a tenant agent document!), `effectiveToolSurface`
returns `none`! -/
theorem unbound_executor_has_no_effective_tool_surface
    (s : State) (hostingNodeId : String) (agentDocId : String) (agentDid : DID)
    (tenantCatalogEnforced : Bool) (stored : ToolsProfile)
    (hNotExec : allowed 6 s agentDid "tenant_agents" agentDocId "executor" = false) :
    effectiveToolSurface s hostingNodeId agentDocId agentDid tenantCatalogEnforced stored = none := by
  unfold effectiveToolSurface
  cases docParentTenant s "tenant_agents" agentDocId with
  | none => rfl
  | some t =>
    simp [hNotExec]

/-- **Theorem (`tenant_owned_agent_always_clamped_even_with_privileged_executor`):**
For ANY `tenant_agents` document NOT provisioned by a Node operator
(`isNodeProvisionedAdminAgent = false`), `effectiveToolSurface` ALWAYS clamps
to `tenantToolCeiling` — even if `agentDid` holds `nodes#update`! -/
theorem tenant_owned_agent_always_clamped_even_with_privileged_executor
    (s : State) (hostingNodeId : String) (agentDocId : String) (agentDid : DID)
    (hNotNodeProv : isNodeProvisionedAdminAgent s hostingNodeId agentDocId = false)
    (tenantCatalogEnforced : Bool) (stored eff : ToolsProfile)
    (hEff : effectiveToolSurface s hostingNodeId agentDocId agentDid tenantCatalogEnforced stored = some eff) :
    tenantToolCeiling tenantCatalogEnforced eff = true := by
  unfold effectiveToolSurface at hEff
  cases hT : docParentTenant s "tenant_agents" agentDocId with
  | none => simp [hT] at hEff
  | some t =>
    simp only [hT] at hEff
    split at hEff
    · cases hEff
    · split at hEff
      · cases hEff
      · simp only [hNotNodeProv, Bool.false_and, Bool.false_eq_true, ↓reduceIte] at hEff
        injection hEff with hEq
        rw [← hEq]
        exact clampToTenantCeiling_always_satisfies_ceiling tenantCatalogEnforced stored

/-- **Theorem (`effective_tool_surface_always_satisfies_ceiling`):**
For ANY stored `ToolsProfile` (even one written directly to DefraDB with
`hostBash = true` bypassing `ToolsSave`!), if `agentDid` does NOT hold
`nodes#update` on the pinned `hostingNodeId`, then whenever `effectiveToolSurface`
materializes `some eff`, `eff` ALWAYS satisfies `tenantToolCeiling`! -/
theorem effective_tool_surface_always_satisfies_ceiling
    (s : State) (hostingNodeId : String) (agentDocId : String) (agentDid : DID)
    (hNoHostingNodeAdmin : allowed 6 s agentDid "nodes" hostingNodeId "update" = false)
    (tenantCatalogEnforced : Bool) (stored eff : ToolsProfile)
    (hEff : effectiveToolSurface s hostingNodeId agentDocId agentDid tenantCatalogEnforced stored = some eff) :
    tenantToolCeiling tenantCatalogEnforced eff = true := by
  unfold effectiveToolSurface at hEff
  cases hT : docParentTenant s "tenant_agents" agentDocId with
  | none => simp [hT] at hEff
  | some t =>
    simp only [hT] at hEff
    split at hEff
    · cases hEff
    · split at hEff
      · cases hEff
      · simp only [isPinnedHostingNodeAdmin, hNoHostingNodeAdmin, Bool.and_false,
          Bool.false_eq_true, ↓reduceIte] at hEff
        injection hEff with hEq
        rw [← hEq]
        exact clampToTenantCeiling_always_satisfies_ceiling tenantCatalogEnforced stored

/-! ## ACP-Pinned `ToolsSave` & `Tools` Binding -/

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

/-- Multi-tenant `ToolsSave` admission pinned to the runtime's `hostingNodeId`:
1. Verifies ACP write authority on `target.docId`.
2. Derives the target document's tenant `t` from ACP (`docParentTenant`),
   verifies `t` is governed by `hostingNodeId`, and checks `tenantActive`.
3. Checks `isPinnedHostingNodeAdmin s hostingNodeId t actor`.
4. For every non-hosting-node-admin actor, enforces `tenantToolCeiling` on the
   merged post-patch `ToolsProfile`. -/
def decideTenantToolsSave (s : State) (hostingNodeId : String)
    (actor : DID) (target : ToolsTarget)
    (tenantCatalogEnforced : Bool)
    (stored : ToolsProfile) (patch : ToolsPatch)
    (baseOutcome : SelfConfig.ToolsSave.Outcome) : TenantSaveOutcome :=
  if !allowed 6 s actor "tenant_configuration" target.docId "update" then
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
          match baseOutcome with
          | .saved =>
              let merged := applyPatch stored patch
              if !isPinnedHostingNodeAdmin s hostingNodeId t actor &&
                  !tenantToolCeiling tenantCatalogEnforced merged then
                .refusedExceedsTenantCeiling
              else
                .saved merged
          | other => .refusedBase other

/-- ACP-pinned gate for binding an existing `toolsDocId` to `targetAgentDocId`:
requires `update` on agent, `read` on tools, same active tenant on
`hostingNodeId`, and `tenantToolCeiling` unless actor holds `nodes#update` on
`hostingNodeId`. -/
def decideTenantToolsBinding (s : State) (hostingNodeId : String)
    (actor : DID) (targetAgentDocId toolsDocId : String)
    (tenantCatalogEnforced : Bool) (selectedTools : ToolsProfile) : Bool :=
  allowed 6 s actor "tenant_agents" targetAgentDocId "update" &&
  allowed 6 s actor "tenant_configuration" toolsDocId "read" &&
    match docParentTenant s "tenant_agents" targetAgentDocId,
          docParentTenant s "tenant_configuration" toolsDocId with
    | some tAg, some tTools =>
        (tAg == tTools) &&
        (tenantNodeId s tAg == some hostingNodeId) &&
        tenantActive s hostingNodeId tAg &&
        (isPinnedHostingNodeAdmin s hostingNodeId tAg actor ||
          tenantToolCeiling tenantCatalogEnforced selectedTools)
    | _, _ => false

theorem tenant_engineer_preset_satisfies_ceiling (tenantCatalogEnforced : Bool) :
    tenantToolCeiling tenantCatalogEnforced (tenantEngineerTools tenantCatalogEnforced) = true := by
  cases tenantCatalogEnforced <;> decide

theorem admin_engineer_preset_exceeds_tenant_ceiling (tenantCatalogEnforced : Bool) :
    tenantToolCeiling tenantCatalogEnforced adminEngineerTools = false := by
  cases tenantCatalogEnforced <;> decide

theorem ceiling_implies_every_forbidden_capability_off (tenantCatalogEnforced : Bool)
    (p : ToolsProfile) (h : tenantToolCeiling tenantCatalogEnforced p = true) :
    p.hostFiles = false ∧
    p.hostBash = false ∧
    p.hostCli = false ∧
    p.hostLsp = false ∧
    p.agentsEnabled = false ∧
    p.selfTarget = false ∧
    p.enableExternalImportTool = false ∧
    p.enableP2pTool = false ∧
    p.enableP2pMutations = false ∧
    p.schemaScope ≠ .nodeWide ∧
    (tenantCatalogEnforced = false → p.schemaScope = .none) ∧
    p.enableEngineerMailbox = false ∧
    p.enableWorkflowJobs = false ∧
    p.enableMcpServices = false ∧
    p.enableUnrestrictedDatastore = false ∧
    p.enableUnapprovedPlugins = false ∧
    p.enablePackInstall = false ∧
    p.enablePackAuthority = false ∧
    (∀ c ∈ p.selfConfigCategories, c ∈ allowedTenantSelfConfigCategories) := by
  simp only [tenantToolCeiling, Bool.and_eq_true, Bool.not_eq_true',
    List.all_eq_true, List.contains_iff_mem] at h
  rcases h with ⟨⟨⟨⟨⟨⟨⟨⟨⟨⟨⟨⟨⟨⟨⟨⟨⟨h1, h2⟩, h3⟩, h4⟩, h5⟩, h6⟩, h7⟩, h8⟩, h9⟩, hSchema⟩, h11⟩, h12⟩, h13⟩, h14⟩, h15⟩, h16⟩, h17⟩, h18⟩
  have hNotNodeWide : p.schemaScope ≠ .nodeWide := by
    cases tenantCatalogEnforced <;> simp_all [bne_iff_ne]
  have hNoneIfUnenforced : tenantCatalogEnforced = false → p.schemaScope = .none := by
    intro hF; subst hF; simpa [beq_iff_eq] using hSchema
  exact ⟨h1, h2, h3, h4, h5, h6, h7, h8, h9, hNotNodeWide, hNoneIfUnenforced,
    h11, h12, h13, h14, h15, h16, h17, h18⟩

/-- **Theorem (`tenant_engineer_cannot_self_escalate`):** For ANY actor without
`nodes#update` on the pinned `hostingNodeId`, ANY target (`.selfTools` OR
`.specialistTools`), ANY stored `ToolsProfile`, ANY `ToolsPatch`, and ANY
`baseOutcome`: if `decideTenantToolsSave` saves `merged`, then `merged`
satisfies EVERY constraint of `tenantToolCeiling`! -/
theorem tenant_engineer_cannot_self_escalate
    (s : State) (hostingNodeId : String) (actor : DID)
    (hNoNodeAdmin : allowed 6 s actor "nodes" hostingNodeId "update" = false)
    (target : ToolsTarget) (tenantCatalogEnforced : Bool)
    (stored : ToolsProfile) (patch : ToolsPatch)
    (baseOutcome : SelfConfig.ToolsSave.Outcome) (merged : ToolsProfile)
    (hSaved : decideTenantToolsSave s hostingNodeId actor target
      tenantCatalogEnforced stored patch baseOutcome = .saved merged) :
    tenantToolCeiling tenantCatalogEnforced merged = true ∧
    merged.hostFiles = false ∧
    merged.hostBash = false ∧
    merged.hostCli = false ∧
    merged.hostLsp = false ∧
    merged.agentsEnabled = false ∧
    merged.selfTarget = false ∧
    merged.enableExternalImportTool = false ∧
    merged.enableP2pTool = false ∧
    merged.enableP2pMutations = false ∧
    merged.schemaScope ≠ .nodeWide ∧
    (tenantCatalogEnforced = false → merged.schemaScope = .none) ∧
    merged.enableEngineerMailbox = false ∧
    merged.enableWorkflowJobs = false ∧
    merged.enableMcpServices = false ∧
    merged.enableUnrestrictedDatastore = false ∧
    merged.enableUnapprovedPlugins = false ∧
    merged.enablePackInstall = false ∧
    merged.enablePackAuthority = false ∧
    (∀ c ∈ merged.selfConfigCategories, c ∈ allowedTenantSelfConfigCategories) := by
  unfold decideTenantToolsSave at hSaved
  split at hSaved
  · cases hSaved
  · cases hT : docParentTenant s "tenant_configuration" target.docId with
    | none => simp [hT] at hSaved
    | some t =>
      simp only [hT] at hSaved
      split at hSaved
      · cases hSaved
      · split at hSaved
        · cases hSaved
        · cases baseOutcome with
          | saved =>
            simp only [isPinnedHostingNodeAdmin, hNoNodeAdmin, Bool.and_false,
              Bool.not_false, Bool.true_and] at hSaved
            split at hSaved
            · cases hSaved
            · rename_i hNotFail
              have hEq : applyPatch stored patch = merged := by injection hSaved
              have hCeil : tenantToolCeiling tenantCatalogEnforced merged = true := by
                rw [← hEq]
                cases hC : tenantToolCeiling tenantCatalogEnforced (applyPatch stored patch) with
                | true => rfl
                | false => simp [hC] at hNotFail
              exact ⟨hCeil, ceiling_implies_every_forbidden_capability_off tenantCatalogEnforced merged hCeil⟩
          | refusedShared | refusedGrantNotHeld | refusedDropsSettings
          | refusedPluginNotInstalled | refusedLosesOwnControl =>
            cases hSaved

/-- **Theorem (`tenant_engineer_cannot_bind_over_ceiling_tools`):**
An actor without `nodes#update` on the pinned `hostingNodeId` can NEVER bind an
over-ceiling `ToolsProfile` (such as `adminEngineerTools`) to itself or any
specialist agent — even if the actor owns a separate fake node in `s`! -/
theorem tenant_engineer_cannot_bind_over_ceiling_tools
    (s : State) (hostingNodeId : String) (actor : DID)
    (hNoNodeAdmin : allowed 6 s actor "nodes" hostingNodeId "update" = false)
    (targetAgentDocId toolsDocId : String) (tenantCatalogEnforced : Bool)
    (selectedTools : ToolsProfile)
    (hViolates : tenantToolCeiling tenantCatalogEnforced selectedTools = false) :
    decideTenantToolsBinding s hostingNodeId actor targetAgentDocId toolsDocId
      tenantCatalogEnforced selectedTools = false := by
  unfold decideTenantToolsBinding
  cases docParentTenant s "tenant_agents" targetAgentDocId <;>
    cases docParentTenant s "tenant_configuration" toolsDocId <;>
    simp [isPinnedHostingNodeAdmin, hNoNodeAdmin, hViolates]

/-- End-to-end witness on `twoTenantWitness` covering the fake-node attack
(`node-evil`), direct-DefraDB `hostBash = true` clamp, AND tenant suspension
refusing `decideTenantToolsSave` and `decideTenantToolsBinding` for Tenant A
while Tenant B stays active. -/
theorem two_tenant_tools_ceiling_and_fake_node_witness :
    let s := Identity.Tenant.twoTenantWitness
    let sWithFakeNode : State :=
      { s with objects := ⟨"nodes", "node-evil", "eng-a"⟩ :: s.objects }
    let sSuspA := admittedDelete "node-1" 6 s "node-admin" "tenant_registrations" "tenant-a"
    let pureDbPatch : ToolsPatch :=
      { enableGoalTools := some true
      , enableMemoryTool := some true
      , enableScriptPlugin := some true
      , selfConfigCategories := some ["agent", "tools", "automation"] }
    (∃ merged, decideTenantToolsSave s "node-1" "eng-a"
        (.selfTools "tools-a") false (tenantEngineerTools false) pureDbPatch .saved = .saved merged ∧
      tenantToolCeiling false merged = true) ∧
    decideTenantToolsSave sWithFakeNode "node-1" "eng-a"
      (.selfTools "tools-a") false (tenantEngineerTools false) { hostBash := some true } .saved =
      .refusedExceedsTenantCeiling ∧
    decideTenantToolsSave sWithFakeNode "node-evil" "eng-a"
      (.selfTools "tools-a") false (tenantEngineerTools false) { hostBash := some true } .saved =
      .refusedUnboundTenant ∧
    decideTenantToolsSave sSuspA "node-1" "eng-a"
      (.selfTools "tools-a") false (tenantEngineerTools false) pureDbPatch .saved =
      .refusedTenantSuspended ∧
    decideTenantToolsBinding sSuspA "node-1" "eng-a" "eng-a" "tools-a" false (tenantEngineerTools false) = false ∧
    effectiveToolSurface sSuspA "node-1" "eng-a" "eng-a" false (tenantEngineerTools false) = none ∧
    effectiveToolSurface s "node-1" "eng-a" "node-admin" false adminEngineerTools = none ∧
    decideTenantToolsBinding sWithFakeNode "node-1" "eng-a" "eng-a" "tools-a" true adminEngineerTools = false ∧
    decideTenantToolsBinding sWithFakeNode "node-evil" "eng-a" "eng-a" "tools-a" true adminEngineerTools = false ∧
    effectiveToolSurface s "node-1" "eng-a" "eng-a" false adminEngineerTools =
      some (clampToTenantCeiling false adminEngineerTools) ∧
    (clampToTenantCeiling false adminEngineerTools).hostBash = false ∧
    decideTenantToolsSave s "node-1" "eng-a"
      (.specialistTools "eng-b" "tools-b") true (tenantEngineerTools true) pureDbPatch .saved =
      .refusedUnauthorized := by
  refine ⟨⟨applyPatch (tenantEngineerTools false)
      { enableGoalTools := some true
      , enableMemoryTool := some true
      , enableScriptPlugin := some true
      , selfConfigCategories := some ["agent", "tools", "automation"] },
      by decide, by decide⟩,
    by decide, by decide, by decide, by decide, by decide, by decide, by decide, by decide, by decide, by decide, by decide⟩

end SelfConfig.TenantToolsCeiling

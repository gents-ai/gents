import Proofs.Tools.SelfConfig.TenantToolsCeiling
import Proofs.Conformance.Family

namespace Conformance.MultiTenantToolsCeiling

open Lean SelfConfig.TenantToolsCeiling Identity.Tenant

inductive CeilingActor where
  | user
  | agent
  deriving DecidableEq, Repr, ToJson

def CeilingActor.toDocActor : CeilingActor → DocumentOperations.Actor
  | .user => .user
  | .agent => .agent

inductive CeilingSaveOutcome where
  | saved
  | refusedExceedsTenantCeiling
  | refusedGrantNotHeld
  | refusedDropsSettings
  | refusedOther
  deriving DecidableEq, Repr, ToJson

structure CeilingCaseInput where
  name : String
  actor : CeilingActor
  isNodeAdmin : Bool
  agentHoldsPackInstall : Bool
  agentHoldsPolicy : Bool
  allowDropSelfConfig : Bool
  requestHostBash : Bool
  requestHostFiles : Bool
  requestP2p : Bool
  requestExternalImport : Bool
  requestProviderLimits : Bool
  requestPackInstall : Bool
  requestSchemaNodeWide : Bool
  requestCategories : List String
  deriving ToJson

structure CeilingCaseOutcome where
  saveOutcome : CeilingSaveOutcome
  effectiveHostBash : Bool
  effectiveHostFiles : Bool
  effectiveP2p : Bool
  effectiveExternalImport : Bool
  effectiveProviderLimits : Bool
  effectivePackInstall : Bool
  effectiveCategories : List String
  projectsSchemaChange : Bool
  revokesStaleSchemaChange : Bool
  deriving DecidableEq, Repr, ToJson

/-- `SelfConfig.TenantToolsCeiling` across ALL THREE consumers (`decideTenantToolsSave`
composed with `SelfConfig.ToolsSave.holdsOperatorGrant` and `SelfConfig.ToolsSave.outcome`,
`clampToTenantCeiling` / `effectiveToolSurface`, and `projectNativeToolPermissions`):
proves `TenantEngineer` cannot self-escalate via `ToolsSave`, that ceiling refusal
takes precedence over `refusedGrantNotHeld` for hard-forbidden tenant capabilities while
tenant-permitted unheld grants (`policy`) still return `refusedGrantNotHeld`, that
runtime surface construction clamps any elevated stored `Tools` doc, and that native
DefraDB permission projection never grants `schemaChangePermissions` and revokes stale
`patch-collection` grants while preserving baseline `read-document`. -/
@[conformance_family]
def enforcement : Family CeilingCaseInput CeilingCaseOutcome where
  inputs :=
    [ { name := "tenant_engineer_pure_db_allowed"
      , actor := .agent, isNodeAdmin := false
      , agentHoldsPackInstall := false, agentHoldsPolicy := true, allowDropSelfConfig := false
      , requestHostBash := false, requestHostFiles := false
      , requestP2p := false, requestExternalImport := false, requestProviderLimits := false
      , requestPackInstall := false, requestSchemaNodeWide := false
      , requestCategories := ["agent", "tools", "automation", "policy"] }
    , { name := "tenant_engineer_host_bash_refused_and_clamped"
      , actor := .agent, isNodeAdmin := false
      , agentHoldsPackInstall := false, agentHoldsPolicy := false, allowDropSelfConfig := false
      , requestHostBash := true, requestHostFiles := true
      , requestP2p := false, requestExternalImport := false, requestProviderLimits := false
      , requestPackInstall := false, requestSchemaNodeWide := false
      , requestCategories := ["agent", "tools", "automation"] }
    , { name := "tenant_engineer_pack_install_exceeds_ceiling_before_grant_not_held"
      , actor := .agent, isNodeAdmin := false
      , agentHoldsPackInstall := false, agentHoldsPolicy := false, allowDropSelfConfig := false
      , requestHostBash := false, requestHostFiles := false
      , requestP2p := false, requestExternalImport := false, requestProviderLimits := false
      , requestPackInstall := true, requestSchemaNodeWide := false
      , requestCategories := ["agent", "tools", "automation"] }
    , { name := "tenant_engineer_unheld_policy_refused_grant_not_held"
      , actor := .agent, isNodeAdmin := false
      , agentHoldsPackInstall := false, agentHoldsPolicy := false, allowDropSelfConfig := false
      , requestHostBash := false, requestHostFiles := false
      , requestP2p := false, requestExternalImport := false, requestProviderLimits := false
      , requestPackInstall := false, requestSchemaNodeWide := false
      , requestCategories := ["agent", "tools", "automation", "policy"] }
    , { name := "tenant_engineer_p2p_and_node_categories_refused_and_clamped"
      , actor := .user, isNodeAdmin := false
      , agentHoldsPackInstall := false, agentHoldsPolicy := false, allowDropSelfConfig := true
      , requestHostBash := false, requestHostFiles := false
      , requestP2p := true, requestExternalImport := true, requestProviderLimits := true
      , requestPackInstall := true, requestSchemaNodeWide := true
      , requestCategories := ["node", "backend", "profile", "mcp_service", "agent", "tools"] }
    , { name := "tenant_engineer_drops_category_without_allow_drop"
      , actor := .agent, isNodeAdmin := false
      , agentHoldsPackInstall := false, agentHoldsPolicy := false, allowDropSelfConfig := false
      , requestHostBash := false, requestHostFiles := false
      , requestP2p := false, requestExternalImport := false, requestProviderLimits := false
      , requestPackInstall := false, requestSchemaNodeWide := false
      , requestCategories := ["agent", "tools"] }
    , { name := "admin_engineer_full_surface_admitted"
      , actor := .user, isNodeAdmin := true
      , agentHoldsPackInstall := false, agentHoldsPolicy := false, allowDropSelfConfig := false
      , requestHostBash := true, requestHostFiles := true
      , requestP2p := true, requestExternalImport := false, requestProviderLimits := true
      , requestPackInstall := true, requestSchemaNodeWide := true
      , requestCategories := ["node", "agent", "tools", "profile", "backend", "mcp_service", "automation", "policy"] } ]
  model := fun i =>
    let cat : TrustedCatalog :=
      { pluginManifest := fun _ _ => none
      , tenantApprovedPlugin := fun _ _ _ => false
      , surfaceTouchesProtected := fun _ => false }
    let stored := { tenantEngineerTools false with
      selfConfigCategories := ["agent", "tools", "automation"] }
    let patch : ToolsPatch :=
      { hostFiles := some i.requestHostFiles
      , hostBash := some i.requestHostBash
      , enableP2pTool := some i.requestP2p
      , enableExternalImportTool := some i.requestExternalImport
      , enableProviderLimitsTool := some i.requestProviderLimits
      , enablePackInstall := some i.requestPackInstall
      , schemaScope := some (if i.requestSchemaNodeWide then .nodeWide else .none)
      , selfConfigCategories := some i.requestCategories }
    let merged := applyPatch stored patch
    let saveActorDid := match i.actor with | .user => "user-a" | .agent => "eng-a"
    let acpBase := twoTenantWitness
    let acp :=
      if i.isNodeAdmin then
        { acpBase with
          objects := ⟨"tool_service_registries", "admin-tools", "op"⟩ :: acpBase.objects
          relations :=
            ⟨"tool_service_registries", "admin-tools", "parent", .object "nodes" "node-1"⟩ ::
            ⟨"nodes", "node-1", "administrator", .actor saveActorDid⟩ ::
            ⟨"nodes", "node-1", "administrator", .actor "eng-a"⟩ :: acpBase.relations }
      else acpBase
    let docActor := i.actor.toDocActor
    let newlyRequestsPack := i.requestPackInstall && !stored.enablePackInstall
    let newlyRequestsPolicy :=
      i.requestCategories.contains "policy" && !stored.selfConfigCategories.contains "policy"
    let grantsHeld :=
      (!newlyRequestsPack || SelfConfig.ToolsSave.holdsOperatorGrant docActor i.agentHoldsPackInstall) &&
      (!newlyRequestsPolicy || SelfConfig.ToolsSave.holdsOperatorGrant docActor i.agentHoldsPolicy)
    let dropsSelfConfig := stored.selfConfigCategories.any fun c => !i.requestCategories.contains c
    let dropsAllowed := !dropsSelfConfig || i.allowDropSelfConfig
    let baseOutcome := SelfConfig.ToolsSave.outcome .proceed grantsHeld dropsAllowed true true
    let saveOutcome := decideTenantToolsSave acp cat "node-1" saveActorDid (some "tenant-a")
      (.selfTools "tools-a") false stored patch baseOutcome
    let ps : AgentProvenanceState :=
      { acp := acp
      , incarnationOf := fun id => if id == "eng-a" then some 0 else none
      , nextIncarnation := 1
      , provisionedAsNodeAdmin := fun _ => i.isNodeAdmin
      , selectedToolsOf := fun id =>
          if id == "eng-a" then
            some (if i.isNodeAdmin then ("tool_service_registries", "admin-tools")
                  else ("tenant_configuration", "tools-a"))
          else none
      , toolsDocOf := fun res id =>
          if i.isNodeAdmin && res == "tool_service_registries" && id == "admin-tools" then some merged
          else if !i.isNodeAdmin && res == "tenant_configuration" && id == "tools-a" then some merged
          else none
      , taskDocOf := fun _ _ => none }
    let eff := (effectiveToolSurface ps cat "node-1" "eng-a" "eng-a" false).getD (tenantEngineerTools false)
    let delta := projectNativeToolPermissions ps cat "node-1" "eng-a" "eng-a" false
      ["patch-collection", "read-document"]
    { saveOutcome := match saveOutcome with
        | .saved _ => .saved
        | .refusedExceedsTenantCeiling => .refusedExceedsTenantCeiling
        | .refusedBase .refusedGrantNotHeld => .refusedGrantNotHeld
        | .refusedBase .refusedDropsSettings => .refusedDropsSettings
        | _ => .refusedOther
    , effectiveHostBash := eff.hostBash
    , effectiveHostFiles := eff.hostFiles
    , effectiveP2p := eff.enableP2pTool
    , effectiveExternalImport := eff.enableExternalImportTool
    , effectiveProviderLimits := eff.enableProviderLimitsTool
    , effectivePackInstall := eff.enablePackInstall
    , effectiveCategories := eff.selfConfigCategories
    , projectsSchemaChange := delta.granted.contains "patch-collection"
    , revokesStaleSchemaChange := delta.revoked.contains "patch-collection" }

attribute [conformance_function] SelfConfig.TenantToolsCeiling.effectiveAgentCatalogExposure

end Conformance.MultiTenantToolsCeiling

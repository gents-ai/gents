import Proofs.Tools.SelfConfig.TenantToolsCeiling
import Proofs.Conformance.Family

namespace Conformance.MultiTenantToolsCeiling

open Lean SelfConfig.TenantToolsCeiling Identity.Tenant

structure CeilingCaseInput where
  name : String
  isNodeAdmin : Bool
  actorIsAgentWithoutPackGrant : Bool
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
  saveAdmitted : Bool
  saveOutcome : String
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

/-- `SelfConfig.TenantToolsCeiling` across ALL THREE consumers (`decideTenantToolsSave`,
`clampToTenantCeiling` / `effectiveToolSurface`, and `projectNativeToolPermissions`):
proves `TenantEngineer` cannot self-escalate via `ToolsSave` (and receives
`refusedExceedsTenantCeiling` distinct from `refusedGrantNotHeld`), that runtime
surface construction clamps any elevated stored `Tools` doc, and that native
DefraDB permission projection never grants `schemaChangePermissions` and revokes
stale `patch-collection` grants while preserving baseline `read-document`. -/
@[conformance_family]
def enforcement : Family CeilingCaseInput CeilingCaseOutcome where
  inputs :=
    [ { name := "tenant_engineer_pure_db_allowed"
      , isNodeAdmin := false, actorIsAgentWithoutPackGrant := false
      , requestHostBash := false, requestHostFiles := false
      , requestP2p := false, requestExternalImport := false, requestProviderLimits := false
      , requestPackInstall := false, requestSchemaNodeWide := false
      , requestCategories := ["agent", "tools", "automation", "policy"] }
    , { name := "tenant_engineer_host_bash_refused_and_clamped"
      , isNodeAdmin := false, actorIsAgentWithoutPackGrant := false
      , requestHostBash := true, requestHostFiles := true
      , requestP2p := false, requestExternalImport := false, requestProviderLimits := false
      , requestPackInstall := false, requestSchemaNodeWide := false
      , requestCategories := ["agent", "tools", "automation", "policy"] }
    , { name := "tenant_engineer_p2p_and_node_categories_refused_and_clamped"
      , isNodeAdmin := false, actorIsAgentWithoutPackGrant := false
      , requestHostBash := false, requestHostFiles := false
      , requestP2p := true, requestExternalImport := true, requestProviderLimits := true
      , requestPackInstall := true, requestSchemaNodeWide := true
      , requestCategories := ["node", "backend", "profile", "mcp_service", "agent", "tools"] }
    , { name := "agent_unheld_pack_install_refused_grant_not_held"
      , isNodeAdmin := false, actorIsAgentWithoutPackGrant := true
      , requestHostBash := false, requestHostFiles := false
      , requestP2p := false, requestExternalImport := false, requestProviderLimits := false
      , requestPackInstall := true, requestSchemaNodeWide := false
      , requestCategories := ["agent", "tools", "automation", "policy"] }
    , { name := "admin_engineer_full_surface_admitted"
      , isNodeAdmin := true, actorIsAgentWithoutPackGrant := false
      , requestHostBash := true, requestHostFiles := true
      , requestP2p := true, requestExternalImport := false, requestProviderLimits := true
      , requestPackInstall := true, requestSchemaNodeWide := true
      , requestCategories := ["node", "agent", "tools", "profile", "backend", "mcp_service", "automation", "policy"] } ]
  model := fun i =>
    let cat : TrustedCatalog :=
      { pluginManifest := fun _ _ => none
      , tenantApprovedPlugin := fun _ _ _ => false
      , surfaceTouchesProtected := fun _ => false }
    let stored := tenantEngineerTools false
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
    let acpBase := twoTenantWitness
    let acp :=
      if i.isNodeAdmin then
        { acpBase with
          objects := ⟨"tool_service_registries", "admin-tools", "op"⟩ :: acpBase.objects
          relations :=
            ⟨"tool_service_registries", "admin-tools", "parent", .object "nodes" "node-1"⟩ ::
            ⟨"nodes", "node-1", "administrator", .actor "eng-a"⟩ :: acpBase.relations }
      else acpBase
    let baseOutcome : SelfConfig.ToolsSave.Outcome :=
      if i.actorIsAgentWithoutPackGrant && i.requestPackInstall then
        .refusedGrantNotHeld
      else
        .saved
    let saveOutcome := decideTenantToolsSave acp cat "node-1" "eng-a" (some "tenant-a")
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
    { saveAdmitted := match saveOutcome with | .saved _ => true | _ => false
    , saveOutcome := match saveOutcome with
        | .saved _ => "saved"
        | .refusedExceedsTenantCeiling => "refused_exceeds_tenant_ceiling"
        | .refusedBase .refusedGrantNotHeld => "refused_grant_not_held"
        | _ => "refused_other"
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

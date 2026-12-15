import Proofs.Store.Identity.Tenant
import Proofs.Conformance.Family

namespace Conformance.MultiTenantAccess

open Lean Identity.Tenant

structure IsolationInput where
  name : String
  actor : String
  actingTenant : Option String
  resource : String
  objectId : String
  permission : String
  suspendTenantB : Bool
  deriving ToJson

/-- Multi-tenant ACP isolation matrix computed from `Identity.Tenant.effectiveAccess`
over `twoTenantWitness`: verifies cross-tenant denial across Tenant A and Tenant B,
non-ambient Node-operator isolation, runtime-writer-only secret custody on
`secret_configuration` and `tenant_secret_configuration`, `shared_inference_backends`
`uses` without secret read, and actor+source suspension! -/
@[conformance_family]
def isolation : Family IsolationInput Bool where
  inputs :=
    [ { name := "user_a_reads_own_tools", actor := "user-a", actingTenant := some "tenant-a",
        resource := "tenant_configuration", objectId := "tools-a", permission := "read", suspendTenantB := false }
    , { name := "user_b_denied_tenant_a_tools", actor := "user-b", actingTenant := some "tenant-b",
        resource := "tenant_configuration", objectId := "tools-a", permission := "read", suspendTenantB := false }
    , { name := "eng_b_denied_tenant_a_tools_update", actor := "eng-b", actingTenant := some "tenant-b",
        resource := "tenant_configuration", objectId := "tools-a", permission := "update", suspendTenantB := false }
    , { name := "node_admin_denied_ambient_tenant_b_tools", actor := "node-admin", actingTenant := none,
        resource := "tenant_configuration", objectId := "tools-b", permission := "read", suspendTenantB := false }
    , { name := "eng_a_denied_node_secret_read", actor := "eng-a", actingTenant := some "tenant-a",
        resource := "secret_configuration", objectId := "node-secret-1", permission := "read", suspendTenantB := false }
    , { name := "node_admin_denied_node_secret_read", actor := "node-admin", actingTenant := none,
        resource := "secret_configuration", objectId := "node-secret-1", permission := "read", suspendTenantB := false }
    , { name := "runtime_reads_node_secret", actor := "runtime", actingTenant := none,
        resource := "secret_configuration", objectId := "node-secret-1", permission := "read", suspendTenantB := false }
    , { name := "eng_a_denied_tenant_secret_read", actor := "eng-a", actingTenant := some "tenant-a",
        resource := "tenant_secret_configuration", objectId := "secret-a", permission := "read", suspendTenantB := false }
    , { name := "runtime_reads_tenant_secret", actor := "runtime", actingTenant := none,
        resource := "tenant_secret_configuration", objectId := "secret-a", permission := "read", suspendTenantB := false }
    , { name := "user_a_uses_shared_backend", actor := "user-a", actingTenant := some "tenant-a",
        resource := "shared_inference_backends", objectId := "backend-1", permission := "use", suspendTenantB := false }
    , { name := "user_b_denied_ungranted_shared_backend", actor := "user-b", actingTenant := some "tenant-b",
        resource := "shared_inference_backends", objectId := "backend-1", permission := "use", suspendTenantB := false }
    , { name := "eng_a_denied_user_a_private_session", actor := "eng-a", actingTenant := some "tenant-a",
        resource := "sessions", objectId := "sess-spec", permission := "read", suspendTenantB := false }
    , { name := "user_b_active_reads_own_tools", actor := "user-b", actingTenant := some "tenant-b",
        resource := "tenant_configuration", objectId := "tools-b", permission := "read", suspendTenantB := false }
    , { name := "user_b_suspended_denied_own_tools", actor := "user-b", actingTenant := some "tenant-b",
        resource := "tenant_configuration", objectId := "tools-b", permission := "read", suspendTenantB := true }
    , { name := "eng_b_suspended_denied_own_tools_update", actor := "eng-b", actingTenant := some "tenant-b",
        resource := "tenant_configuration", objectId := "tools-b", permission := "update", suspendTenantB := true } ]
  model := fun i =>
    let state :=
      if i.suspendTenantB then
        admittedDelete "node-1" 6 twoTenantWitness "node-admin" "tenant_registrations" "tenant-b"
      else
        twoTenantWitness
    effectiveAccess state "node-1" 6 i.actor i.actingTenant i.resource i.objectId i.permission

structure NacSuspensionOutcome where
  graphqlRead : Bool
  graphqlWrite : Bool
  sseRemainsOpen : Bool
  deriving DecidableEq, Repr, ToJson

/-- Exhaustive NAC suspension decision over `(isAdmin, isNodeTier, hasActiveTenant)`:
maps each boolean combination onto `Identity.Tenant.suspendTenantNac` +
`nacPermitsGraphqlRead` / `nacPermitsGraphqlWrite` / `sseStreamRemainsOpen`. -/
def decideNacSuspension (isAdmin isNodeTier hasActiveTenant : Bool) : NacSuspensionOutcome :=
  let baseHolder :=
    if isAdmin then ⟨true, []⟩
    else if isNodeTier then recipientHolder .adminUser
    else recipientHolder .tenantMember
  let baseState : Identity.Household.State :=
    { objects :=
        [⟨"nodes", "node-1", "op"⟩, ⟨"tenants", "tenant-a", "custodian:tenant-a"⟩] ++
        (if hasActiveTenant then [⟨"tenant_registrations", "tenant-a", "op"⟩] else [])
      relations :=
        [⟨"tenants", "tenant-a", "parent", .object "nodes" "node-1"⟩,
         ⟨"tenants", "tenant-a", "member", .actor "subject"⟩] ++
        (if hasActiveTenant then [⟨"tenant_registrations", "tenant-a", "parent", .object "nodes" "node-1"⟩] else []) ++
        (if isNodeTier then [⟨"nodes", "node-1", "administrator", .actor "subject"⟩] else [])
      enrolled := [] }
  let nacAfter := suspendTenantNac baseState "node-1" (fun _ => baseHolder)
  let h := nacAfter "subject"
  { graphqlRead := nacPermitsGraphqlRead h
  , graphqlWrite := nacPermitsGraphqlWrite h
  , sseRemainsOpen := sseStreamRemainsOpen h }

attribute [conformance_function] decideNacSuspension

end Conformance.MultiTenantAccess

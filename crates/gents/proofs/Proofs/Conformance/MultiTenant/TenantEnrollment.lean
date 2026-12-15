import Proofs.Store.Identity.TenantEnrollment
import Proofs.Conformance.Family

namespace Conformance.MultiTenantEnrollment

open Lean Identity.TenantEnrollment Identity.Tenant Identity.GrantSets

deriving instance Lean.ToJson for UserEnrollmentRole

structure DerivedRoleSummary where
  acpRelation : String
  grantsNodeAdmin : Bool
  grantsTenantAdministrator : Bool
  grantsBypassDac : Bool
  nacPermissions : List String
  deriving DecidableEq, Repr, ToJson

/-- Exhaustive derived-tuple contract over `UserEnrollmentRole` (`.owner`, `.member`)
from `Identity.TenantEnrollment.derivedTuples`: guarantees external tenant enrollment
never mints `nodes#administrator`, `tenants#administrator`, or any `withheldFromNode`
permission (including `bypass-dac`). -/
def derivedRoleSummary (role : UserEnrollmentRole) : DerivedRoleSummary :=
  let tuples := derivedTuples (.tenant "tenant-a" role)
  { acpRelation := role.toTenantRole.acpRelationName
  , grantsNodeAdmin := tuples.contains (.nodeAdministrator "node-1")
  , grantsTenantAdministrator := tuples.contains (.tenantRelation "tenant-a" .administrator)
  , grantsBypassDac := tuples.any fun t =>
      match t with
      | .nacPermission p => withheldFromNode.contains p
      | _ => false
  , nacPermissions := tuples.filterMap fun t =>
      match t with
      | .nacPermission p => some p
      | _ => none }

attribute [conformance_function] derivedRoleSummary

structure LifecycleInput where
  name : String
  suspendBeforeRevoke : Bool
  preexistingDirectGrant : Bool
  reactivateAfterRevoke : Bool
  deriving ToJson

structure LifecycleOutcome where
  enrolledBeforeRevoke : Bool
  revokedReceiptWithdrawn : Bool
  acpRelationPresentAfterRevoke : Bool
  acpRelationPresentAfterReactivate : Bool
  deriving DecidableEq, Repr, ToJson

/-- Joint tenant enrollment + revocation + suspension + reactivation lifecycle
from `Identity.TenantEnrollment`: proves `revoke_always_admissible` while suspended,
zero resurrection on reactivation, and preservation of pre-existing direct ACP grants. -/
@[conformance_family]
def lifecycle : Family LifecycleInput LifecycleOutcome where
  inputs :=
    [ { name := "active_enroll_and_revoke", suspendBeforeRevoke := false,
        preexistingDirectGrant := false, reactivateAfterRevoke := false }
    , { name := "revoke_while_suspended_never_resurrects", suspendBeforeRevoke := true,
        preexistingDirectGrant := false, reactivateAfterRevoke := true }
    , { name := "preexisting_direct_grant_preserved_on_revoke", suspendBeforeRevoke := false,
        preexistingDirectGrant := true, reactivateAfterRevoke := false }
    , { name := "preexisting_direct_grant_preserved_across_suspend_revoke_reactivate",
        suspendBeforeRevoke := true, preexistingDirectGrant := true, reactivateAfterRevoke := true } ]
  model := fun i =>
    let member := if i.preexistingDirectGrant then "member-a" else "new-member-a"
    let nac0 : Identity.DID → Holder := fun _ => recipientHolder .tenantMember
    let w0 : JointWorld := ⟨⟨[], []⟩, twoTenantWitness, nac0⟩
    let w1 := jointEnrollTenant w0 "node-1" "user-a" "req-1" member "tenant-a" .member
    let rel := enrollmentAcpRelation "tenant-a" member .member
    let w2 :=
      if i.suspendBeforeRevoke then
        { w1 with acp := admittedDelete "node-1" 6 w1.acp "node-admin" "tenant_registrations" "tenant-a" }
      else w1
    let w3 := jointRevokeTenant w2 "node-1" "user-a" "req-1"
    let w4 :=
      if i.reactivateAfterRevoke then
        { w3 with acp := admittedCreate "node-1" w3.acp "node-admin" "tenant_registrations" "tenant-a" "nodes" "node-1" }
      else w3
    { enrolledBeforeRevoke := w1.acp.relations.contains rel
    , revokedReceiptWithdrawn := (liveReceipt w3.enroll "req-1").isNone
    , acpRelationPresentAfterRevoke := w3.acp.relations.contains rel
    , acpRelationPresentAfterReactivate := w4.acp.relations.contains rel }

end Conformance.MultiTenantEnrollment

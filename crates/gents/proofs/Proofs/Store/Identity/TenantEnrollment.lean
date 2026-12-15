import Proofs.Store.Identity.Tenant
import Proofs.Store.Identity.GrantSets
import Proofs.Store.Identity.EnrollmentGrant

/-!
# Multi-Tenant Enrollment Grants, Joint ACP Synchronization & Engineer Provisioning

Extends `Identity.EnrollmentGrant` to the two-tier `Node` (`sudo`) + `Tenant`
policy (`Identity.Tenant.tenantPolicy`) with BOTH an atomic `JointWorld` AND a
multi-step crash-recoverable `StagedWorld` modeling separate approval, ACP
grant commit, receipt withdrawal, and withdrawal cleanup across crash/retry and
tenant suspension:

* **Operator vs Tenant Enrollment:**
  External tenant enrollment accepts ONLY `UserEnrollmentRole := owner | member`,
  making it impossible by construction to mint `.administrator`,
  `nodes#administrator`, `bypass-dac`, or any `withheldFromNode` permission.
* **Revocation Always Admissible While Suspended (`revoke_always_admissible`):**
  `jointRevokeTenant` (and `stageWithdrawal` / `completeWithdrawalCleanup`) has
  NO `tenantActive` precondition: a compromised member can ALWAYS be revoked
  while a tenant is suspended, and NEVER resurrects when the tenant is later
  reactivated! Both `.tenant` and `.node` enrollment receipts are revocable.
* **Crash/Retry/Suspension Separation (`StagedWorld`):**
  - `stageApproval` records durable approval intent; `commitApprovalGrant`
    re-checks `tenantActive` + `linkAllowed` before mutating ACP (if suspended
    after staging/crash, aborts without granting!).
  - `stageWithdrawal` withdraws the receipt and records durable pending ACP
    cleanup without requiring `tenantActive`; `completeWithdrawalCleanup`
    drains pending withdrawals idempotently across crashes/retries while
    preserving pre-existing independent grants.
  - `reactivateTenant` drains pending withdrawals before restoring
    `tenant_registrations`.
* **Engineer Provisioning (`AdminEngineer` vs `TenantEngineer`):**
  `TenantEngineer` receives `tenants#administrator` on its own `tenantId` ONLY.
-/

namespace Identity.TenantEnrollment

open Identity (DID)
open Identity.Household (Relation State gatedCreateAllowed)
open Identity.Tenant (TenantId allowed linkAllowed mayManage admittedCreate admittedGrant
  admittedGrantAs admittedCreateSourceReceipt admittedRevoke admittedDelete admittedCreateSecret
  tenantActive effectiveTenantAllowed tenantMemberNacPermissions tenantEngineerNacPermissions
  isCustodianDid isRuntimeReader isSecretCustodian isImmutableRelation isSecretResource
  resolveOwningTenant tenantNodeId deletePermitted suspendTenantAcpRelations suspendTenantNac
  deriveTenantRole reactivateTenantNac stripMemberRelationsInTenant hasIncomingObjectRef
  hasBlockingIncomingRef subjectRefsObject nacPermitsGraphqlRead nacPermitsGraphqlWrite
  sseStreamRemainsOpen sseEventDelivered recipientHolder isNodeTierActor hasAnyActiveTenant
  tenantPolicy SecretCustodyInvariant AdmittedStep admitted_step_preserves_secret_custody_inv
  secretCustody_of_sub_state secretCustody_add_tenant_owner secretCustody_non_disclosure
  actorTenants admittedGrantAs_is_step_or_noop admittedCreateSecret_is_step_or_noop
  actorTenants_empty_iff isSecretCustodian_of_obj isSecretCustodian_of_rtw
  nodes_update_false_preserved tenant_read_false_preserved twoTenantWitness)
open Identity.GrantSets (GrantSet Holder withheldFromNode)

inductive TenantRole where
  | owner
  | administrator
  | member
  deriving DecidableEq, Repr

inductive UserEnrollmentRole where
  | owner
  | member
  deriving DecidableEq, Repr

def UserEnrollmentRole.toTenantRole : UserEnrollmentRole → TenantRole
  | .owner => .owner
  | .member => .member

def TenantRole.acpRelationName : TenantRole → String
  | .owner => "tenant_owner"
  | .administrator => "administrator"
  | .member => "member"

inductive EnrollmentTarget where
  | node (nodeId : String)
  | tenant (tenantId : TenantId) (role : UserEnrollmentRole)
  deriving DecidableEq, Repr

inductive ScopedTuple where
  | nodeAdministrator (nodeId : String)
  | tenantRelation (tenantId : TenantId) (role : TenantRole)
  | nacPermission (name : String)
  deriving DecidableEq, Repr

/-- Non-admin NAC permissions for a tenant owner: matches `tenantMemberNacPermissions`
(zero `add-nac-relation`, zero `delete-nac-relation`, zero `bypass-dac`, so
native DefraDB `GrantSets.admits` refuses any native NAC mutation by a tenant
owner on a sibling tenant). -/
def tenantOwnerNacPermissions : List String :=
  tenantMemberNacPermissions

def derivedTuples : EnrollmentTarget → List ScopedTuple
  | .node nodeId =>
      .nodeAdministrator nodeId ::
        GrantSet.operatorUser.permissions.map ScopedTuple.nacPermission
  | .tenant tenantId .owner =>
      .tenantRelation tenantId .owner ::
        tenantOwnerNacPermissions.map ScopedTuple.nacPermission
  | .tenant tenantId .member =>
      .tenantRelation tenantId .member ::
        tenantMemberNacPermissions.map ScopedTuple.nacPermission

structure Held where
  subject : DID
  tuple : ScopedTuple
  deriving DecidableEq, Repr

structure Receipt where
  request : String
  member : DID
  target : EnrollmentTarget
  tuples : List ScopedTuple
  withdrawn : Bool := false
  deriving DecidableEq, Repr

structure EnrollmentState where
  held : List Held
  receipts : List Receipt
  deriving DecidableEq, Repr

def holds (s : EnrollmentState) (member : DID) (t : ScopedTuple) : Bool :=
  s.held.contains ⟨member, t⟩

def accounts (r : Receipt) (member : DID) (t : ScopedTuple) : Bool :=
  !r.withdrawn && r.member == member && r.tuples.contains t

def accounted (s : EnrollmentState) (member : DID) (t : ScopedTuple) : Bool :=
  s.receipts.any (accounts · member t)

def independent (s : EnrollmentState) (member : DID) (t : ScopedTuple) : Bool :=
  holds s member t && !accounted s member t

def liveReceipt (s : EnrollmentState) (request : String) : Option Receipt :=
  s.receipts.find? (fun r => r.request == request && !r.withdrawn)

def record (s : EnrollmentState) (member : DID) (target : EnrollmentTarget) : List ScopedTuple :=
  (derivedTuples target).filter (fun t => !independent s member t)

def grantIndependent (s : EnrollmentState) (member : DID) (t : ScopedTuple) : EnrollmentState :=
  { s with held := ⟨member, t⟩ :: s.held }

def enroll (s : EnrollmentState) (request : String) (member : DID)
    (target : EnrollmentTarget) : EnrollmentState :=
  if s.receipts.any (·.request == request) then
    s
  else
    let recTuples := record s member target
    let added := (recTuples.filter (fun t => !holds s member t)).map (⟨member, ·⟩)
    { held := s.held ++ added
      receipts := ⟨request, member, target, recTuples, false⟩ :: s.receipts }

def enrollTenant (s : EnrollmentState) (request : String) (member : DID)
    (tenantId : TenantId) (role : UserEnrollmentRole) : EnrollmentState :=
  enroll s request member (.tenant tenantId role)

def withdraw (rs : List Receipt) (request : String) : List Receipt :=
  rs.map (fun r => if r.request == request then { r with withdrawn := true } else r)

def removedBy (s : EnrollmentState) (r : Receipt) (a : Held) : Bool :=
  a.subject == r.member && r.tuples.contains a.tuple &&
    !(withdraw s.receipts r.request).any (accounts · r.member a.tuple)

def revoke (s : EnrollmentState) (request : String) : EnrollmentState :=
  match liveReceipt s request with
  | none => s
  | some r =>
      { held := s.held.filter (fun a => !removedBy s r a)
        receipts := withdraw s.receipts request }

/-! ## Tenant Enrollment Security Theorems -/

theorem tenant_derived_never_contains_node_admin (t : TenantId) (role : UserEnrollmentRole)
    (nodeId : String) :
    ScopedTuple.nodeAdministrator nodeId ∉ derivedTuples (.tenant t role) := by
  cases role <;> simp [derivedTuples, tenantOwnerNacPermissions, tenantMemberNacPermissions,
    GrantSet.permissions]

theorem tenant_derived_never_contains_administrator_role (t : TenantId)
    (role : UserEnrollmentRole) (t' : TenantId) :
    ScopedTuple.tenantRelation t' .administrator ∉ derivedTuples (.tenant t role) := by
  cases role <;> simp [derivedTuples, tenantOwnerNacPermissions, tenantMemberNacPermissions,
    GrantSet.permissions]

theorem tenant_derived_never_contains_withheld (t : TenantId) (role : UserEnrollmentRole)
    (p : String) (hp : p ∈ withheldFromNode) :
    ScopedTuple.nacPermission p ∉ derivedTuples (.tenant t role) := by
  simp only [withheldFromNode, List.mem_cons, List.not_mem_nil, or_false] at hp
  cases role <;>
    rcases hp with rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl <;>
    simp [derivedTuples, tenantOwnerNacPermissions, tenantMemberNacPermissions,
      GrantSet.permissions]

theorem tenant_enrollment_never_grants_node_admin (s : EnrollmentState) (request : String)
    (member a : DID) (t : TenantId) (role : UserEnrollmentRole) (nodeId : String)
    (hBefore : holds s a (.nodeAdministrator nodeId) = false) :
    holds (enrollTenant s request member t role) a (.nodeAdministrator nodeId) = false := by
  unfold enrollTenant enroll
  split
  · exact hBefore
  · rw [Bool.eq_false_iff] at hBefore ⊢
    intro hMem
    simp only [holds, List.contains_iff_mem, List.mem_append] at hMem
    rcases hMem with hOld | hNew
    · exact hBefore (by simpa [holds, List.contains_iff_mem] using hOld)
    · rw [List.mem_map] at hNew
      rcases hNew with ⟨tup, hTupMem, hEq⟩
      have hTupEq : tup = .nodeAdministrator nodeId := by cases hEq; rfl
      rw [hTupEq] at hTupMem
      have hDerMem := (List.mem_filter.mp (List.mem_filter.mp hTupMem).1).1
      exact tenant_derived_never_contains_node_admin t role nodeId hDerMem

theorem tenant_enrollment_never_grants_administrator (s : EnrollmentState) (request : String)
    (member a : DID) (t t' : TenantId) (role : UserEnrollmentRole)
    (hBefore : holds s a (.tenantRelation t' .administrator) = false) :
    holds (enrollTenant s request member t role) a (.tenantRelation t' .administrator) = false := by
  unfold enrollTenant enroll
  split
  · exact hBefore
  · rw [Bool.eq_false_iff] at hBefore ⊢
    intro hMem
    simp only [holds, List.contains_iff_mem, List.mem_append] at hMem
    rcases hMem with hOld | hNew
    · exact hBefore (by simpa [holds, List.contains_iff_mem] using hOld)
    · rw [List.mem_map] at hNew
      rcases hNew with ⟨tup, hTupMem, hEq⟩
      have hTupEq : tup = .tenantRelation t' .administrator := by cases hEq; rfl
      rw [hTupEq] at hTupMem
      have hDerMem := (List.mem_filter.mp (List.mem_filter.mp hTupMem).1).1
      exact tenant_derived_never_contains_administrator_role t role t' hDerMem

theorem tenant_enrollment_never_grants_bypass_dac (s : EnrollmentState) (request : String)
    (member a : DID) (t : TenantId) (role : UserEnrollmentRole) (p : String)
    (hp : p ∈ withheldFromNode)
    (hBefore : holds s a (.nacPermission p) = false) :
    holds (enrollTenant s request member t role) a (.nacPermission p) = false := by
  unfold enrollTenant enroll
  split
  · exact hBefore
  · rw [Bool.eq_false_iff] at hBefore ⊢
    intro hMem
    simp only [holds, List.contains_iff_mem, List.mem_append] at hMem
    rcases hMem with hOld | hNew
    · exact hBefore (by simpa [holds, List.contains_iff_mem] using hOld)
    · rw [List.mem_map] at hNew
      rcases hNew with ⟨tup, hTupMem, hEq⟩
      have hTupEq : tup = .nacPermission p := by cases hEq; rfl
      rw [hTupEq] at hTupMem
      have hDerMem := (List.mem_filter.mp (List.mem_filter.mp hTupMem).1).1
      exact tenant_derived_never_contains_withheld t role p hp hDerMem

theorem tenant_enrollment_stays_within_target_tenant (s : EnrollmentState) (request : String)
    (member a : DID) (tA tB : TenantId) (roleA : UserEnrollmentRole) (roleB : TenantRole)
    (hNe : tB ≠ tA)
    (hBefore : holds s a (.tenantRelation tB roleB) = false) :
    holds (enrollTenant s request member tA roleA) a (.tenantRelation tB roleB) = false := by
  unfold enrollTenant enroll
  split
  · exact hBefore
  · rw [Bool.eq_false_iff] at hBefore ⊢
    intro hMem
    simp only [holds, List.contains_iff_mem, List.mem_append] at hMem
    rcases hMem with hOld | hNew
    · exact hBefore (by simpa [holds, List.contains_iff_mem] using hOld)
    · rw [List.mem_map] at hNew
      rcases hNew with ⟨tup, hTupMem, hEq⟩
      have hTupEq : tup = .tenantRelation tB roleB := by cases hEq; rfl
      rw [hTupEq] at hTupMem
      have hDerMem := (List.mem_filter.mp (List.mem_filter.mp hTupMem).1).1
      cases roleA <;>
        simp [derivedTuples, tenantOwnerNacPermissions, tenantMemberNacPermissions,
          GrantSet.permissions] at hDerMem
      all_goals exact hNe hDerMem.1

private theorem liveReceipt_spec {s : EnrollmentState} {request : String} {r : Receipt}
    (h : liveReceipt s request = some r) :
    r ∈ s.receipts ∧ r.request = request ∧ r.withdrawn = false := by
  unfold liveReceipt at h
  have mem := List.mem_of_find?_eq_some h
  have p := List.find?_some h
  simp only [Bool.and_eq_true, beq_iff_eq, Bool.not_eq_true'] at p
  exact ⟨mem, p.1, p.2⟩

theorem tenant_enrollment_revocation_withdraws_derived (s : EnrollmentState) (request : String)
    (r : Receipt) (live : liveReceipt s request = some r) (t : ScopedTuple)
    (recorded : r.tuples.contains t = true)
    (alone : accounted (revoke s request) r.member t = false) :
    holds (revoke s request) r.member t = false := by
  have ⟨_, req, _⟩ := liveReceipt_spec live
  simp only [revoke, live] at alone ⊢
  simp only [accounted] at alone
  simp only [holds, removedBy, req]
  rw [Bool.eq_false_iff]
  intro hc
  simp only [List.contains_iff_mem, List.mem_filter] at hc
  have hr := hc.2
  simp only [recorded, Bool.true_and, beq_self_eq_true, alone, Bool.not_false,
    Bool.not_true] at hr
  cases hr

/-! ## Joint Receipt + ACP Synchronization State Machine -/

def enrollmentAcpRelation (tenantId : TenantId) (member : DID)
    (role : UserEnrollmentRole) : Relation :=
  ⟨"tenants", tenantId, role.toTenantRole.acpRelationName, .actor member⟩

/-- Default initial NAC store (every DID starts with empty non-admin permissions). -/
def emptyNacStore : DID → Holder := fun _ => ⟨false, []⟩

/-- Combined enrollment-receipt, `tenantPolicy` ACP, AND DefraDB NAC world so
receipt accounting, DAC tuples (including `creator` on private docs), and NAC
permissions evolve atomically under one unified authorization gate! -/
structure JointWorld where
  enroll : EnrollmentState
  acp : State
  nac : DID → Holder := emptyNacStore

/-- Joint tenant enrollment:
1. Refuses any replayed `request` ID (live OR withdrawn!) BEFORE mutating
   either `enroll` or `acp` (prevents conflicting replay from creating an
   unreceipted ACP grant).
2. Requires `tenantActive w.acp hostingNodeId tenantId = true` (suspended
   tenants refuse new enrollments).
3. Checks ACP `linkAllowed` for `approver`.
4. Synchronizes pre-existing direct ACP grants into `enroll.held` before
   recording the receipt, so later revoking this receipt never clobbers a
   pre-existing direct ACP grant!
5. Updates DefraDB NAC via ACP-derived `reactivateTenantNac`! -/
def jointEnrollTenant (w : JointWorld) (hostingNodeId : String) (approver : DID)
    (request : String) (member : DID) (tenantId : TenantId)
    (role : UserEnrollmentRole) : JointWorld :=
  let rel := enrollmentAcpRelation tenantId member role
  let tup := ScopedTuple.tenantRelation tenantId role.toTenantRole
  if w.enroll.receipts.any (·.request == request) then w
  else if !tenantActive w.acp hostingNodeId tenantId then w
  else if linkAllowed 6 w.acp approver rel then
    let hadInAcp := w.acp.relations.contains rel
    let nextAcp :=
      if hadInAcp then w.acp
      else admittedGrantAs hostingNodeId 6 w.acp approver (some tenantId) rel
    if hadInAcp || nextAcp.relations.contains rel then
      let baseEnroll :=
        if hadInAcp then
          if !holds w.enroll member tup then grantIndependent w.enroll member tup else w.enroll
        else
          { w.enroll with held := w.enroll.held.filter (· != ⟨member, tup⟩) }
      let nextEnroll := enrollTenant baseEnroll request member tenantId role
      let nextNac :=
        if hadInAcp then w.nac
        else reactivateTenantNac nextAcp hostingNodeId tenantId w.nac member
      { enroll := nextEnroll, acp := nextAcp, nac := nextNac }
    else w
  else w

/-- Joint node-operator enrollment (`nodes#administrator`): enforces `linkAllowed`
and non-custodian approver, verifies the ACP grant actually took effect before
recording the receipt in `enroll`, and grants ACP tuple! -/
def jointEnrollNode (w : JointWorld) (hostingNodeId : String) (approver : DID)
    (request : String) (member : DID) (nodeId : String) : JointWorld :=
  let rel : Relation := ⟨"nodes", nodeId, "administrator", .actor member⟩
  let tup := ScopedTuple.nodeAdministrator nodeId
  let fresh := !(w.enroll.receipts.any (·.request == request))
  if !isCustodianDid approver && !isCustodianDid member && fresh &&
      linkAllowed 6 w.acp approver rel then
    let hadInAcp := w.acp.relations.contains rel
    let nextAcp :=
      if hadInAcp then w.acp
      else admittedGrantAs hostingNodeId 6 w.acp approver none rel
    if hadInAcp || nextAcp.relations.contains rel then
      let baseEnroll :=
        if hadInAcp && !holds w.enroll member tup then
          { w.enroll with held := ⟨member, tup⟩ :: w.enroll.held }
        else w.enroll
      let nextEnroll := enroll baseEnroll request member (.node nodeId)
      { enroll := nextEnroll, acp := nextAcp, nac := w.nac }
    else w
  else w

/-- Joint tenant & node revocation (full subgraph + `creator` + NAC revocation!):
NO `tenantActive` precondition! A compromised member or node operator can ALWAYS
be revoked while a tenant is suspended so they never resurrect on reactivation.
Checks `!isCustodianDid approver` and `mayManage` for `approver` on the receipt's
ACP relation FIRST; withdraws the receipt in `enroll`, removes the ACP relation
when `holds = false`, AND when the revoked member has NO remaining role in
`tenantId` (`deriveTenantRole = none`), strips ALL of their non-`"parent"`
`.actor` relations across `tenantId`'s subgraph (including `sessions#creator`,
`delivered_requests#creator`, `agent_memory#creator`, `workspaces#creator`,
`mailbox_items#recipient`) AND revokes their DefraDB NAC permissions via
`suspendTenantNac` if they have zero remaining active tenants! -/
def jointRevokeTenant (w : JointWorld) (hostingNodeId : String) (approver : DID)
    (request : String) : JointWorld :=
  match liveReceipt w.enroll request with
  | none => w
  | some r =>
      match r.target with
      | .tenant tenantId role =>
          let rel := enrollmentAcpRelation tenantId r.member role
          let tup := ScopedTuple.tenantRelation tenantId role.toTenantRole
          if !isCustodianDid approver && mayManage 6 w.acp approver rel then
            let nextEnroll := revoke w.enroll request
            if holds nextEnroll r.member tup then
              { w with enroll := nextEnroll }
            else
              let acp1 := admittedRevoke hostingNodeId 6 w.acp approver rel
              let (acp2, nac2) :=
                match deriveTenantRole acp1 tenantId r.member with
                | none =>
                    let stripped := stripMemberRelationsInTenant acp1 tenantId r.member
                    (stripped, suspendTenantNac stripped hostingNodeId w.nac)
                | some _ => (acp1, w.nac)
              { enroll := nextEnroll, acp := acp2, nac := nac2 }
          else w
      | .node nodeId =>
          let rel : Relation := ⟨"nodes", nodeId, "administrator", .actor r.member⟩
          let tup := ScopedTuple.nodeAdministrator nodeId
          if !isCustodianDid approver && mayManage 6 w.acp approver rel then
            let nextEnroll := revoke w.enroll request
            let nextAcp :=
              if holds nextEnroll r.member tup then w.acp
              else admittedRevoke hostingNodeId 6 w.acp approver rel
            { enroll := nextEnroll, acp := nextAcp, nac := w.nac }
          else w

/-- **Theorem (`revoke_always_admissible`):**
Revoking a live tenant enrollment receipt NEVER requires `tenantActive`!
Regardless of whether `tenantActive w.acp hostingNodeId tenantId` is `true` or
`false`, whenever non-custodian `approver` has `mayManage 6 w.acp approver rel = true`:
1. `jointRevokeTenant` marks `request` withdrawn (`liveReceipt = none`), AND
2. if no overlapping receipt or independent grant still holds the tuple,
   `rel` is removed from `acp.relations`! -/
theorem revoke_always_admissible (w : JointWorld) (hostingNodeId : String)
    (approver : DID) (request : String) (r : Receipt) (tenantId : TenantId)
    (role : UserEnrollmentRole)
    (hNotCust : isCustodianDid approver = false)
    (hLive : liveReceipt w.enroll request = some r)
    (hTarget : r.target = .tenant tenantId role)
    (hMgr : mayManage 6 w.acp approver (enrollmentAcpRelation tenantId r.member role) = true) :
    let w' := jointRevokeTenant w hostingNodeId approver request
    let rel := enrollmentAcpRelation tenantId r.member role
    let tup := ScopedTuple.tenantRelation tenantId role.toTenantRole
    w'.enroll = revoke w.enroll request ∧
    (holds w'.enroll r.member tup = false → rel ∉ w'.acp.relations) := by
  have hNotImm : isImmutableRelation (enrollmentAcpRelation tenantId r.member role) = false := by
    cases role <;> simp [isImmutableRelation, isSecretResource, enrollmentAcpRelation,
      UserEnrollmentRole.toTenantRole, TenantRole.acpRelationName]
  dsimp only
  simp only [jointRevokeTenant, hLive, hTarget, hNotCust, Bool.not_false, hMgr, Bool.and_self, ↓reduceIte]
  split
  · rename_i hHolds
    exact ⟨rfl, fun hF => by rw [hF] at hHolds; cases hHolds⟩
  · refine ⟨rfl, fun _ => ?_⟩
    have hGone := Identity.Tenant.admittedRevoke_always_admissible_while_suspended
      hostingNodeId 6 w.acp approver (enrollmentAcpRelation tenantId r.member role) hNotCust hNotImm hMgr
    cases deriveTenantRole (admittedRevoke hostingNodeId 6 w.acp approver
      (enrollmentAcpRelation tenantId r.member role)) tenantId r.member with
    | some _ => exact hGone
    | none =>
      intro hIn
      exact hGone (List.mem_filter.mp hIn).1

/-- **Complete Member Subgraph & NAC Revocation (`joint_revoke_strips_all_member_subgraph_and_nac`):**
When `jointRevokeTenant` removes `r.member`'s last membership role in `tenantId`
(`deriveTenantRole acp1 tenantId r.member = none`), THEN:
1. ZERO non-`"parent"` `.actor r.member` relations remain in `w'.acp.relations`
   on ANY object belonging to `tenantId` (including `sessions#creator`,
   `delivered_requests#creator`, `agent_memory#creator`, `workspaces#creator`,
   `mailbox_items#recipient`!), AND
2. if `r.member` is non-admin, non-node-tier, and has zero remaining active
   tenants in `w'.acp`, DefraDB NAC immediately denies direct HTTP GraphQL
   reads, writes, and live SSE streams! -/
theorem joint_revoke_strips_all_member_subgraph_and_nac (w : JointWorld)
    (hostingNodeId : String) (approver : DID) (request : String) (r : Receipt)
    (tenantId : TenantId) (role : UserEnrollmentRole)
    (hNotCust : isCustodianDid approver = false)
    (hLive : liveReceipt w.enroll request = some r)
    (hTarget : r.target = .tenant tenantId role)
    (hMgr : mayManage 6 w.acp approver (enrollmentAcpRelation tenantId r.member role) = true)
    (hNoHold : holds (revoke w.enroll request) r.member
      (ScopedTuple.tenantRelation tenantId role.toTenantRole) = false)
    (hLastRole : deriveTenantRole
      (admittedRevoke hostingNodeId 6 w.acp approver (enrollmentAcpRelation tenantId r.member role))
      tenantId r.member = none) :
    let w' := jointRevokeTenant w hostingNodeId approver request
    (∀ f ∈ w'.acp.relations, f.relation ≠ "parent" → f.subject = .actor r.member →
      resolveOwningTenant 6
        (admittedRevoke hostingNodeId 6 w.acp approver (enrollmentAcpRelation tenantId r.member role))
        f.resource f.id ≠ some tenantId) ∧
    ((w.nac r.member).admin = false →
      isNodeTierActor w'.acp hostingNodeId r.member = false →
      hasAnyActiveTenant w'.acp hostingNodeId r.member = false →
      nacPermitsGraphqlRead (w'.nac r.member) = false ∧
      nacPermitsGraphqlWrite (w'.nac r.member) = false ∧
      sseStreamRemainsOpen (w'.nac r.member) = false) := by
  dsimp only
  simp only [jointRevokeTenant, hLive, hTarget, hNotCust, Bool.not_false, hMgr, Bool.and_self,
    ↓reduceIte, hNoHold, Bool.false_eq_true, hLastRole]
  refine ⟨?_, ?_⟩
  · intro f hf hNotPar hSubj hOwn
    have hPred := (List.mem_filter.mp hf).2
    have hBne : (f.relation != "parent") = true := bne_iff_ne.mpr hNotPar
    have hSubjSelf : (Identity.Household.Subject.actor r.member == Identity.Household.Subject.actor r.member) = true := by
      show (r.member == r.member) = true; simp
    simp [hBne, hSubj, hSubjSelf, hOwn] at hPred
  · intro hNoAdmin hNotNode hNoActive
    exact Identity.Tenant.suspend_tenant_nac_blocks_http_and_sse
      (stripMemberRelationsInTenant
        (admittedRevoke hostingNodeId 6 w.acp approver (enrollmentAcpRelation tenantId r.member role))
        tenantId r.member)
      hostingNodeId w.nac r.member hNoAdmin hNotNode hNoActive

/-- An unauthorized approver changes NEITHER enrollment receipts NOR ACP state. -/
theorem unauthorized_approver_joint_enroll_is_noop (w : JointWorld)
    (hostingNodeId : String) (approver : DID)
    (request : String) (member : DID) (tenantId : TenantId) (role : UserEnrollmentRole)
    (hDenied : linkAllowed 6 w.acp approver (enrollmentAcpRelation tenantId member role) = false) :
    jointEnrollTenant w hostingNodeId approver request member tenantId role = w := by
  unfold jointEnrollTenant
  split
  · rfl
  · split
    · rfl
    · simp [hDenied]

/-- A suspended tenant refuses all new enrollments (neither receipts nor ACP change). -/
theorem suspended_tenant_joint_enroll_is_noop (w : JointWorld)
    (hostingNodeId : String) (approver : DID)
    (request : String) (member : DID) (tenantId : TenantId) (role : UserEnrollmentRole)
    (hSusp : tenantActive w.acp hostingNodeId tenantId = false) :
    jointEnrollTenant w hostingNodeId approver request member tenantId role = w := by
  unfold jointEnrollTenant
  split
  · rfl
  · simp [hSusp]

/-- **Replay Safety (`replay_request_is_noop_for_live_and_withdrawn_receipts`):**
Replaying ANY existing `request` ID (whether live OR withdrawn, and even with a
conflicting `member` or `role`) leaves BOTH `w.enroll` AND `w.acp` completely
unchanged — preventing any unreceipted ACP grant. -/
theorem replay_request_is_noop_for_live_and_withdrawn_receipts (w : JointWorld)
    (hostingNodeId : String) (approver : DID)
    (request : String) (member : DID) (tenantId : TenantId) (role : UserEnrollmentRole)
    (hSeen : w.enroll.receipts.any (·.request == request) = true) :
    jointEnrollTenant w hostingNodeId approver request member tenantId role = w := by
  simp [jointEnrollTenant, hSeen]

private theorem subject_eq_of_beq {s₁ s₂ : Identity.Household.Subject}
    (h : (s₁ == s₂) = true) : s₁ = s₂ := by
  cases s₁ with
  | wildcard => cases s₂ <;> first | rfl | cases h
  | actor a₁ =>
    cases s₂ with
    | actor a₂ =>
      change (a₁ == a₂) = true at h
      rw [beq_iff_eq] at h; rw [h]
    | _ => cases h
  | object r₁ i₁ =>
    cases s₂ with
    | object r₂ i₂ =>
      change (r₁ == r₂ && i₁ == i₂) = true at h
      simp only [Bool.and_eq_true, beq_iff_eq] at h
      rw [h.1, h.2]
    | _ => cases h
  | entitySet r₁ i₁ n₁ =>
    cases s₂ with
    | entitySet r₂ i₂ n₂ =>
      change (r₁ == r₂ && (i₁ == i₂ && n₁ == n₂)) = true at h
      simp only [Bool.and_eq_true, beq_iff_eq] at h
      rw [h.1, h.2.1, h.2.2]
    | _ => cases h

private theorem relation_eq_of_beq {r₁ r₂ : Relation} (h : (r₁ == r₂) = true) : r₁ = r₂ := by
  rcases r₁ with ⟨a₁, b₁, c₁, s₁⟩
  rcases r₂ with ⟨a₂, b₂, c₂, s₂⟩
  change (a₁ == a₂ && (b₁ == b₂ && (c₁ == c₂ && (s₁ == s₂)))) = true at h
  simp only [Bool.and_eq_true, beq_iff_eq] at h
  rcases h with ⟨rfl, rfl, rfl, hS⟩
  rw [subject_eq_of_beq hS]

private theorem mem_of_contains_relation {l : List Relation} {r : Relation}
    (h : l.contains r = true) : r ∈ l := by
  induction l with
  | nil => cases h
  | cons x xs ih =>
    simp only [List.contains, List.elem] at h
    cases hEq : (r == x) with
    | true => exact (relation_eq_of_beq hEq) ▸ List.mem_cons_self _ _
    | false =>
      rw [hEq] at h
      exact List.mem_cons_of_mem _ (ih h)

/-- **No Receipt Without ACP Grant (`jointEnrollTenant_receipt_implies_acp`):**
Whenever `jointEnrollTenant` records a fresh live receipt for `request`, the
corresponding `enrollmentAcpRelation` is GUARANTEED to be present in `w'.acp.relations`
(e.g., a custodian `approver` or failed `admittedGrant` can NEVER create a
divergent receipt without an ACP tuple!). -/
theorem jointEnrollTenant_receipt_implies_acp (w : JointWorld) (hostingNodeId : String)
    (approver : DID) (request : String) (member : DID) (tenantId : TenantId)
    (role : UserEnrollmentRole)
    (hFresh : w.enroll.receipts.any (·.request == request) = false)
    (hLive : (liveReceipt (jointEnrollTenant w hostingNodeId approver request member tenantId role).enroll request).isSome = true) :
    enrollmentAcpRelation tenantId member role ∈
      (jointEnrollTenant w hostingNodeId approver request member tenantId role).acp.relations := by
  have hNoLiveW : (liveReceipt w.enroll request).isSome = false := by
    unfold liveReceipt
    cases hF : w.enroll.receipts.find? (fun r => r.request == request && !r.withdrawn) with
    | none => rfl
    | some r =>
      have hMem := List.mem_of_find?_eq_some hF
      have hP := List.find?_some hF
      simp only [Bool.and_eq_true, beq_iff_eq] at hP
      simp only [List.any_eq_false] at hFresh
      have hBad := hFresh r hMem
      simp [hP.1] at hBad
  unfold jointEnrollTenant at hLive ⊢
  dsimp only at hLive ⊢
  simp only [hFresh, Bool.false_eq_true, ↓reduceIte] at hLive ⊢
  by_cases hAct : tenantActive w.acp hostingNodeId tenantId = true
  · simp only [hAct, Bool.not_true, Bool.false_eq_true, ↓reduceIte] at hLive ⊢
    by_cases hLink : linkAllowed 6 w.acp approver (enrollmentAcpRelation tenantId member role) = true
    · simp only [hLink, ↓reduceIte] at hLive ⊢
      by_cases hHad : w.acp.relations.contains (enrollmentAcpRelation tenantId member role) = true
      · simp only [hHad, Bool.true_or, ↓reduceIte]
        exact mem_of_contains_relation hHad
      · have hHadF : w.acp.relations.contains (enrollmentAcpRelation tenantId member role) = false :=
          Bool.eq_false_iff.mpr hHad
        simp only [hHadF, Bool.false_eq_true, Bool.false_or, ↓reduceIte] at hLive ⊢
        by_cases hNext : (admittedGrantAs hostingNodeId 6 w.acp approver (some tenantId)
            (enrollmentAcpRelation tenantId member role)).relations.contains
            (enrollmentAcpRelation tenantId member role) = true
        · simp only [hNext, ↓reduceIte]
          exact mem_of_contains_relation hNext
        · have hNextF : (admittedGrantAs hostingNodeId 6 w.acp approver (some tenantId)
              (enrollmentAcpRelation tenantId member role)).relations.contains
              (enrollmentAcpRelation tenantId member role) = false := Bool.eq_false_iff.mpr hNext
          simp only [hNextF, Bool.false_eq_true, ↓reduceIte] at hLive
          rw [hNoLiveW] at hLive; cases hLive
    · have hLinkF : linkAllowed 6 w.acp approver (enrollmentAcpRelation tenantId member role) = false :=
        Bool.eq_false_iff.mpr hLink
      simp only [hLinkF, Bool.false_eq_true, ↓reduceIte] at hLive
      rw [hNoLiveW] at hLive; cases hLive
  · have hActF : tenantActive w.acp hostingNodeId tenantId = false := Bool.eq_false_iff.mpr hAct
    simp only [hActF, Bool.not_false, ↓reduceIte] at hLive
    rw [hNoLiveW] at hLive; cases hLive

/-- **Pre-Existing ACP Grant Preservation (`joint_revoke_preserves_preexisting_acp_grant`):**
If `member` ALREADY held `enrollmentAcpRelation tenantId member role` directly
in `w.acp.relations` prior to `jointEnrollTenant` (not accounted for by a prior
enrollment receipt), then enrolling and later revoking `request` NEVER deletes
that pre-existing direct ACP grant! -/
theorem joint_revoke_preserves_preexisting_acp_grant (w : JointWorld)
    (hostingNodeId : String) (approver : DID) (request : String)
    (member : DID) (tenantId : TenantId) (role : UserEnrollmentRole)
    (hFresh : w.enroll.receipts.any (·.request == request) = false)
    (hActive : tenantActive w.acp hostingNodeId tenantId = true)
    (hLink : linkAllowed 6 w.acp approver (enrollmentAcpRelation tenantId member role) = true)
    (hPre : w.acp.relations.contains (enrollmentAcpRelation tenantId member role) = true)
    (hDirect : accounted w.enroll member (ScopedTuple.tenantRelation tenantId role.toTenantRole) = false) :
    let w1 := jointEnrollTenant w hostingNodeId approver request member tenantId role
    let w2 := jointRevokeTenant w1 hostingNodeId approver request
    w2.acp = w.acp := by
  let tup := ScopedTuple.tenantRelation tenantId role.toTenantRole
  let baseEnroll :=
    if !holds w.enroll member tup then grantIndependent w.enroll member tup else w.enroll
  have hBaseHolds : holds baseEnroll member tup = true := by
    dsimp only [baseEnroll]
    by_cases hH : holds w.enroll member tup = true
    · simp [hH]
    · simp only [Bool.not_eq_true] at hH
      have hNotMem : (⟨member, tup⟩ : Held) ∉ w.enroll.held := by simpa [holds] using hH
      simp [holds, grantIndependent, hNotMem]
  have hBaseReceipts : baseEnroll.receipts = w.enroll.receipts := by
    dsimp only [baseEnroll]; split <;> rfl
  have hBaseIndep : independent baseEnroll member tup = true := by
    unfold independent
    rw [hBaseHolds]
    have hAcc : accounted baseEnroll member tup = false := by
      unfold accounted
      rw [hBaseReceipts]
      exact hDirect
    simp [hAcc]
  have hNotInRec : (record baseEnroll member (.tenant tenantId role)).contains tup = false := by
    simp [record, hBaseIndep]
  have hFreshBase : baseEnroll.receipts.any (·.request == request) = false := by
    rw [hBaseReceipts]; exact hFresh
  let recTuples := record baseEnroll member (.tenant tenantId role)
  let rNew : Receipt := ⟨request, member, .tenant tenantId role, recTuples, false⟩
  have hEnrolled : enrollTenant baseEnroll request member tenantId role =
      { held := baseEnroll.held ++ (recTuples.filter (fun t => !holds baseEnroll member t)).map (⟨member, ·⟩)
        receipts := rNew :: baseEnroll.receipts } := by
    simp [enrollTenant, enroll, hFreshBase, recTuples, rNew]
  have hLive : liveReceipt (enrollTenant baseEnroll request member tenantId role) request = some rNew := by
    rw [hEnrolled]
    simp [liveReceipt, rNew]
  have hBaseMem : (⟨member, tup⟩ : Held) ∈ baseEnroll.held := by
    simpa [holds] using hBaseHolds
  have hNotMemRec : tup ∉ record baseEnroll member (.tenant tenantId role) := by
    simpa using hNotInRec
  have hHoldAfter : holds (revoke (enrollTenant baseEnroll request member tenantId role) request) member tup = true := by
    rw [revoke, hLive, hEnrolled]
    simp [holds, removedBy, rNew, recTuples, hNotMemRec, hBaseMem]
  dsimp only
  simp only [jointEnrollTenant, hFresh, Bool.false_eq_true, ↓reduceIte, hActive, Bool.not_true,
    hLink, hPre, Bool.true_or, Bool.true_and]
  show (jointRevokeTenant
      { enroll := enrollTenant baseEnroll request member tenantId role, acp := w.acp, nac := w.nac }
      hostingNodeId approver request).acp = w.acp
  simp only [jointRevokeTenant, hLive, rNew]
  split
  · simp [hHoldAfter]
  · rfl

/-- Overlapping two-receipt synchronization + replay + suspension + pre-existing
ACP grant preservation + **Opus N1 creator & NAC revocation witness** on the
legally reachable `twoTenantWitness`! -/
theorem joint_two_receipt_overlap_stays_in_sync :
    let nac0 : DID → Holder := fun d =>
      if d == "eng-a" then recipientHolder .tenantEngineer
      else if d == "node-admin" then recipientHolder .adminUser
      else recipientHolder .tenantMember
    let w0 : JointWorld := ⟨⟨[], []⟩, Identity.Tenant.twoTenantWitness, nac0⟩
    let wDenied := jointEnrollTenant w0 "node-1" "user-b" "req-forged" "co-owner-a" "tenant-a" .owner
    let w1 := jointEnrollTenant w0 "node-1" "user-a" "req-1" "co-owner-a" "tenant-a" .owner
    -- Opus N1 exact counterexample: co-owner-a creates sess-x under eng-a, then user-a revokes co-owner-a!
    let w1WithSess : JointWorld :=
      { w1 with acp := admittedCreate "node-1" w1.acp "co-owner-a" "sessions" "sess-x" "tenant_agents" "eng-a" }
    let w1RevokedWithSess := jointRevokeTenant w1WithSess "node-1" "user-a" "req-1"
    let wReplayLive := jointEnrollTenant w1 "node-1" "user-a" "req-1" "attacker" "tenant-a" .owner
    let w2 := jointEnrollTenant w1 "node-1" "user-a" "req-2" "co-owner-a" "tenant-a" .owner
    let w3 := jointRevokeTenant w2 "node-1" "user-a" "req-1"
    let wReplayWithdrawn := jointEnrollTenant w3 "node-1" "user-a" "req-1" "attacker" "tenant-a" .owner
    let w4 := jointRevokeTenant w3 "node-1" "user-a" "req-2"
    let wPre1 := jointEnrollTenant w0 "node-1" "user-a" "req-pre" "member-a" "tenant-a" .member
    let wPre2 := jointRevokeTenant wPre1 "node-1" "user-a" "req-pre"
    let wPreDirectRevoked : JointWorld :=
      { enroll := wPre2.enroll
        acp := admittedRevoke "node-1" 6 wPre2.acp "user-a" (enrollmentAcpRelation "tenant-a" "member-a" .member)
        nac := wPre2.nac }
    let wPreReenroll := jointEnrollTenant wPreDirectRevoked "node-1" "user-a" "req-pre-2" "member-a" "tenant-a" .member
    let wPreReRevoke := jointRevokeTenant wPreReenroll "node-1" "user-a" "req-pre-2"
    let wSusp : JointWorld := ⟨⟨[], []⟩, admittedDelete "node-1" 6 Identity.Tenant.twoTenantWitness
      "node-admin" "tenant_registrations" "tenant-a", nac0⟩
    let wAfterSusp := jointEnrollTenant wSusp "node-1" "user-a" "req-after-susp" "co-owner-a" "tenant-a" .owner
    let wEnrolledThenSusp : JointWorld :=
      { w1 with acp := admittedDelete "node-1" 6 w1.acp "node-admin" "tenant_registrations" "tenant-a" }
    let wRevokedWhileSusp := jointRevokeTenant wEnrolledThenSusp "node-1" "user-a" "req-1"
    let wReactivated : JointWorld :=
      { wRevokedWhileSusp with
        acp := admittedCreate "node-1" wRevokedWhileSusp.acp "node-admin"
          "tenant_registrations" "tenant-a" "nodes" "node-1" }
    holds wDenied.enroll "co-owner-a" (.tenantRelation "tenant-a" .owner) = false ∧
    allowed 6 wDenied.acp "co-owner-a" "tenants" "tenant-a" "tenant_owner" = false ∧
    -- Opus N1 counterexample CLOSED: co-owner-a reads/updates sess-x before revoke, ZERO raw allowed + ZERO NAC after!
    allowed 6 w1WithSess.acp "co-owner-a" "sessions" "sess-x" "read" = true ∧
    allowed 6 w1RevokedWithSess.acp "co-owner-a" "sessions" "sess-x" "read" = false ∧
    allowed 6 w1RevokedWithSess.acp "co-owner-a" "sessions" "sess-x" "update" = false ∧
    allowed 6 w1RevokedWithSess.acp "co-owner-a" "sessions" "sess-x" "delete" = false ∧
    nacPermitsGraphqlRead (w1RevokedWithSess.nac "co-owner-a") = false ∧
    nacPermitsGraphqlWrite (w1RevokedWithSess.nac "co-owner-a") = false ∧
    allowed 6 wReplayLive.acp "attacker" "tenants" "tenant-a" "tenant_owner" = false ∧
    allowed 6 wReplayWithdrawn.acp "attacker" "tenants" "tenant-a" "tenant_owner" = false ∧
    holds w2.enroll "co-owner-a" (.tenantRelation "tenant-a" .owner) = true ∧
    allowed 6 w2.acp "co-owner-a" "tenants" "tenant-a" "tenant_owner" = true ∧
    holds w3.enroll "co-owner-a" (.tenantRelation "tenant-a" .owner) = true ∧
    allowed 6 w3.acp "co-owner-a" "tenants" "tenant-a" "tenant_owner" = true ∧
    holds w4.enroll "co-owner-a" (.tenantRelation "tenant-a" .owner) = false ∧
    allowed 6 w4.acp "co-owner-a" "tenants" "tenant-a" "tenant_owner" = false ∧
    allowed 6 w4.acp "co-owner-a" "tenant_secret_configuration" "secret-a" "read" = false ∧
    allowed 6 wPre2.acp "member-a" "tenants" "tenant-a" "member" = true ∧
    allowed 6 wPreDirectRevoked.acp "member-a" "tenants" "tenant-a" "member" = false ∧
    allowed 6 wPreReenroll.acp "member-a" "tenants" "tenant-a" "member" = true ∧
    allowed 6 wPreReRevoke.acp "member-a" "tenants" "tenant-a" "member" = false ∧
    holds wPreReRevoke.enroll "member-a" (.tenantRelation "tenant-a" .member) = false ∧
    allowed 6 wAfterSusp.acp "co-owner-a" "tenants" "tenant-a" "tenant_owner" = false ∧
    holds wRevokedWhileSusp.enroll "co-owner-a" (.tenantRelation "tenant-a" .owner) = false ∧
    allowed 6 wRevokedWhileSusp.acp "co-owner-a" "tenants" "tenant-a" "tenant_owner" = false ∧
    tenantActive wReactivated.acp "node-1" "tenant-a" = true ∧
    allowed 6 wReactivated.acp "co-owner-a" "tenants" "tenant-a" "tenant_owner" = false ∧
    effectiveTenantAllowed wReactivated.acp "node-1" 6 "co-owner-a" "tenants" "tenant-a" "read" = false := by
  decide

/-! ## Multi-Step Crash-Recoverable Approval, Grant, Withdrawal & Cleanup -/

/-- Durable pending approval staged before the ACP grant commits (models the
separate approval vs runtime grant step across crash/retry/suspension). -/
structure PendingApproval where
  request : String
  approver : DID
  member : DID
  target : EnrollmentTarget
  deriving DecidableEq, Repr

/-- Durable pending ACP withdrawal staged when a receipt is withdrawn, to be
drained idempotently across crashes, retries, and before reactivation. Covers
BOTH `.tenant` and `.node` enrollment targets. -/
structure PendingWithdrawal where
  request : String
  approver : DID
  member : DID
  target : EnrollmentTarget
  deriving DecidableEq, Repr

/-- Single unified multi-tenant lifecycle state combining enrollment receipts,
live DefraDB ACP, DefraDB NAC, quarantined DAC relations for suspended tenants,
staged approvals, pending withdrawals, and cancellation tombstones. -/
structure StagedWorld where
  joint : JointWorld
  quarantinedRelations : List Relation := []
  pendingApprovals : List PendingApproval := []
  pendingWithdrawals : List PendingWithdrawal := []
  cancelledRequestIds : List String := []

def targetAcpRelation (member : DID) : EnrollmentTarget → Relation
  | .tenant tenantId role => enrollmentAcpRelation tenantId member role
  | .node nodeId => ⟨"nodes", nodeId, "administrator", .actor member⟩

def targetScopedTuple : EnrollmentTarget → ScopedTuple
  | .tenant tenantId role => ScopedTuple.tenantRelation tenantId role.toTenantRole
  | .node nodeId => ScopedTuple.nodeAdministrator nodeId

def hasPendingWithdrawalFor (sw : StagedWorld) (member : DID) (target : EnrollmentTarget) : Bool :=
  sw.pendingWithdrawals.any (fun pw => pw.member == member && pw.target == target)

/-- Whether `actor` has ANY pending withdrawal in the same tenant or node
(prevents a withdrawn approver from approving/committing new owners before
cleanup removes their tuple!). -/
def hasPendingWithdrawalForActor (sw : StagedWorld) (actor : DID) (target : EnrollmentTarget) : Bool :=
  sw.pendingWithdrawals.any fun pw =>
    pw.member == actor &&
    match pw.target, target with
    | .tenant t1 _, .tenant t2 _ => t1 == t2
    | .node n1, .node n2 => n1 == n2
    | _, _ => false

/-- Combined live + quarantined ACP view used strictly to verify withdrawal
authority while a tenant is natively suspended. -/
def combinedAcp (sw : StagedWorld) : State :=
  { sw.joint.acp with relations := sw.joint.acp.relations ++ sw.quarantinedRelations }

/-- Authorization predicate for `cleanupWithdrawalStep`:
- Standard path (`custodianOperator = none`): requires non-custodian
  `pw.approver` holding `mayManage 6 comb pw.approver rel`.
- Node-operator custodian cleanup (`custodianOperator = some op`): requires
  non-custodian `op` holding `nodes#delete` on `hostingNodeId` AND, for a
  `.tenant t _` withdrawal, requires `t` to be suspended on `hostingNodeId`
  (`!tenantActive acp hostingNodeId t && tenantNodeId acp t == some hostingNodeId`)
  and `rel` to belong to `t`! An unauthorized actor (e.g. `member-b`) or an
  active tenant NEVER passes custodian cleanup! -/
def cleanupWithdrawalAuthorized (hostingNodeId : String) (custodianOperator : Option DID)
    (acp : State) (qRels : List Relation) (pw : PendingWithdrawal) : Bool :=
  let rel := targetAcpRelation pw.member pw.target
  let comb : State := { acp with relations := acp.relations ++ qRels }
  match custodianOperator with
  | some op =>
      !isCustodianDid op &&
      allowed 6 acp op "nodes" hostingNodeId "delete" &&
      match pw.target with
      | .tenant t _ =>
          !tenantActive acp hostingNodeId t &&
          tenantNodeId acp t == some hostingNodeId &&
          resolveOwningTenant 6 comb rel.resource rel.id == some t
      | .node _ => mayManage 6 comb pw.approver rel
  | none =>
      !isCustodianDid pw.approver && mayManage 6 comb pw.approver rel

/-- Step 4 (Unified withdrawal cleanup across BOTH live ACP AND
`quarantinedRelations` + full member subgraph `creator` stripping + NAC update!
NO `tenantActive` precondition, idempotent on crash/retry, NEVER drops failed
withdrawals or quarantined tuples!):
1. Removes `rel` from BOTH `acp.relations` and `qRels` when authorized.
2. For `.tenant t _`: if `pw.member` has NO remaining role in `t` across live
   ACP + quarantine (`deriveTenantRole = none`), strips ALL non-`"parent"`
   `.actor pw.member` relations on objects belonging to `t` (including
   `sessions#creator`, `delivered_requests#creator`, etc.) from BOTH live ACP
   AND `qRels`!
3. If `holds = false` AND `rel` STILL exists in EITHER `acp.relations` OR
   `qRels`, the withdrawal is **RETAINED** in `pendingWithdrawals`! -/
def cleanupWithdrawalStep (enrollState : EnrollmentState) (hostingNodeId : String)
    (custodianOperator : Option DID)
    (acc : State × List Relation × List PendingWithdrawal) (pw : PendingWithdrawal) :
    State × List Relation × List PendingWithdrawal :=
  let (acp, qRels, rem) := acc
  let rel := targetAcpRelation pw.member pw.target
  let tup := targetScopedTuple pw.target
  if holds enrollState pw.member tup then
    (acp, qRels, rem)
  else
    let (acp', qRels') :=
      if rel.relation != "parent" &&
          cleanupWithdrawalAuthorized hostingNodeId custodianOperator acp qRels pw then
        let acp1 : State := { acp with relations := acp.relations.filter (· != rel) }
        let q1 := qRels.filter (· != rel)
        match pw.target with
        | .tenant t _ =>
            let combAfter : State := { acp1 with relations := acp1.relations ++ q1 }
            match deriveTenantRole combAfter t pw.member with
            | none =>
                let strippedLive := stripMemberRelationsInTenant acp1 t pw.member
                let strippedQ := q1.filter fun f =>
                  !(f.relation != "parent" && f.subject == .actor pw.member &&
                    (resolveOwningTenant 6 combAfter f.resource f.id == some t ||
                      (f.resource == "shared_inference_backends" && f.relation == "uses")))
                (strippedLive, strippedQ)
            | some _ => (acp1, q1)
        | .node _ => (acp1, q1)
      else (acp, qRels)
    let rem' :=
      if acp'.relations.contains rel || qRels'.contains rel then pw :: rem else rem
    (acp', qRels', rem')

def completeWithdrawalCleanup (sw : StagedWorld) (hostingNodeId : String)
    (custodianOperator : Option DID := none) : StagedWorld :=
  let (nextAcp, nextQ, remaining) :=
    sw.pendingWithdrawals.foldl
      (cleanupWithdrawalStep sw.joint.enroll hostingNodeId custodianOperator)
      (sw.joint.acp, sw.quarantinedRelations, [])
  let nextNac := suspendTenantNac nextAcp hostingNodeId sw.joint.nac
  { sw with
    joint := { sw.joint with acp := nextAcp, nac := nextNac }
    quarantinedRelations := nextQ
    pendingWithdrawals := remaining.reverse }

/-- Step 1 (Approval): durably stages an enrollment approval when:
- `request` is fresh (not in receipts, pending approvals, OR `cancelledRequestIds` tombstones!),
- NO pending withdrawal is outstanding for `(member, target)` AND NO pending
  withdrawal is outstanding for `approver` in the same tenant/node!
- the target tenant is active (for `.tenant`), and non-custodian `approver` passes `linkAllowed`. -/
def stageApproval (sw : StagedWorld) (hostingNodeId : String) (approver : DID)
    (request : String) (member : DID) (target : EnrollmentTarget) : StagedWorld :=
  let rel := targetAcpRelation member target
  let targetActive := match target with
    | .tenant tenantId _ => tenantActive sw.joint.acp hostingNodeId tenantId
    | .node _ => true
  if isCustodianDid approver || isCustodianDid member ||
      sw.joint.enroll.receipts.any (·.request == request) ||
      sw.pendingApprovals.any (·.request == request) ||
      sw.cancelledRequestIds.contains request ||
      hasPendingWithdrawalFor sw member target ||
      hasPendingWithdrawalForActor sw approver target then sw
  else if targetActive && linkAllowed 6 sw.joint.acp approver rel then
    { sw with pendingApprovals := ⟨request, approver, member, target⟩ :: sw.pendingApprovals }
  else sw

/-- Step 2 (Grant commit / crash retry): refuses if a pending withdrawal is
outstanding for `(pa.member, pa.target)` OR for `pa.approver`; otherwise commits
BOTH `.tenant` AND `.node` approvals cleanly into `joint`! -/
def commitApprovalGrant (sw : StagedWorld) (hostingNodeId : String) (request : String) : StagedWorld :=
  match sw.pendingApprovals.find? (·.request == request) with
  | none => sw
  | some pa =>
      let rest := sw.pendingApprovals.filter (·.request != request)
      if hasPendingWithdrawalFor sw pa.member pa.target ||
          hasPendingWithdrawalForActor sw pa.approver pa.target ||
          sw.cancelledRequestIds.contains request then
        { sw with
          pendingApprovals := rest
          cancelledRequestIds := request :: sw.cancelledRequestIds }
      else
        match pa.target with
        | .tenant tenantId role =>
            let nextJoint := jointEnrollTenant sw.joint hostingNodeId pa.approver
              pa.request pa.member tenantId role
            { sw with joint := nextJoint, pendingApprovals := rest }
        | .node nodeId =>
            let nextJoint := jointEnrollNode sw.joint hostingNodeId pa.approver
              pa.request pa.member nodeId
            { sw with joint := nextJoint, pendingApprovals := rest }

/-- Step 3 (Authorized receipt OR staged-approval withdrawal — NO `tenantActive`
precondition!):
- Authorizes `approver` BEFORE mutating EITHER `pendingApprovals` OR `enroll`/
  `pendingWithdrawals` (an unrelated actor like `member-b` is a COMPLETE NO-OP!).
- Cancelling a staged approval records `request` in `cancelledRequestIds` so it
  can NEVER be replayed with the same request ID!
- Works on BOTH `.tenant` and `.node` receipts, EVEN while natively suspended
  (authorizing against `combinedAcp sw`)! -/
def stageWithdrawal (sw : StagedWorld) (approver : DID) (request : String) : StagedWorld :=
  if isCustodianDid approver then sw
  else
    let comb := combinedAcp sw
    match liveReceipt sw.joint.enroll request with
    | some r =>
        let rel := targetAcpRelation r.member r.target
        let tup := targetScopedTuple r.target
        if !hasPendingWithdrawalForActor sw approver r.target &&
            mayManage 6 comb approver rel then
          let nextEnroll := revoke sw.joint.enroll request
          let nextPending :=
            if holds nextEnroll r.member tup then sw.pendingWithdrawals
            else ⟨request, approver, r.member, r.target⟩ :: sw.pendingWithdrawals
          { sw with
            joint := { sw.joint with enroll := nextEnroll }
            pendingApprovals := sw.pendingApprovals.filter (·.request != request)
            pendingWithdrawals := nextPending
            cancelledRequestIds := request :: sw.cancelledRequestIds }
        else sw
    | none =>
        match sw.pendingApprovals.find? (·.request == request) with
        | none => sw
        | some pa =>
            let rel := targetAcpRelation pa.member pa.target
            if !hasPendingWithdrawalForActor sw approver pa.target &&
                (approver == pa.approver || mayManage 6 comb approver rel) then
              { sw with
                pendingApprovals := sw.pendingApprovals.filter (·.request != request)
                cancelledRequestIds := request :: sw.cancelledRequestIds }
            else sw

/-- **Pending-Withdrawal Actor Exclusion (`withdrawn_actor_cannot_stage_approval_or_withdrawal`):**
Once `actor` has a pending withdrawal in a tenant or node (`hasPendingWithdrawalForActor = true`),
`actor` can NEITHER stage a new approval NOR withdraw another principal's receipt or approval
in that tenant or node! -/
theorem withdrawn_actor_cannot_stage_approval_or_withdrawal (sw : StagedWorld)
    (hostingNodeId : String) (actor : DID) (request : String) (member : DID)
    (target : EnrollmentTarget)
    (hWithdrawn : hasPendingWithdrawalForActor sw actor target = true) :
    stageApproval sw hostingNodeId actor request member target = sw ∧
    (∀ r, liveReceipt sw.joint.enroll request = some r → r.target = target →
      stageWithdrawal sw actor request = sw) ∧
    (∀ pa, liveReceipt sw.joint.enroll request = none →
      sw.pendingApprovals.find? (·.request == request) = some pa → pa.target = target →
      stageWithdrawal sw actor request = sw) := by
  refine ⟨?_, ?_, ?_⟩
  · simp [stageApproval, hWithdrawn]
  · intro r hLive hTarg
    unfold stageWithdrawal
    split
    · rfl
    · simp [hLive, hTarg, hWithdrawn]
  · intro pa hNoLive hFind hTarg
    unfold stageWithdrawal
    split
    · rfl
    · simp [hNoLive, hFind, hTarg, hWithdrawn]

/-- Step 5 (Unified native ACP + Quarantine + NAC suspension):
FIRST verifies `tenantActive`, `tenantNodeId == some hostingNodeId`, and
`deletePermitted ... nodeOp "tenant_registrations" tenantId` (unauthorized actor
or wrong `hostingNodeId` is a COMPLETE NO-OP — never quarantines tuples, never
revokes NAC, never purges another tenant's approvals!).
Then:
1. Deletes `tenant_registrations` `tenantId`.
2. Quarantines tenant DAC relations + `shared_inference_backends#uses` via
   `suspendTenantAcpRelations` into `quarantinedRelations` (so EVEN RAW DefraDB
   `allowed` immediately denies active sibling tenants and multi-tenant owners!).
3. Revokes DefraDB NAC (`read-document`, `update-document`, `delete-document`,
   etc.) via `suspendTenantNac` for every non-node-tier DID with zero remaining
   active tenants (blocking direct HTTP GraphQL & live SSE `ShutdownStreams`!).
4. Purges uncommitted `pendingApprovals` for `tenantId` with tombstones! -/
def suspendTenantStaged (sw : StagedWorld) (hostingNodeId : String) (nodeOp : DID)
    (tenantId : TenantId) : StagedWorld :=
  if tenantActive sw.joint.acp hostingNodeId tenantId &&
      tenantNodeId sw.joint.acp tenantId == some hostingNodeId &&
      deletePermitted hostingNodeId 6 sw.joint.acp nodeOp "tenant_registrations" tenantId then
    let sRegDeleted := admittedDelete hostingNodeId 6 sw.joint.acp nodeOp "tenant_registrations" tenantId
    let (sQuarantined, qRels) := suspendTenantAcpRelations sRegDeleted tenantId
    let nextNac := suspendTenantNac sQuarantined hostingNodeId sw.joint.nac
    let cancelled := (sw.pendingApprovals.filter fun pa =>
      match pa.target with | .tenant t _ => t == tenantId | .node _ => false).map (·.request)
    let keptApprovals := sw.pendingApprovals.filter fun pa =>
      match pa.target with | .tenant t _ => t != tenantId | .node _ => true
    { sw with
      joint := { sw.joint with acp := sQuarantined, nac := nextNac }
      quarantinedRelations := qRels ++ sw.quarantinedRelations
      pendingApprovals := keptApprovals
      cancelledRequestIds := cancelled ++ sw.cancelledRequestIds }
  else sw

/-- Step 5b (Suspended secret purge on the SAME unified `StagedWorld`):
allows a `nodes#delete` operator OR a non-withdrawn `tenants#tenant_owner` in
`sw.quarantinedRelations` to purge a leaked secret belonging to suspended
tenant `tenantId` without ever lifting suspension! -/
def purgeSuspendedSecretStaged (sw : StagedWorld) (hostingNodeId : String)
    (actor : DID) (tenantId : TenantId) (secretId : String) : StagedWorld :=
  let isSuspendedOwner :=
    sw.quarantinedRelations.any (fun f =>
      f.resource == "tenants" && f.id == tenantId &&
      f.relation == "tenant_owner" && f.subject == .actor actor) &&
    !hasPendingWithdrawalForActor sw actor (.tenant tenantId .owner)
  let isNodeDeleter := allowed 6 sw.joint.acp actor "nodes" hostingNodeId "delete"
  if !isCustodianDid actor &&
      !tenantActive sw.joint.acp hostingNodeId tenantId &&
      tenantNodeId sw.joint.acp tenantId == some hostingNodeId &&
      resolveOwningTenant 6 sw.joint.acp "tenant_secret_configuration" secretId == some tenantId &&
      !hasIncomingObjectRef sw.joint.acp "tenant_secret_configuration" secretId &&
      (isSuspendedOwner || isNodeDeleter) then
    { sw with
      joint :=
        { sw.joint with
          acp :=
            { sw.joint.acp with
              objects := sw.joint.acp.objects.filter
                (fun o => !(o.resource == "tenant_secret_configuration" && o.id == secretId))
              relations := sw.joint.acp.relations.filter
                (fun f => !(f.resource == "tenant_secret_configuration" && f.id == secretId)) } }
      quarantinedRelations := sw.quarantinedRelations.filter
        (fun f => !(f.resource == "tenant_secret_configuration" && f.id == secretId)) }
  else sw

/-- Step 5c (**Unified Member Revocation Across Live + Quarantine + Receipts + NAC**):
Authorizes ONLY a non-custodian `tenants#tenant_owner` (`allowed 6 (combinedAcp sw)
actor "tenants" t "delete"` with no pending withdrawal for `actor` in `t`) — NEVER
`nodes#delete`, so daily Tier-1 node operators can NEVER strip a tenant's owners
or hijack a tenant! Works whether `t` is active OR suspended: strips ALL
non-`"parent"` `.actor member` relations in `t` across BOTH live ACP AND
`quarantinedRelations`, withdraws `member`'s live receipts for `t`, clears
`member`'s pending approvals (with tombstones) and withdrawals for `t`, and
updates NAC via `suspendTenantNac`! -/
def revokeMemberStaged (sw : StagedWorld) (hostingNodeId : String) (actor : DID)
    (t : TenantId) (member : DID) : StagedWorld :=
  let comb := combinedAcp sw
  if !isCustodianDid actor &&
      tenantNodeId sw.joint.acp t == some hostingNodeId &&
      allowed 6 comb actor "tenants" t "delete" &&
      !hasPendingWithdrawalForActor sw actor (.tenant t .owner) then
    let acpStripped := stripMemberRelationsInTenant sw.joint.acp t member
    let otherTenants := (Identity.Tenant.actorTenants comb member).filter (· != t)
    let qStripped := sw.quarantinedRelations.filter fun f =>
      !(f.relation != "parent" &&
        f.subject == .actor member &&
        (resolveOwningTenant 6 comb f.resource f.id == some t ||
          (otherTenants.isEmpty && f.resource == "shared_inference_backends" && f.relation == "uses")))
    let nextReceipts := sw.joint.enroll.receipts.map fun r =>
      match r.target with
      | .tenant t' _ => if t' == t && r.member == member then { r with withdrawn := true } else r
      | .node _ => r
    let nextHeld := sw.joint.enroll.held.filter fun h =>
      !(h.subject == member && match h.tuple with
        | .tenantRelation t' _ => t' == t
        | _ => false)
    let cancelledReqs := (sw.pendingApprovals.filter fun pa =>
      pa.member == member && match pa.target with | .tenant t' _ => t' == t | .node _ => false).map (·.request)
    let keptApprovals := sw.pendingApprovals.filter fun pa =>
      !(pa.member == member && match pa.target with | .tenant t' _ => t' == t | .node _ => false)
    let keptWithdrawals := sw.pendingWithdrawals.filter fun pw =>
      !(pw.member == member && match pw.target with | .tenant t' _ => t' == t | .node _ => false)
    let nextNac := suspendTenantNac acpStripped hostingNodeId sw.joint.nac
    { sw with
      joint :=
        { enroll := { held := nextHeld, receipts := nextReceipts }
          acp := acpStripped
          nac := nextNac }
      quarantinedRelations := qStripped
      pendingApprovals := keptApprovals
      pendingWithdrawals := keptWithdrawals
      cancelledRequestIds := cancelledReqs ++ sw.cancelledRequestIds }
  else sw

/-- Step 5d (**Cold-Root-Only Orphaned Tenant Owner Recovery Across Live + Quarantine**):
Recovery is admitted ONLY when ALL of the following hold:
1. Caller `coldRoot` holds cold-root `nodes#owner` (never daily `nodes#administrator`
   or `nodes#delete`).
2. Tenant `t` is parented to `hostingNodeId`, exists in `sw.joint.acp.objects`,
   AND has ZERO `tenants#tenant_owner` relations across BOTH live ACP AND
   `quarantinedRelations` (so suspending a tenant never looks orphaned).
3. `newOwner` is strictly disjoint from node-tier and secret-custody roles across
   `combinedAcp sw` (`newOwner ≠ coldRoot`, `!isNodeTierActor`, `!isCustodianDid`,
   `!isRuntimeReader`, `!isSecretCustodian`).
4. If `t` is suspended, installs `newOwner` into `quarantinedRelations` (never
   bypassing suspension); if `t` is active, installs into live ACP and restores NAC. -/
def recoverOrphanedTenantOwnerStaged (sw : StagedWorld) (hostingNodeId : String)
    (coldRoot : DID) (t : TenantId) (newOwner : DID) : StagedWorld :=
  let comb := combinedAcp sw
  let hasAnyOwner :=
    comb.relations.any fun f =>
      f.resource == "tenants" && f.id == t && f.relation == "tenant_owner"
  let tenantExists := sw.joint.acp.objects.any (fun o => o.resource == "tenants" && o.id == t)
  if !isCustodianDid coldRoot &&
      !isCustodianDid newOwner &&
      newOwner != coldRoot &&
      tenantExists &&
      tenantNodeId sw.joint.acp t == some hostingNodeId &&
      allowed 6 sw.joint.acp coldRoot "nodes" hostingNodeId "owner" &&
      !hasAnyOwner &&
      !isNodeTierActor comb hostingNodeId newOwner &&
      !isRuntimeReader comb hostingNodeId newOwner &&
      !isSecretCustodian comb newOwner then
    let ownerRel : Relation := ⟨"tenants", t, "tenant_owner", .actor newOwner⟩
    if tenantActive sw.joint.acp hostingNodeId t then
      let nextAcp := { sw.joint.acp with relations := ownerRel :: sw.joint.acp.relations }
      let nextNac := reactivateTenantNac nextAcp hostingNodeId t sw.joint.nac newOwner
      { sw with joint := { sw.joint with acp := nextAcp, nac := nextNac } }
    else
      { sw with quarantinedRelations := ownerRel :: sw.quarantinedRelations }
  else sw

/-- Step 5e (**Quarantine-Aware Staged Object Deletion**):
1. Refuses raw deletion of `"tenant_registrations"` (registration removal MUST
   go through `suspendTenantStaged` so quarantine + NAC revocation always run
   atomically with registration deletion!).
2. Deleting `"tenants"` `t` checks `combinedAcp sw` (including `quarantinedRelations`!):
   REFUSES deletion while ANY quarantined relation exists on `t` or referencing `t`
   (blocking a daily operator from deleting a suspended tenant ID, recreating it as
   founder, and having `reactivateTenant` restore old quarantined tuples onto it!).
3. Deleting any other object `(res, id)` (such as `shared_inference_backends` or
   `tenant_source_workspaces` while receipts outlive it per PR #4773) atomically
   retires ALL quarantined relations on `(res, id)` or referencing `(res, id)`, so
   a later object reusing `(res, id)` NEVER inherits historical quarantined grants! -/
def deleteStagedObject (sw : StagedWorld) (hostingNodeId : String) (actor : DID)
    (res id : String) : StagedWorld :=
  let comb := combinedAcp sw
  let tenantHasQuarantined :=
    res == "tenants" &&
    sw.quarantinedRelations.any fun f =>
      (f.resource == "tenants" && f.id == id) || subjectRefsObject "tenants" id f.subject
  if res != "tenant_registrations" &&
      !tenantHasQuarantined &&
      !hasBlockingIncomingRef comb res id &&
      deletePermitted hostingNodeId 6 sw.joint.acp actor res id then
    let nextAcp := admittedDelete hostingNodeId 6 sw.joint.acp actor res id
    let nextQ := sw.quarantinedRelations.filter fun f =>
      !(f.resource == res && f.id == id) && !subjectRefsObject res id f.subject
    { sw with
      joint := { sw.joint with acp := nextAcp }
      quarantinedRelations := nextQ }
  else sw

theorem staged_delete_blocks_tenant_with_quarantined_relations
    (sw : StagedWorld) (hostingNodeId : String) (actor : DID) (t : TenantId) (f : Relation)
    (hf : f ∈ sw.quarantinedRelations)
    (hOnOrRef : (f.resource = "tenants" ∧ f.id = t) ∨ subjectRefsObject "tenants" t f.subject = true) :
    deleteStagedObject sw hostingNodeId actor "tenants" t = sw := by
  have hQ : sw.quarantinedRelations.any (fun r =>
      (r.resource == "tenants" && r.id == t) || subjectRefsObject "tenants" t r.subject) = true := by
    rw [List.any_eq_true]
    refine ⟨f, hf, ?_⟩
    rcases hOnOrRef with ⟨hR, hI⟩ | hRef
    · simp [hR, hI]
    · simp [hRef]
  simp [deleteStagedObject, hQ]

theorem staged_delete_refuses_raw_tenant_registration_delete
    (sw : StagedWorld) (hostingNodeId : String) (actor : DID) (t : TenantId) :
    deleteStagedObject sw hostingNodeId actor "tenant_registrations" t = sw := by
  simp [deleteStagedObject]

theorem staged_delete_retires_quarantined_object_relations
    (sw : StagedWorld) (hostingNodeId : String) (actor : DID) (res id : String) (f : Relation)
    (hNotReg : res ≠ "tenant_registrations")
    (hNotTen : res ≠ "tenants")
    (hNoRef : hasBlockingIncomingRef (combinedAcp sw) res id = false)
    (hPerm : deletePermitted hostingNodeId 6 sw.joint.acp actor res id = true)
    (hTarget : (f.resource = res ∧ f.id = id) ∨ subjectRefsObject res id f.subject = true) :
    f ∉ (deleteStagedObject sw hostingNodeId actor res id).quarantinedRelations := by
  have hRegF : (res != "tenant_registrations") = true := by simp [hNotReg]
  have hTenF : (res == "tenants") = false := beq_false_of_ne hNotTen
  unfold deleteStagedObject
  simp only [hRegF, hTenF, Bool.false_and, Bool.not_false, hNoRef, hPerm, Bool.and_self, ↓reduceIte,
    List.mem_filter]
  intro hMem
  have hPred := hMem.2
  rcases hTarget with ⟨hR, hI⟩ | hRef
  · simp [hR, hI] at hPred
  · simp [hRef] at hPred

/-- Step 5f (**Quarantine-Aware Individual Relation Revocation**):
Authorizes non-custodian, non-withdrawn `actor` holding `mayManage` on `rel` in
`combinedAcp sw` (no `tenantActive` precondition!) and removes non-immutable
`rel` from BOTH live `sw.joint.acp.relations` AND `sw.quarantinedRelations` so
revoking a quarantined grant (such as `shared_inference_backends#uses`) during
suspension prevents it from ever resurfacing on reactivation! -/
def revokeRelationStaged (sw : StagedWorld) (hostingNodeId : String) (actor : DID)
    (rel : Relation) : StagedWorld :=
  let comb := combinedAcp sw
  let actorWithdrawn := sw.pendingWithdrawals.any (·.member == actor)
  if !isCustodianDid actor && !actorWithdrawn && !isImmutableRelation rel &&
      mayManage 6 comb actor rel then
    let nextAcp := { sw.joint.acp with relations := sw.joint.acp.relations.filter (· != rel) }
    let nextQ := sw.quarantinedRelations.filter (· != rel)
    let nextNac := suspendTenantNac nextAcp hostingNodeId sw.joint.nac
    { sw with
      joint := { sw.joint with acp := nextAcp, nac := nextNac }
      quarantinedRelations := nextQ }
  else sw

theorem staged_revoke_relation_removes_from_live_and_quarantine
    (sw : StagedWorld) (hostingNodeId : String) (actor : DID) (rel : Relation)
    (hNotCust : isCustodianDid actor = false)
    (hNotWithdrawn : sw.pendingWithdrawals.any (·.member == actor) = false)
    (hNotImm : isImmutableRelation rel = false)
    (hMgr : mayManage 6 (combinedAcp sw) actor rel = true) :
    rel ∉ (revokeRelationStaged sw hostingNodeId actor rel).joint.acp.relations ∧
    rel ∉ (revokeRelationStaged sw hostingNodeId actor rel).quarantinedRelations := by
  have hSelf := Identity.Tenant.relation_beq_self rel
  unfold revokeRelationStaged
  simp only [hNotCust, hNotWithdrawn, hNotImm, Bool.not_false, hMgr, Bool.and_self, ↓reduceIte,
    List.mem_filter]
  constructor <;> (intro h; have hF := h.2; simp [bne, hSelf] at hF)

theorem node_operator_cannot_revoke_member_staged (sw : StagedWorld) (hostingNodeId : String)
    (op : DID) (t : TenantId) (member : DID)
    (hNoTenantDel : allowed 6 (combinedAcp sw) op "tenants" t "delete" = false) :
    revokeMemberStaged sw hostingNodeId op t member = sw := by
  simp [revokeMemberStaged, hNoTenantDel]

theorem staged_orphan_recovery_refuses_owned_or_quarantined_tenant
    (sw : StagedWorld) (hostingNodeId : String) (coldRoot : DID) (t : TenantId) (newOwner : DID)
    (f : Relation)
    (hf : f ∈ sw.joint.acp.relations ∨ f ∈ sw.quarantinedRelations)
    (hRes : f.resource = "tenants") (hId : f.id = t) (hRel : f.relation = "tenant_owner") :
    recoverOrphanedTenantOwnerStaged sw hostingNodeId coldRoot t newOwner = sw := by
  have hHas : (combinedAcp sw).relations.any (fun r =>
      r.resource == "tenants" && r.id == t && r.relation == "tenant_owner") = true := by
    rw [List.any_eq_true]
    exact ⟨f, List.mem_append.mpr hf, by simp [hRes, hId, hRel]⟩
  simp [recoverOrphanedTenantOwnerStaged, hHas]

theorem staged_orphan_recovery_refuses_non_cold_root_or_node_tier_new_owner
    (sw : StagedWorld) (hostingNodeId : String) (caller : DID) (t : TenantId) (newOwner : DID)
    (hBlocked : allowed 6 sw.joint.acp caller "nodes" hostingNodeId "owner" = false ∨
      newOwner = caller ∨
      isNodeTierActor (combinedAcp sw) hostingNodeId newOwner = true) :
    recoverOrphanedTenantOwnerStaged sw hostingNodeId caller t newOwner = sw := by
  rcases hBlocked with hNotRoot | hSelf | hNodeTier
  · simp [recoverOrphanedTenantOwnerStaged, hNotRoot]
  · subst hSelf; simp [recoverOrphanedTenantOwnerStaged]
  · simp [recoverOrphanedTenantOwnerStaged, hNodeTier]

/-- Per-relation restoration guard run by `reactivateTenant` on EVERY quarantined
relation being restored into live ACP:
1. Drops ANY direct `.actor d` relation (on `"tenants"`, `"tenant_agents#executor"`,
   private `"creator"`, `"shared_inference_backends#uses"`, etc.) whenever `d`
   acquired secret custody (`isSecretCustodian`) or `nodes#runtime_reader` during
   suspension!
2. Drops any quarantined `"tenant_agents#executor"` relation for `.actor d` if `d`
   is ALREADY an `"executor"` of another `"tenant_agents"` in `liveAcp` (preserving
   cross-tenant executor uniqueness so `resolveAgentDocFromAcp` stays unambiguous!).
3. Refuses any non-`.actor` subject on `"tenants"`. -/
def restoreRelationAdmitted (hostingNodeId : String) (liveAcp : State) (f : Relation) : Bool :=
  match f.subject with
  | .actor d =>
      !isSecretCustodian liveAcp d &&
      !isRuntimeReader liveAcp hostingNodeId d &&
      (if f.resource == "tenant_agents" && f.relation == "executor" then
         !(liveAcp.relations.any fun r =>
             r.resource == "tenant_agents" && r.relation == "executor" && r.subject == .actor d)
       else true)
  | _ => f.resource != "tenants"

/-- Predicate identifying whether a quarantined relation `f` belongs to tenant `t`
(shared identically between `reactivateTenant` and `StagedStep.admitLive`'s
`hNoRegBypass` guard so no tenant-associated quarantined relation is ever missed!). -/
def quarantinedBelongsToTenant (acp : State) (qRels : List Relation) (t : TenantId)
    (f : Relation) : Bool :=
  (f.resource == "tenants" && f.id == t) ||
  subjectRefsObject "tenants" t f.subject ||
  resolveOwningTenant 6 acp f.resource f.id == some t ||
  (f.resource == "shared_inference_backends" && f.relation == "uses" &&
    match f.subject with
    | .entitySet "tenants" tRef _ => tRef == t
    | .actor d => qRels.any fun r =>
        r.resource == "tenants" && r.id == t && r.subject == .actor d
    | _ => false)

/-- Step 6 (Unified safe ACP + Quarantine + NAC reactivation):
1. Verifies `!tenantActive`, `tenantNodeId == some hostingNodeId`, `!isCustodianDid nodeOp`,
   `gatedCreateAllowed ... nodeOp "tenant_registrations" "nodes" hostingNodeId`, AND
   that NO live non-`"parent"` `tenants` membership tuple already exists on `tenantId`
   (refusing restoration onto a freshly recreated/hijacked tenant ID!).
2. Purges stale `pendingApprovals` for `tenantId` (with tombstones).
3. Drains `pendingWithdrawals` across BOTH live ACP AND `quarantinedRelations`
   via `completeWithdrawalCleanup` (tying custodian cleanup strictly to `nodeOp`
   when `useNodeOpCustodianCleanup = true`).
4. Refuses to restore `tenant_registrations`, `quarantinedRelations`, OR NAC
   if ANY pending withdrawal for `tenantId` still remains.
5. Restores `tenant_registrations` `tenantId`, restores ONLY surviving non-withdrawn
   `quarantinedRelations` for `tenantId` while excluding any `tenants#*` `.actor d`
   relation whose `d` acquired `isSecretCustodian` or `isRuntimeReader` during
   suspension (defense-in-depth for role disjointness), and restores NAC for
   surviving active members using ACP-derived `deriveTenantRole`! -/
def reactivateTenant (sw : StagedWorld) (hostingNodeId : String) (nodeOp : DID)
    (tenantId : TenantId) (useNodeOpCustodianCleanup : Bool := false) : StagedWorld :=
  let hasLiveTenantMember :=
    sw.joint.acp.relations.any fun f =>
      f.resource == "tenants" && f.id == tenantId && f.relation != "parent"
  if !tenantActive sw.joint.acp hostingNodeId tenantId &&
      tenantNodeId sw.joint.acp tenantId == some hostingNodeId &&
      !isCustodianDid nodeOp &&
      !hasLiveTenantMember &&
      gatedCreateAllowed tenantPolicy sw.joint.acp nodeOp "tenant_registrations" "nodes" hostingNodeId then
    let custodianOp := if useNodeOpCustodianCleanup then some nodeOp else none
    let cancelled := (sw.pendingApprovals.filter fun pa =>
      match pa.target with | .tenant t _ => t == tenantId | .node _ => false).map (·.request)
    let purgedApprovals := sw.pendingApprovals.filter fun pa =>
      match pa.target with | .tenant t _ => t != tenantId | .node _ => true
    let cleaned := completeWithdrawalCleanup
      { sw with
        pendingApprovals := purgedApprovals
        cancelledRequestIds := cancelled ++ sw.cancelledRequestIds }
      hostingNodeId custodianOp
    let hasTenantPending := cleaned.pendingWithdrawals.any fun pw =>
      match pw.target with | .tenant t _ => t == tenantId | .node _ => false
    if hasTenantPending then cleaned
    else
      let sRegRestored : State :=
        { cleaned.joint.acp with
          objects := ⟨"tenant_registrations", tenantId, nodeOp⟩ :: cleaned.joint.acp.objects
          relations := ⟨"tenant_registrations", tenantId, "parent", .object "nodes" hostingNodeId⟩ :: cleaned.joint.acp.relations }
      let belongsToT (f : Relation) : Bool :=
        quarantinedBelongsToTenant sRegRestored cleaned.quarantinedRelations tenantId f
      let toRestore := (cleaned.quarantinedRelations.filter belongsToT).filter
        (restoreRelationAdmitted hostingNodeId cleaned.joint.acp)
      let remainingQ := cleaned.quarantinedRelations.filter (!belongsToT ·)
      let sRestored : State := { sRegRestored with relations := toRestore ++ sRegRestored.relations }
      let restoredDids := toRestore.filterMap fun f =>
        if f.resource == "tenants" && f.id == tenantId then
          match f.subject with | .actor d => some d | _ => none
        else none
      let nacRestored := restoredDids.foldl
        (fun acc did => reactivateTenantNac sRestored hostingNodeId tenantId acc did)
        cleaned.joint.nac
      { cleaned with
        joint := { cleaned.joint with acp := sRestored, nac := nacRestored }
        quarantinedRelations := remainingQ }
  else sw

/-! ## Inductive Secret Custody Across the Full Live Staged Lifecycle (`StagedStep` / `StagedReachable`) -/

/-- Structural well-formedness of quarantined relations:
1. Suspension NEVER quarantines `"nodes"` relations, secret `"runtime_writer"`
   edges, or `"runtime_reader"` edges.
2. Every quarantined `"tenants"` membership relation targets an `.actor`.
3. Every quarantined `"tenants"` relation refers to an existing `"tenants"`
   object in `sw.joint.acp.objects` (directly enforced by `deleteStagedObject`!). -/
def QuarantineWellFormed (sw : StagedWorld) : Prop :=
  (∀ f ∈ sw.quarantinedRelations,
    f.resource ≠ "nodes" ∧
    f.relation ≠ "runtime_writer" ∧
    f.relation ≠ "runtime_reader") ∧
  (∀ f ∈ sw.quarantinedRelations, f.resource = "tenants" →
    (f.relation = "tenant_owner" ∨ f.relation = "administrator" ∨ f.relation = "member") →
    ∃ x, f.subject = .actor x) ∧
  (∀ f ∈ sw.quarantinedRelations, f.resource = "tenants" →
    ∃ o ∈ sw.joint.acp.objects, o.resource = "tenants" ∧ o.id = f.id)

/-- Live staged secret custody invariant (`LiveSecretCustodyInvariant`):
`SecretCustodyInvariant` holds on the **live DefraDB ACP state** `sw.joint.acp`
AND `QuarantineWellFormed sw` holds! Unlike an invariant over `combinedAcp`,
this models real DefraDB execution during suspension — INCLUDING Scenario F
where a quarantined tenant member acquires `nodes#runtime_reader` and secret
custody while suspended, and `reactivateTenant`'s `roleDisjointOnRestore` filter
is **directly proved** to drop their quarantined tenant membership on
reactivation so live secret custody and non-disclosure hold unconditionally! -/
def LiveSecretCustodyInvariant (hostingNodeId : String) (sw : StagedWorld) : Prop :=
  SecretCustodyInvariant hostingNodeId sw.joint.acp ∧ QuarantineWellFormed sw

/-- Unified staged lifecycle transition relation with COMPLETE post-states
preserving unaffected fields and enforcing the full staged contract:
- `admitLive`: any additive (non-delete, non-revoke) `AdmittedStep` on live
  `sw.joint.acp`:
  - `hNoObjDrop`: NO object deletion bypasses `deleteStagedObject` / `suspendTenantStaged`,
  - `hNoRelDrop`: NO live-only `AdmittedStep.revoke` bypasses `revokeRelationStaged`
    (ensuring EVERY individual relation revocation removes from BOTH live ACP and
    quarantine!),
  - `hNotWithdrawn`: excludes actors with pending withdrawals from direct live
    grants and creates,
  - `hNoRegBypass`: forbids generic `tenant_registrations` creation over any
    tenant with ANY tenant-associated quarantined relation (`quarantinedBelongsToTenant`)
    or pending withdrawal!
- Explicit constructors for ALL staged lifecycle owners: `stageApproval`,
  `commitApproval`, `stageWithdrawal`, `suspend`, `reactivate`, `revokeMember`,
  `revokeRel`, `recoverOwner`, `purgeSecret`, `cleanup`, and `deleteObj`! -/
inductive StagedStep (hostingNodeId : String) : StagedWorld → StagedWorld → Prop where
  | admitLive (sw : StagedWorld) (actor : DID) (acp' : State)
      (hStep : AdmittedStep hostingNodeId actor sw.joint.acp acp')
      (hNoObjDrop : ∀ o ∈ sw.joint.acp.objects, o ∈ acp'.objects)
      (hNoRelDrop : ∀ f ∈ sw.joint.acp.relations, f ∈ acp'.relations)
      (hNotWithdrawn : ∀ pw ∈ sw.pendingWithdrawals, pw.member ≠ actor)
      (hNoRegBypass : ∀ t,
        (∃ o ∈ acp'.objects, o.resource = "tenant_registrations" ∧ o.id = t) →
        (∃ o ∈ sw.joint.acp.objects, o.resource = "tenant_registrations" ∧ o.id = t) ∨
        ((∀ f ∈ sw.quarantinedRelations,
            quarantinedBelongsToTenant sw.joint.acp sw.quarantinedRelations t f = false) ∧
          (∀ pw ∈ sw.pendingWithdrawals,
            match pw.target with | .tenant t' _ => t' ≠ t | .node _ => True))) :
      StagedStep hostingNodeId sw { sw with joint := { sw.joint with acp := acp' } }
  | stageApproval (sw : StagedWorld) (approver : DID) (request : String)
      (member : DID) (target : EnrollmentTarget) :
      StagedStep hostingNodeId sw (stageApproval sw hostingNodeId approver request member target)
  | commitApproval (sw : StagedWorld) (request : String) :
      StagedStep hostingNodeId sw (commitApprovalGrant sw hostingNodeId request)
  | stageWithdrawal (sw : StagedWorld) (approver : DID) (request : String) :
      StagedStep hostingNodeId sw (stageWithdrawal sw approver request)
  | suspend (sw : StagedWorld) (nodeOp : DID) (t : TenantId) :
      StagedStep hostingNodeId sw (suspendTenantStaged sw hostingNodeId nodeOp t)
  | reactivate (sw : StagedWorld) (nodeOp : DID) (t : TenantId) (useCust : Bool) :
      StagedStep hostingNodeId sw (reactivateTenant sw hostingNodeId nodeOp t useCust)
  | revokeMember (sw : StagedWorld) (actor : DID) (t : TenantId) (member : DID) :
      StagedStep hostingNodeId sw (revokeMemberStaged sw hostingNodeId actor t member)
  | revokeRel (sw : StagedWorld) (actor : DID) (rel : Relation) :
      StagedStep hostingNodeId sw (revokeRelationStaged sw hostingNodeId actor rel)
  | recoverOwner (sw : StagedWorld) (coldRoot : DID) (t : TenantId) (newOwner : DID) :
      StagedStep hostingNodeId sw (recoverOrphanedTenantOwnerStaged sw hostingNodeId coldRoot t newOwner)
  | purgeSecret (sw : StagedWorld) (actor : DID) (t : TenantId) (secretId : String) :
      StagedStep hostingNodeId sw (purgeSuspendedSecretStaged sw hostingNodeId actor t secretId)
  | cleanup (sw : StagedWorld) (custOp : Option DID) :
      StagedStep hostingNodeId sw (completeWithdrawalCleanup sw hostingNodeId custOp)
  | deleteObj (sw : StagedWorld) (actor : DID) (res id : String) :
      StagedStep hostingNodeId sw (deleteStagedObject sw hostingNodeId actor res id)

inductive StagedReachable (hostingNodeId : String) : StagedWorld → StagedWorld → Prop where
  | refl (sw : StagedWorld) : StagedReachable hostingNodeId sw sw
  | step {sw₁ sw₂ sw₃ : StagedWorld} :
      StagedStep hostingNodeId sw₁ sw₂ → StagedReachable hostingNodeId sw₂ sw₃ →
      StagedReachable hostingNodeId sw₁ sw₃

theorem cleanupWithdrawalFold_sub_live (e : EnrollmentState) (hostingNodeId : String)
    (custOp : Option DID) (l : List PendingWithdrawal)
    (acc : State × List Relation × List PendingWithdrawal) :
    let res := l.foldl (cleanupWithdrawalStep e hostingNodeId custOp) acc
    res.1.objects = acc.1.objects ∧
    (∀ f ∈ res.1.relations, f ∈ acc.1.relations) ∧
    (∀ f ∈ res.2.1, f ∈ acc.2.1) := by
  induction l generalizing acc with
  | nil => exact ⟨rfl, fun _ h => h, fun _ h => h⟩
  | cons pw rest ih =>
    simp only [List.foldl_cons]
    have hStep :
        let s1 := cleanupWithdrawalStep e hostingNodeId custOp acc pw
        s1.1.objects = acc.1.objects ∧
        (∀ f ∈ s1.1.relations, f ∈ acc.1.relations) ∧
        (∀ f ∈ s1.2.1, f ∈ acc.2.1) := by
      rcases acc with ⟨acp, q, rem⟩
      unfold cleanupWithdrawalStep
      dsimp only
      split
      · exact ⟨rfl, fun _ h => h, fun _ h => h⟩
      · by_cases hDo : ((targetAcpRelation pw.member pw.target).relation != "parent" &&
            cleanupWithdrawalAuthorized hostingNodeId custOp acp q pw) = true
        · simp only [hDo, ↓reduceIte]
          split
          · split
            · refine ⟨rfl, ?_, ?_⟩
              · intro f hf
                simp only [stripMemberRelationsInTenant] at hf
                exact (List.mem_filter.mp (List.mem_filter.mp hf).1).1
              · intro f hf
                exact (List.mem_filter.mp (List.mem_filter.mp hf).1).1
            · exact ⟨rfl, fun _ h => (List.mem_filter.mp h).1, fun _ h => (List.mem_filter.mp h).1⟩
          · exact ⟨rfl, fun _ h => (List.mem_filter.mp h).1, fun _ h => (List.mem_filter.mp h).1⟩
        · simp only [hDo, ↓reduceIte]
          exact ⟨rfl, fun _ h => h, fun _ h => h⟩
    obtain ⟨hObjRest, hLiveRest, hQRest⟩ := ih (cleanupWithdrawalStep e hostingNodeId custOp acc pw)
    exact ⟨hObjRest.trans hStep.1,
           fun f hf => hStep.2.1 f (hLiveRest f hf),
           fun f hf => hStep.2.2 f (hQRest f hf)⟩

theorem jointEnrollTenant_acp_step_or_noop (w : JointWorld) (hostingNodeId : String)
    (approver : DID) (request : String) (member : DID) (tenantId : TenantId)
    (role : UserEnrollmentRole) :
    let next := jointEnrollTenant w hostingNodeId approver request member tenantId role
    (next.acp = w.acp ∨ AdmittedStep hostingNodeId approver w.acp next.acp) ∧
    next.acp.objects = w.acp.objects ∧
    (∀ f ∈ next.acp.relations, f ∈ w.acp.relations ∨ f = enrollmentAcpRelation tenantId member role) := by
  dsimp only [jointEnrollTenant]
  split
  · exact ⟨Or.inl rfl, rfl, fun _ h => Or.inl h⟩
  · split
    · exact ⟨Or.inl rfl, rfl, fun _ h => Or.inl h⟩
    · split
      · by_cases hHad : w.acp.relations.contains (enrollmentAcpRelation tenantId member role) = true
        · simp [hHad]; exact fun _ h => Or.inl h
        · have hHadF : w.acp.relations.contains (enrollmentAcpRelation tenantId member role) = false :=
            Bool.eq_false_iff.mpr hHad
          simp only [hHadF, Bool.false_eq_true, Bool.false_or, ↓reduceIte]
          split
          · dsimp only
            refine ⟨admittedGrantAs_is_step_or_noop hostingNodeId w.acp approver (some tenantId)
              (enrollmentAcpRelation tenantId member role), ?_, ?_⟩
            · unfold admittedGrantAs admittedGrant; split <;> (try split) <;> rfl
            · intro f hf
              unfold admittedGrantAs admittedGrant at hf
              split at hf
              · split at hf
                · rcases List.mem_cons.mp hf with rfl | hf'
                  · exact Or.inr rfl
                  · exact Or.inl hf'
                · exact Or.inl hf
              · exact Or.inl hf
          · exact ⟨Or.inl rfl, rfl, fun _ h => Or.inl h⟩
      · exact ⟨Or.inl rfl, rfl, fun _ h => Or.inl h⟩

theorem jointEnrollNode_acp_step_or_noop (w : JointWorld) (hostingNodeId : String)
    (approver : DID) (request : String) (member : DID) (nodeId : String) :
    let next := jointEnrollNode w hostingNodeId approver request member nodeId
    (next.acp = w.acp ∨ AdmittedStep hostingNodeId approver w.acp next.acp) ∧
    next.acp.objects = w.acp.objects ∧
    (∀ f ∈ next.acp.relations,
      f ∈ w.acp.relations ∨ f = ⟨"nodes", nodeId, "administrator", .actor member⟩) := by
  dsimp only [jointEnrollNode]
  split
  · by_cases hHad : w.acp.relations.contains ⟨"nodes", nodeId, "administrator", .actor member⟩ = true
    · simp [hHad]; exact fun _ h => Or.inl h
    · have hHadF : w.acp.relations.contains ⟨"nodes", nodeId, "administrator", .actor member⟩ = false :=
        Bool.eq_false_iff.mpr hHad
      simp only [hHadF, Bool.false_eq_true, Bool.false_or, ↓reduceIte]
      split
      · dsimp only
        refine ⟨admittedGrantAs_is_step_or_noop hostingNodeId w.acp approver none
          ⟨"nodes", nodeId, "administrator", .actor member⟩, ?_, ?_⟩
        · unfold admittedGrantAs admittedGrant; split <;> (try split) <;> rfl
        · intro f hf
          unfold admittedGrantAs admittedGrant at hf
          split at hf
          · split at hf
            · rcases List.mem_cons.mp hf with rfl | hf'
              · exact Or.inr rfl
              · exact Or.inl hf'
            · exact Or.inl hf
          · exact Or.inl hf
      · exact ⟨Or.inl rfl, rfl, fun _ h => Or.inl h⟩
  · exact ⟨Or.inl rfl, rfl, fun _ h => Or.inl h⟩

theorem stageApproval_preserves_joint_and_q (sw : StagedWorld) (hostingNodeId : String)
    (approver : DID) (request : String) (member : DID) (target : EnrollmentTarget) :
    (stageApproval sw hostingNodeId approver request member target).joint = sw.joint ∧
    (stageApproval sw hostingNodeId approver request member target).quarantinedRelations =
      sw.quarantinedRelations := by
  cases target <;> unfold stageApproval <;> dsimp only <;>
    split <;> (try split) <;> exact ⟨rfl, rfl⟩

/-- **Quarantined Tenant Deletion Protection Across `StagedStep`:**
NO `StagedStep` can delete a `"tenants"` object `t` while any quarantined
relation exists on or referencing `t`! -/
theorem staged_step_preserves_quarantined_tenant_existence
    {hostingNodeId : String} {sw sw' : StagedWorld} {t : TenantId}
    (hStep : StagedStep hostingNodeId sw sw')
    (hEx : ∃ o ∈ sw.joint.acp.objects, o.resource = "tenants" ∧ o.id = t)
    (hQ : ∃ f ∈ sw.quarantinedRelations,
      (f.resource = "tenants" ∧ f.id = t) ∨ subjectRefsObject "tenants" t f.subject = true) :
    ∃ o ∈ sw'.joint.acp.objects, o.resource = "tenants" ∧ o.id = t := by
  obtain ⟨o, ho, hoR, hoI⟩ := hEx
  cases hStep with
  | admitLive _ _ _ hNoDrop _ _ _ => exact ⟨o, hNoDrop o ho, hoR, hoI⟩
  | stageApproval approver req member target =>
    have hP := stageApproval_preserves_joint_and_q sw hostingNodeId approver req member target
    rw [hP.1]; exact ⟨o, ho, hoR, hoI⟩
  | commitApproval req =>
    unfold commitApprovalGrant
    cases sw.pendingApprovals.find? (·.request == req) with
    | none => exact ⟨o, ho, hoR, hoI⟩
    | some pa =>
      dsimp only
      split
      · exact ⟨o, ho, hoR, hoI⟩
      · cases pa.target with
        | tenant tId role =>
          have hObj := (jointEnrollTenant_acp_step_or_noop sw.joint hostingNodeId pa.approver
            pa.request pa.member tId role).2.1
          exact ⟨o, by dsimp only; rw [hObj]; exact ho, hoR, hoI⟩
        | node nId =>
          have hObj := (jointEnrollNode_acp_step_or_noop sw.joint hostingNodeId pa.approver
            pa.request pa.member nId).2.1
          exact ⟨o, by dsimp only; rw [hObj]; exact ho, hoR, hoI⟩
  | stageWithdrawal _ _ =>
    unfold stageWithdrawal
    split
    · exact ⟨o, ho, hoR, hoI⟩
    · cases liveReceipt sw.joint.enroll _ with
      | some r => dsimp only; split <;> exact ⟨o, ho, hoR, hoI⟩
      | none =>
        cases sw.pendingApprovals.find? _ with
        | some pa => dsimp only; split <;> exact ⟨o, ho, hoR, hoI⟩
        | none => exact ⟨o, ho, hoR, hoI⟩
  | suspend nodeOp t' =>
    unfold suspendTenantStaged
    split
    · rename_i hCond
      simp only [Bool.and_eq_true] at hCond
      dsimp only [suspendTenantAcpRelations, admittedDelete]
      simp only [hCond.2, ↓reduceIte]
      exact ⟨o, List.mem_filter.mpr ⟨ho, by simp [hoR]⟩, hoR, hoI⟩
    · exact ⟨o, ho, hoR, hoI⟩
  | reactivate nodeOp t' useCust =>
    unfold reactivateTenant
    dsimp only
    split
    · have hClean := cleanupWithdrawalFold_sub_live sw.joint.enroll hostingNodeId
        (if useCust then some nodeOp else none) sw.pendingWithdrawals
        (sw.joint.acp, sw.quarantinedRelations, [])
      by_cases hPend : (completeWithdrawalCleanup
          { sw with
            pendingApprovals := sw.pendingApprovals.filter fun pa =>
              match pa.target with | .tenant t'' _ => t'' != t' | .node _ => true
            cancelledRequestIds := (sw.pendingApprovals.filter fun pa =>
              match pa.target with | .tenant t'' _ => t'' == t' | .node _ => false).map (·.request) ++ sw.cancelledRequestIds }
          hostingNodeId (if useCust then some nodeOp else none)).pendingWithdrawals.any (fun pw =>
            match pw.target with | .tenant t'' _ => t'' == t' | .node _ => false) = true
      · rw [if_pos hPend]
        dsimp only [completeWithdrawalCleanup] at hClean ⊢
        exact ⟨o, by rw [hClean.1]; exact ho, hoR, hoI⟩
      · rw [if_neg hPend]
        dsimp only [completeWithdrawalCleanup] at hClean ⊢
        exact ⟨o, List.mem_cons_of_mem _ (by rw [hClean.1]; exact ho), hoR, hoI⟩
    · exact ⟨o, ho, hoR, hoI⟩
  | revokeMember _ _ _ =>
    unfold revokeMemberStaged; dsimp only; split <;> exact ⟨o, ho, hoR, hoI⟩
  | revokeRel _ _ =>
    unfold revokeRelationStaged; dsimp only; split <;> exact ⟨o, ho, hoR, hoI⟩
  | recoverOwner _ _ _ =>
    unfold recoverOrphanedTenantOwnerStaged; dsimp only; split
    · split <;> exact ⟨o, ho, hoR, hoI⟩
    · exact ⟨o, ho, hoR, hoI⟩
  | purgeSecret _ _ _ =>
    unfold purgeSuspendedSecretStaged; dsimp only; split
    · exact ⟨o, List.mem_filter.mpr ⟨ho, by simp [hoR]⟩, hoR, hoI⟩
    · exact ⟨o, ho, hoR, hoI⟩
  | cleanup custOp =>
    unfold completeWithdrawalCleanup; dsimp only
    have hClean := cleanupWithdrawalFold_sub_live sw.joint.enroll hostingNodeId custOp
      sw.pendingWithdrawals (sw.joint.acp, sw.quarantinedRelations, [])
    exact ⟨o, by rw [hClean.1]; exact ho, hoR, hoI⟩
  | deleteObj actor res id =>
    by_cases hSame : "tenants" = res ∧ t = id
    · rcases hSame with ⟨rfl, rfl⟩
      obtain ⟨f, hf, hOnOrRef⟩ := hQ
      rw [staged_delete_blocks_tenant_with_quarantined_relations sw hostingNodeId actor t f hf hOnOrRef]
      exact ⟨o, ho, hoR, hoI⟩
    · unfold deleteStagedObject; dsimp only; split
      · rename_i hCond
        simp only [Bool.and_eq_true] at hCond
        have hPerm := hCond.2
        dsimp only [admittedDelete]
        simp only [hPerm, ↓reduceIte]
        refine ⟨o, List.mem_filter.mpr ⟨ho, ?_⟩, hoR, hoI⟩
        simp only [Bool.not_eq_true', Bool.and_eq_false_iff, beq_eq_false_iff_ne]
        by_cases hR : o.resource = res
        · right; intro hI; exact hSame ⟨(hoR ▸ hR), (hoI ▸ hI)⟩
        · left; exact hR
      · exact ⟨o, ho, hoR, hoI⟩

/-- **Inductive Live Staged Secret Custody Preservation
(`staged_step_preserves_live_secret_custody`):**
EVERY `StagedStep` (`admitLive`, `stageApproval`, `commitApproval`,
`stageWithdrawal`, `suspend`, `reactivate`, `revokeMember`, `recoverOwner`,
`purgeSecret`, `cleanup`, `deleteObj`) preserves `LiveSecretCustodyInvariant`!
Crucially, the `reactivate` case DIRECTLY relies on `roleDisjointOnRestore`,
so Scenario F (`suspend -> admitLive grant runtime_reader -> admitLive
createSecret -> reactivate`) is BOTH constructively `StagedReachable` AND
inductively proved safe! -/
theorem staged_step_preserves_live_secret_custody {hostingNodeId : String} {sw sw' : StagedWorld}
    (hInv : LiveSecretCustodyInvariant hostingNodeId sw)
    (hStep : StagedStep hostingNodeId sw sw') :
    LiveSecretCustodyInvariant hostingNodeId sw' := by
  obtain ⟨hLive, hQNoNode, hQActors, hQTenEx⟩ := hInv
  have hTenRelOld := hLive.2.2.2.2.2.2
  cases hStep with
  | admitLive _ actor hAdm hNoDrop _ _ _ =>
    refine ⟨admitted_step_preserves_secret_custody_inv hLive hAdm, hQNoNode, hQActors, ?_⟩
    intro f hf hR
    obtain ⟨o, ho, hoR, hoI⟩ := hQTenEx f hf hR
    exact ⟨o, hNoDrop o ho, hoR, hoI⟩
  | stageApproval approver req member target =>
    have hP := stageApproval_preserves_joint_and_q sw hostingNodeId approver req member target
    unfold LiveSecretCustodyInvariant QuarantineWellFormed
    rw [hP.1, hP.2]
    exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
  | commitApproval req =>
    unfold commitApprovalGrant
    cases sw.pendingApprovals.find? (·.request == req) with
    | none => exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
    | some pa =>
      dsimp only
      split
      · exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
      · cases pa.target with
        | tenant tId role =>
          have ⟨hOr, hObjEq, _⟩ := jointEnrollTenant_acp_step_or_noop sw.joint hostingNodeId
            pa.approver pa.request pa.member tId role
          refine ⟨?_, hQNoNode, hQActors, ?_⟩
          · rcases hOr with hEq | hSt
            · dsimp only at hEq ⊢; rw [hEq]; exact hLive
            · exact admitted_step_preserves_secret_custody_inv hLive hSt
          · intro f hf hR
            obtain ⟨o, ho, hoR, hoI⟩ := hQTenEx f hf hR
            exact ⟨o, by dsimp only; rw [hObjEq]; exact ho, hoR, hoI⟩
        | node nId =>
          have ⟨hOr, hObjEq, _⟩ := jointEnrollNode_acp_step_or_noop sw.joint hostingNodeId
            pa.approver pa.request pa.member nId
          refine ⟨?_, hQNoNode, hQActors, ?_⟩
          · rcases hOr with hEq | hSt
            · dsimp only at hEq ⊢; rw [hEq]; exact hLive
            · exact admitted_step_preserves_secret_custody_inv hLive hSt
          · intro f hf hR
            obtain ⟨o, ho, hoR, hoI⟩ := hQTenEx f hf hR
            exact ⟨o, by dsimp only; rw [hObjEq]; exact ho, hoR, hoI⟩
  | stageWithdrawal _ _ =>
    unfold stageWithdrawal
    split
    · exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
    · cases liveReceipt sw.joint.enroll _ with
      | some r => dsimp only; split <;> exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
      | none =>
        cases sw.pendingApprovals.find? _ with
        | some pa => dsimp only; split <;> exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
        | none => exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
  | suspend nodeOp t =>
    unfold suspendTenantStaged
    split
    · rename_i hCond
      simp only [Bool.and_eq_true] at hCond
      have hDelPerm := hCond.2
      have hLive' : SecretCustodyInvariant hostingNodeId
          (suspendTenantAcpRelations (admittedDelete hostingNodeId 6 sw.joint.acp nodeOp "tenant_registrations" t) t).1 := by
        refine secretCustody_of_sub_state hLive ?_ ?_ ?_
        · intro o ho _
          dsimp only [suspendTenantAcpRelations, admittedDelete] at ho
          simp only [hDelPerm, ↓reduceIte, List.mem_filter] at ho
          exact ho.1
        · intro f hf _
          dsimp only [suspendTenantAcpRelations, admittedDelete] at hf
          simp only [hDelPerm, ↓reduceIte, List.mem_filter] at hf
          exact hf.1.1
        · intro f hf hR
          dsimp only [suspendTenantAcpRelations, admittedDelete] at hf ⊢
          simp only [hDelPerm, ↓reduceIte, List.mem_filter] at hf ⊢
          obtain ⟨o, ho, hoR, hoI⟩ := hTenRelOld f hf.1.1 hR
          exact ⟨o, ⟨ho, by simp [hoR]⟩, hoR, hoI⟩
      refine ⟨hLive', ?_, ?_, ?_⟩
      · intro f hf
        dsimp only [suspendTenantAcpRelations, admittedDelete] at hf
        simp only [hDelPerm, ↓reduceIte, List.mem_append, List.mem_filter] at hf
        rcases hf with ⟨_, hQPred⟩ | hOldQ
        · simp only [Bool.or_eq_true, Bool.and_eq_true, bne_iff_ne, beq_iff_eq] at hQPred
          rcases hQPred with hBranch1 | hBranch2
          · exact ⟨hBranch1.1.1.1.1.2, hBranch1.1.1.1.2, hBranch1.1.1.2⟩
          · have hRes : f.resource = "shared_inference_backends" := hBranch2.1.1
            have hRel : f.relation = "uses" := hBranch2.1.2
            exact ⟨by simp [hRes], by simp [hRel], by simp [hRel]⟩
        · exact hQNoNode f hOldQ
      · intro f hf hR hRN
        dsimp only [suspendTenantAcpRelations, admittedDelete] at hf
        simp only [hDelPerm, ↓reduceIte, List.mem_append, List.mem_filter] at hf
        rcases hf with ⟨⟨hfOld, _⟩, _⟩ | hOldQ
        · exact hLive.2.2.2.2.1 f hfOld hR hRN
        · exact hQActors f hOldQ hR hRN
      · intro f hf hR
        dsimp only [suspendTenantAcpRelations, admittedDelete] at hf ⊢
        simp only [hDelPerm, ↓reduceIte, List.mem_append, List.mem_filter] at hf ⊢
        rcases hf with ⟨⟨hfOld, _⟩, _⟩ | hOldQ
        · obtain ⟨o, ho, hoR, hoI⟩ := hTenRelOld f hfOld hR
          exact ⟨o, ⟨ho, by simp [hoR]⟩, hoR, hoI⟩
        · obtain ⟨o, ho, hoR, hoI⟩ := hQTenEx f hOldQ hR
          exact ⟨o, ⟨ho, by simp [hoR]⟩, hoR, hoI⟩
    · exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
  | reactivate nodeOp t useCust =>
    unfold reactivateTenant
    dsimp only
    split
    · have hClean := cleanupWithdrawalFold_sub_live sw.joint.enroll hostingNodeId
        (if useCust then some nodeOp else none) sw.pendingWithdrawals
        (sw.joint.acp, sw.quarantinedRelations, [])
      have hCleanInv : SecretCustodyInvariant hostingNodeId
          (sw.pendingWithdrawals.foldl
            (cleanupWithdrawalStep sw.joint.enroll hostingNodeId (if useCust then some nodeOp else none))
            (sw.joint.acp, sw.quarantinedRelations, [])).1 :=
        secretCustody_of_sub_state hLive
          (fun o ho _ => by rw [hClean.1] at ho; exact ho)
          (fun f hf _ => hClean.2.1 f hf)
          (fun f hf hR => by
            obtain ⟨o, ho, hoR, hoI⟩ := hTenRelOld f (hClean.2.1 f hf) hR
            exact ⟨o, by rw [hClean.1]; exact ho, hoR, hoI⟩)
      have hCleanQNoNode : ∀ f ∈ (sw.pendingWithdrawals.foldl
            (cleanupWithdrawalStep sw.joint.enroll hostingNodeId (if useCust then some nodeOp else none))
            (sw.joint.acp, sw.quarantinedRelations, [])).2.1,
          f.resource ≠ "nodes" ∧ f.relation ≠ "runtime_writer" ∧ f.relation ≠ "runtime_reader" :=
        fun f hf => hQNoNode f (hClean.2.2 f hf)
      have hCleanQActors : ∀ f ∈ (sw.pendingWithdrawals.foldl
            (cleanupWithdrawalStep sw.joint.enroll hostingNodeId (if useCust then some nodeOp else none))
            (sw.joint.acp, sw.quarantinedRelations, [])).2.1,
          f.resource = "tenants" →
          (f.relation = "tenant_owner" ∨ f.relation = "administrator" ∨ f.relation = "member") →
          ∃ x, f.subject = .actor x :=
        fun f hf hR hRN => hQActors f (hClean.2.2 f hf) hR hRN
      have hCleanQTenEx : ∀ f ∈ (sw.pendingWithdrawals.foldl
            (cleanupWithdrawalStep sw.joint.enroll hostingNodeId (if useCust then some nodeOp else none))
            (sw.joint.acp, sw.quarantinedRelations, [])).2.1,
          f.resource = "tenants" →
          ∃ o ∈ (sw.pendingWithdrawals.foldl
            (cleanupWithdrawalStep sw.joint.enroll hostingNodeId (if useCust then some nodeOp else none))
            (sw.joint.acp, sw.quarantinedRelations, [])).1.objects,
            o.resource = "tenants" ∧ o.id = f.id := by
        intro f hf hR
        obtain ⟨o, ho, hoR, hoI⟩ := hQTenEx f (hClean.2.2 f hf) hR
        exact ⟨o, by rw [hClean.1]; exact ho, hoR, hoI⟩
      by_cases hPend : (completeWithdrawalCleanup
          { sw with
            pendingApprovals := sw.pendingApprovals.filter fun pa =>
              match pa.target with | .tenant t' _ => t' != t | .node _ => true
            cancelledRequestIds := (sw.pendingApprovals.filter fun pa =>
              match pa.target with | .tenant t' _ => t' == t | .node _ => false).map (·.request) ++ sw.cancelledRequestIds }
          hostingNodeId (if useCust then some nodeOp else none)).pendingWithdrawals.any (fun pw =>
            match pw.target with | .tenant t' _ => t' == t | .node _ => false) = true
      · rw [if_pos hPend]
        dsimp only [completeWithdrawalCleanup]
        exact ⟨hCleanInv, hCleanQNoNode, hCleanQActors, hCleanQTenEx⟩
      · rw [if_neg hPend]
        dsimp only [completeWithdrawalCleanup]
        set cAcp := (sw.pendingWithdrawals.foldl
          (cleanupWithdrawalStep sw.joint.enroll hostingNodeId (if useCust then some nodeOp else none))
          (sw.joint.acp, sw.quarantinedRelations, [])).1
        set cQ := (sw.pendingWithdrawals.foldl
          (cleanupWithdrawalStep sw.joint.enroll hostingNodeId (if useCust then some nodeOp else none))
          (sw.joint.acp, sw.quarantinedRelations, [])).2.1
        obtain ⟨hCObjInv, hCRelInv, hCAdmActors, hCUniq, hCTenActors, hCTenUniq, hCTenRelEx⟩ := hCleanInv
        have hKeepSecretCust : ∀ d, isSecretCustodian cAcp d = true →
            (actorTenants cAcp d).isEmpty = true →
            allowed 6 cAcp d "nodes" hostingNodeId "update" = false →
            (actorTenants { cAcp with
              objects := ⟨"tenant_registrations", t, nodeOp⟩ :: cAcp.objects
              relations :=
                ((cQ.filter (quarantinedBelongsToTenant { cAcp with
                    objects := ⟨"tenant_registrations", t, nodeOp⟩ :: cAcp.objects
                    relations := ⟨"tenant_registrations", t, "parent", .object "nodes" hostingNodeId⟩ :: cAcp.relations }
                  cQ t)).filter (restoreRelationAdmitted hostingNodeId cAcp)) ++
                ⟨"tenant_registrations", t, "parent", .object "nodes" hostingNodeId⟩ :: cAcp.relations } d).isEmpty = true ∧
            allowed 6 { cAcp with
              objects := ⟨"tenant_registrations", t, nodeOp⟩ :: cAcp.objects
              relations :=
                ((cQ.filter (quarantinedBelongsToTenant { cAcp with
                    objects := ⟨"tenant_registrations", t, nodeOp⟩ :: cAcp.objects
                    relations := ⟨"tenant_registrations", t, "parent", .object "nodes" hostingNodeId⟩ :: cAcp.relations }
                  cQ t)).filter (restoreRelationAdmitted hostingNodeId cAcp)) ++
                ⟨"tenant_registrations", t, "parent", .object "nodes" hostingNodeId⟩ :: cAcp.relations }
              d "nodes" hostingNodeId "update" = false := by
          intro d hCust hEmp hNoAdm
          constructor
          · rw [actorTenants_empty_iff] at hEmp ⊢
            intro o ho hR
            have hoOld : o ∈ cAcp.objects := by
              rcases List.mem_cons.mp ho with rfl | ho'
              · simp at hR
              · exact ho'
            refine tenant_read_false_preserved (hEmp o hoOld hR) hCTenUniq hCTenActors ?_ ?_
            · intro o' ho' hR' _
              rcases List.mem_cons.mp ho' with rfl | ho''
              · simp at hR'
              · exact ho''
            · intro f hf hFR _ _
              simp only [List.mem_append, List.mem_cons, List.mem_filter] at hf
              rcases hf with ⟨_, hDisj⟩ | rfl | hOld
              · right
                unfold restoreRelationAdmitted at hDisj
                cases hSubj : f.subject with
                | actor x =>
                  rw [hSubj] at hDisj
                  simp only [Bool.and_eq_true, Bool.not_eq_true'] at hDisj
                  refine ⟨x, rfl, ?_⟩
                  intro hEq; subst hEq; rw [hCust] at hDisj; exact Bool.false_ne_true hDisj.1.1.symm
                | wildcard => rw [hSubj] at hDisj; simp [hFR] at hDisj
                | object _ _ => rw [hSubj] at hDisj; simp [hFR] at hDisj
                | entitySet _ _ _ => rw [hSubj] at hDisj; simp [hFR] at hDisj
              · simp at hFR
              · exact Or.inl hOld
          · refine nodes_update_false_preserved hNoAdm hCUniq hCAdmActors ?_ ?_
            · intro o' ho' hR' _
              rcases List.mem_cons.mp ho' with rfl | ho''
              · simp at hR'
              · exact ho''
            · intro f hf hFR _ _
              simp only [List.mem_append, List.mem_cons, List.mem_filter] at hf
              rcases hf with ⟨⟨hfQ, _⟩, _⟩ | rfl | hOld
              · exact absurd hFR (hCleanQNoNode f hfQ).1
              · simp at hFR
              · exact Or.inl hOld
        refine ⟨⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩, ?_, ?_, ?_⟩
        · intro o ho hSec
          rcases List.mem_cons.mp ho with rfl | ho'
          · simp [isSecretResource] at hSec
          · obtain ⟨hNC, hEmp, hNoAdm⟩ := hCObjInv o ho' hSec
            have hK := hKeepSecretCust o.owner (isSecretCustodian_of_obj ho' hSec) hEmp hNoAdm
            exact ⟨hNC, hK.1, hK.2⟩
        · intro f hf hSec hRtw
          simp only [List.mem_append, List.mem_cons, List.mem_filter] at hf
          rcases hf with ⟨⟨hfQ, _⟩, _⟩ | rfl | hfOld
          · exact absurd hRtw (hCleanQNoNode f hfQ).2.1
          · simp at hRtw
          · obtain ⟨d, hSubj, hNC, hEmp, hNoAdm⟩ := hCRelInv f hfOld hSec hRtw
            have hK := hKeepSecretCust d (isSecretCustodian_of_rtw hfOld hSec hRtw hSubj) hEmp hNoAdm
            exact ⟨d, hSubj, hNC, hK.1, hK.2⟩
        · intro f hf hR hI hA
          simp only [List.mem_append, List.mem_cons, List.mem_filter] at hf
          rcases hf with ⟨⟨hfQ, _⟩, _⟩ | rfl | hfOld
          · exact absurd hR (hCleanQNoNode f hfQ).1
          · simp at hR
          · exact hCAdmActors f hfOld hR hI hA
        · intro o₁ h₁ o₂ h₂ hR₁ hI₁ hR₂ hI₂
          have h₁' : o₁ ∈ cAcp.objects := by rcases List.mem_cons.mp h₁ with rfl | h' <;> first | simp at hR₁ | exact h'
          have h₂' : o₂ ∈ cAcp.objects := by rcases List.mem_cons.mp h₂ with rfl | h' <;> first | simp at hR₂ | exact h'
          exact hCUniq o₁ h₁' o₂ h₂' hR₁ hI₁ hR₂ hI₂
        · intro f hf hR hRN
          simp only [List.mem_append, List.mem_cons, List.mem_filter] at hf
          rcases hf with ⟨⟨hfQ, _⟩, _⟩ | rfl | hfOld
          · exact hCleanQActors f hfQ hR hRN
          · simp at hR
          · exact hCTenActors f hfOld hR hRN
        · intro o₁ h₁ o₂ h₂ hR₁ hR₂ hId
          have h₁' : o₁ ∈ cAcp.objects := by rcases List.mem_cons.mp h₁ with rfl | h' <;> first | simp at hR₁ | exact h'
          have h₂' : o₂ ∈ cAcp.objects := by rcases List.mem_cons.mp h₂ with rfl | h' <;> first | simp at hR₂ | exact h'
          exact hCTenUniq o₁ h₁' o₂ h₂' hR₁ hR₂ hId
        · intro f hf hR
          simp only [List.mem_append, List.mem_cons, List.mem_filter] at hf
          rcases hf with ⟨⟨hfQ, _⟩, _⟩ | rfl | hfOld
          · obtain ⟨o, ho, hoR, hoI⟩ := hCleanQTenEx f hfQ hR
            exact ⟨o, List.mem_cons_of_mem _ ho, hoR, hoI⟩
          · simp at hR
          · obtain ⟨o, ho, hoR, hoI⟩ := hCTenRelEx f hfOld hR
            exact ⟨o, List.mem_cons_of_mem _ ho, hoR, hoI⟩
        · intro f hf
          exact hCleanQNoNode f (List.mem_filter.mp hf).1
        · intro f hf hR hRN
          exact hCleanQActors f (List.mem_filter.mp hf).1 hR hRN
        · intro f hf hR
          obtain ⟨o, ho, hoR, hoI⟩ := hCleanQTenEx f (List.mem_filter.mp hf).1 hR
          exact ⟨o, List.mem_cons_of_mem _ ho, hoR, hoI⟩
    · exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
  | revokeMember actor t member =>
    unfold revokeMemberStaged
    dsimp only
    split
    · refine ⟨secretCustody_of_sub_state hLive (fun _ h _ => h)
        (fun f hf _ => (List.mem_filter.mp hf).1)
        (fun f hf hR => hTenRelOld f (List.mem_filter.mp hf).1 hR),
        fun f hf => hQNoNode f (List.mem_filter.mp hf).1,
        fun f hf hR hRN => hQActors f (List.mem_filter.mp hf).1 hR hRN,
        fun f hf hR => hQTenEx f (List.mem_filter.mp hf).1 hR⟩
    · exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
  | revokeRel actor rel =>
    unfold revokeRelationStaged
    dsimp only
    split
    · refine ⟨secretCustody_of_sub_state hLive (fun _ h _ => h)
        (fun f hf _ => (List.mem_filter.mp hf).1)
        (fun f hf hR => hTenRelOld f (List.mem_filter.mp hf).1 hR),
        fun f hf => hQNoNode f (List.mem_filter.mp hf).1,
        fun f hf hR hRN => hQActors f (List.mem_filter.mp hf).1 hR hRN,
        fun f hf hR => hQTenEx f (List.mem_filter.mp hf).1 hR⟩
    · exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
  | recoverOwner coldRoot t newOwner =>
    unfold recoverOrphanedTenantOwnerStaged
    dsimp only
    split
    · rename_i hCond
      simp only [Bool.and_eq_true, Bool.not_eq_true'] at hCond
      have hNotSecCustComb : isSecretCustodian (combinedAcp sw) newOwner = false := hCond.2
      have hNotSecCustLive : isSecretCustodian sw.joint.acp newOwner = false := by
        unfold isSecretCustodian at hNotSecCustComb ⊢
        dsimp only [combinedAcp] at hNotSecCustComb
        simp only [Bool.or_eq_false_iff, List.any_eq_false, List.mem_append] at hNotSecCustComb ⊢
        exact ⟨hNotSecCustComb.1, fun f hf => hNotSecCustComb.2 f (Or.inl hf)⟩
      have hTenExBool : sw.joint.acp.objects.any (fun o => o.resource == "tenants" && o.id == t) = true :=
        hCond.1.1.1.1.1.1.2
      have hTenEx : ∃ o ∈ sw.joint.acp.objects, o.resource = "tenants" ∧ o.id = t := by
        simp only [List.any_eq_true, Bool.and_eq_true, beq_iff_eq] at hTenExBool
        rcases hTenExBool with ⟨o, ho, hR, hI⟩
        exact ⟨o, ho, hR, hI⟩
      split
      · exact ⟨secretCustody_add_tenant_owner hLive t newOwner hTenEx hNotSecCustLive,
               hQNoNode, hQActors, hQTenEx⟩
      · refine ⟨hLive, ?_, ?_, ?_⟩
        · intro f hf
          rcases List.mem_cons.mp hf with rfl | hf'
          · simp
          · exact hQNoNode f hf'
        · intro f hf hR hRN
          rcases List.mem_cons.mp hf with rfl | hf'
          · exact ⟨newOwner, rfl⟩
          · exact hQActors f hf' hR hRN
        · intro f hf hR
          rcases List.mem_cons.mp hf with rfl | hf'
          · exact hTenEx
          · exact hQTenEx f hf' hR
    · exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
  | purgeSecret actor t secretId =>
    unfold purgeSuspendedSecretStaged
    dsimp only
    split
    · refine ⟨secretCustody_of_sub_state hLive
        (fun o ho _ => (List.mem_filter.mp ho).1)
        (fun f hf _ => (List.mem_filter.mp hf).1)
        (fun f hf hR => by
          obtain ⟨o, ho, hoR, hoI⟩ := hTenRelOld f (List.mem_filter.mp hf).1 hR
          exact ⟨o, List.mem_filter.mpr ⟨ho, by simp [hoR]⟩, hoR, hoI⟩),
        fun f hf => hQNoNode f (List.mem_filter.mp hf).1,
        fun f hf hR hRN => hQActors f (List.mem_filter.mp hf).1 hR hRN,
        fun f hf hR => by
          obtain ⟨o, ho, hoR, hoI⟩ := hQTenEx f (List.mem_filter.mp hf).1 hR
          exact ⟨o, List.mem_filter.mpr ⟨ho, by simp [hoR]⟩, hoR, hoI⟩⟩
    · exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩
  | cleanup custOp =>
    unfold completeWithdrawalCleanup
    dsimp only
    have hClean := cleanupWithdrawalFold_sub_live sw.joint.enroll hostingNodeId custOp
      sw.pendingWithdrawals (sw.joint.acp, sw.quarantinedRelations, [])
    refine ⟨secretCustody_of_sub_state hLive
      (fun o ho _ => by rw [hClean.1] at ho; exact ho)
      (fun f hf _ => hClean.2.1 f hf)
      (fun f hf hR => by
        obtain ⟨o, ho, hoR, hoI⟩ := hTenRelOld f (hClean.2.1 f hf) hR
        exact ⟨o, by rw [hClean.1]; exact ho, hoR, hoI⟩),
      fun f hf => hQNoNode f (hClean.2.2 f hf),
      fun f hf hR hRN => hQActors f (hClean.2.2 f hf) hR hRN,
      fun f hf hR => by
        obtain ⟨o, ho, hoR, hoI⟩ := hQTenEx f (hClean.2.2 f hf) hR
        exact ⟨o, by rw [hClean.1]; exact ho, hoR, hoI⟩⟩
  | deleteObj actor res id =>
    unfold deleteStagedObject
    dsimp only
    split
    · rename_i hCond
      simp only [Bool.and_eq_true] at hCond
      have hPerm := hCond.2
      refine ⟨secretCustody_of_sub_state hLive ?_ ?_ ?_, ?_, ?_, ?_⟩
      · intro o ho _
        dsimp only [admittedDelete] at ho
        simp only [hPerm, ↓reduceIte, List.mem_filter] at ho
        exact ho.1
      · intro f hf _
        dsimp only [admittedDelete] at hf
        simp only [hPerm, ↓reduceIte, List.mem_filter] at hf
        exact hf.1
      · intro f hf hR
        dsimp only [admittedDelete] at hf ⊢
        simp only [hPerm, ↓reduceIte, List.mem_filter] at hf ⊢
        obtain ⟨o, ho, hoR, hoI⟩ := hTenRelOld f hf.1 hR
        exact ⟨o, ⟨ho, by rw [hoR, hoI, ← hR]; exact hf.2⟩, hoR, hoI⟩
      · intro f hf
        exact hQNoNode f (List.mem_filter.mp hf).1
      · intro f hf hR hRN
        exact hQActors f (List.mem_filter.mp hf).1 hR hRN
      · intro f hf hR
        dsimp only [admittedDelete]
        simp only [hPerm, ↓reduceIte, List.mem_filter]
        obtain ⟨hfOld, hNotTarget⟩ := List.mem_filter.mp hf
        simp only [Bool.and_eq_true] at hNotTarget
        obtain ⟨o, ho, hoR, hoI⟩ := hQTenEx f hfOld hR
        exact ⟨o, ⟨ho, by rw [hoR, hoI, ← hR]; exact hNotTarget.1⟩, hoR, hoI⟩
    · exact ⟨hLive, hQNoNode, hQActors, hQTenEx⟩

/-- **End-to-End Live Staged Secret Custody & Non-Disclosure Across Suspend/Reactivate
(`staged_reachable_secret_custody_and_non_disclosure`):**
From ANY initial `StagedWorld` satisfying `LiveSecretCustodyInvariant` (such as
`initialNodeState` with empty quarantine), across ANY finite `StagedReachable`
sequence of live admitted steps (`admitLive`), staged approvals/commits/withdrawals,
suspensions, reactivations, member revocations, orphan recoveries, secret purges,
withdrawal cleanups, and staged deletions:
1. `LiveSecretCustodyInvariant hostingNodeId sw'` holds (`SecretCustodyInvariant`
   on live `sw'.joint.acp` AND `QuarantineWellFormed sw'`), AND
2. For EVERY secret resource (`secret_configuration` or `tenant_secret_configuration`),
   EVERY actor `a` that is a custodian, a live tenant member
   (`(actorTenants sw'.joint.acp a).isEmpty = false`), OR a node administrator
   (`allowed 6 sw'.joint.acp a "nodes" hostingNodeId "update" = true`) has
   **`allowed 6 sw'.joint.acp a res id "read" = false`**! -/
theorem staged_reachable_secret_custody_and_non_disclosure
    {hostingNodeId : String} {sw₀ sw' : StagedWorld}
    (hInit : LiveSecretCustodyInvariant hostingNodeId sw₀)
    (hReach : StagedReachable hostingNodeId sw₀ sw') :
    LiveSecretCustodyInvariant hostingNodeId sw' ∧
    (∀ (a : DID) (res id : String),
      isSecretResource res = true →
      (isCustodianDid a = true ∨
        (actorTenants sw'.joint.acp a).isEmpty = false ∨
        allowed 6 sw'.joint.acp a "nodes" hostingNodeId "update" = true) →
      allowed 6 sw'.joint.acp a res id "read" = false) := by
  have hInv : LiveSecretCustodyInvariant hostingNodeId sw' := by
    induction hReach with
    | refl _ => exact hInit
    | step hStep _ ih => exact ih (staged_step_preserves_live_secret_custody hInit hStep)
  refine ⟨hInv, ?_⟩
  intro a res id hSec hDisj
  exact secretCustody_non_disclosure hInv.1 a res id hSec hDisj

private theorem stagedReachable_trans {hostingNodeId : String} {a b c : StagedWorld}
    (hab : StagedReachable hostingNodeId a b) (hbc : StagedReachable hostingNodeId b c) :
    StagedReachable hostingNodeId a c := by
  induction hab with
  | refl _ => exact hbc
  | step s _ ih => exact .step s (ih hbc)

theorem stagedReachable_admitGrantAs (hostingNodeId : String) (sw : StagedWorld) (actor : DID)
    (actingTenant : Option TenantId) (rel : Relation)
    (hNotWithdrawn : ∀ pw ∈ sw.pendingWithdrawals, pw.member ≠ actor) :
    StagedReachable hostingNodeId sw
      { sw with joint := { sw.joint with acp := admittedGrantAs hostingNodeId 6 sw.joint.acp actor actingTenant rel } } := by
  have hOr := admittedGrantAs_is_step_or_noop hostingNodeId sw.joint.acp actor actingTenant rel
  rcases hOr with hEq | hSt
  · rw [hEq]
    exact .refl sw
  · have hObjEq : (admittedGrantAs hostingNodeId 6 sw.joint.acp actor actingTenant rel).objects = sw.joint.acp.objects := by
      unfold admittedGrantAs admittedGrant; split <;> (try split) <;> rfl
    have hRelKeep : ∀ f ∈ sw.joint.acp.relations,
        f ∈ (admittedGrantAs hostingNodeId 6 sw.joint.acp actor actingTenant rel).relations := by
      intro f hf
      unfold admittedGrantAs admittedGrant
      split
      · split
        · exact List.mem_cons_of_mem _ hf
        · exact hf
      · exact hf
    exact .step (.admitLive sw actor _ hSt
      (fun o ho => by rw [hObjEq]; exact ho)
      hRelKeep
      hNotWithdrawn
      (fun t ⟨o, ho, hR, hI⟩ => Or.inl ⟨o, by rw [hObjEq] at ho; exact ho, hR, hI⟩)) (.refl _)

theorem stagedReachable_admitCreateSecret (hostingNodeId : String) (sw : StagedWorld)
    (requester runtimeDid : DID) (actingTenant : Option TenantId)
    (res id parentRes parentId : String)
    (hNotWithdrawn : ∀ pw ∈ sw.pendingWithdrawals, pw.member ≠ requester) :
    StagedReachable hostingNodeId sw
      { sw with joint := { sw.joint with
          acp := admittedCreateSecret hostingNodeId sw.joint.acp requester runtimeDid actingTenant res id parentRes parentId } } := by
  have hOr := admittedCreateSecret_is_step_or_noop hostingNodeId sw.joint.acp requester runtimeDid actingTenant res id parentRes parentId
  rcases hOr with hEq | hSt
  · rw [hEq]
    exact .refl sw
  · have hNoDrop : ∀ o ∈ sw.joint.acp.objects,
        o ∈ (admittedCreateSecret hostingNodeId sw.joint.acp requester runtimeDid actingTenant res id parentRes parentId).objects := by
      intro o ho
      unfold admittedCreateSecret; dsimp only
      split
      · exact List.mem_cons_of_mem _ ho
      · exact ho
    have hRelKeep : ∀ f ∈ sw.joint.acp.relations,
        f ∈ (admittedCreateSecret hostingNodeId sw.joint.acp requester runtimeDid actingTenant res id parentRes parentId).relations := by
      intro f hf
      unfold admittedCreateSecret; dsimp only
      split
      · split
        · exact List.mem_cons_of_mem _ (List.mem_cons_of_mem _ (List.mem_cons_of_mem _ hf))
        · exact List.mem_cons_of_mem _ (List.mem_cons_of_mem _ hf)
      · exact hf
    have hNoReg : ∀ t,
        (∃ o ∈ (admittedCreateSecret hostingNodeId sw.joint.acp requester runtimeDid actingTenant res id parentRes parentId).objects,
          o.resource = "tenant_registrations" ∧ o.id = t) →
        (∃ o ∈ sw.joint.acp.objects, o.resource = "tenant_registrations" ∧ o.id = t) ∨
        ((∀ f ∈ sw.quarantinedRelations,
            quarantinedBelongsToTenant sw.joint.acp sw.quarantinedRelations t f = false) ∧
          (∀ pw ∈ sw.pendingWithdrawals,
            match pw.target with | .tenant t' _ => t' ≠ t | .node _ => True)) := by
      intro t ⟨o, ho, hR, hI⟩
      left
      unfold admittedCreateSecret at ho; dsimp only at ho
      split at ho
      · rename_i hCond
        simp only [Bool.and_eq_true] at hCond
        have hSec : isSecretResource res = true := hCond.1.1.1.1.1.1.1.1.1.1.1.1
        rcases List.mem_cons.mp ho with rfl | ho'
        · dsimp only at hR; rw [hR] at hSec; simp [isSecretResource] at hSec
        · exact ⟨o, ho', hR, hI⟩
      · exact ⟨o, ho, hR, hI⟩
    exact .step (.admitLive sw requester _ hSt hNoDrop hRelKeep hNotWithdrawn hNoReg) (.refl _)

/-- **Restore Guard Theorem (`restoreRelationAdmitted_blocks_custodian_and_dup_executor`):**
`restoreRelationAdmitted` ALWAYS drops:
1. ANY direct `.actor d` relation (tenants, `tenant_agents#executor`, private
   `creator`, backend `uses`) when `d` holds `isSecretCustodian` or
   `isRuntimeReader` in `liveAcp`, AND
2. ANY `tenant_agents#executor` relation for `.actor d` when `d` ALREADY holds
   `tenant_agents#executor` on another agent in `liveAcp`! -/
theorem restoreRelationAdmitted_blocks_custodian_and_dup_executor
    (hostingNodeId : String) (liveAcp : State) (f : Relation) (d : DID)
    (hActor : f.subject = .actor d) :
    ((isSecretCustodian liveAcp d = true ∨ isRuntimeReader liveAcp hostingNodeId d = true) →
      restoreRelationAdmitted hostingNodeId liveAcp f = false) ∧
    (f.resource = "tenant_agents" → f.relation = "executor" →
      (∃ r ∈ liveAcp.relations,
        r.resource = "tenant_agents" ∧ r.relation = "executor" ∧ r.subject = .actor d) →
      restoreRelationAdmitted hostingNodeId liveAcp f = false) := by
  constructor
  · intro hDisj
    unfold restoreRelationAdmitted
    rw [hActor]
    rcases hDisj with h | h <;> simp [h]
  · intro hRes hRel ⟨r, hr, hRR, hRRel, hRSubj⟩
    have hAny : liveAcp.relations.any (fun r =>
        r.resource == "tenant_agents" && r.relation == "executor" && r.subject == .actor d) = true := by
      rw [List.any_eq_true]
      have hSubjEq : (Identity.Household.Subject.actor d == Identity.Household.Subject.actor d) = true := by
        show (d == d) = true; simp
      exact ⟨r, hr, by simp [hRR, hRRel, hRSubj, hSubjEq]⟩
    unfold restoreRelationAdmitted
    rw [hActor]
    simp [hRes, hRel, hAny]

/-- **Constructive Reachability Witness (`scenario_f_is_staged_reachable`):**
Proves constructively that the suspend -> `admitLive` grant
`nodes#runtime_reader` -> `admitLive` `createSecret` -> `reactivateTenant`
interleaving IS `StagedReachable`, AND that `reactivateTenant`'s
`restoreRelationAdmitted` drops `member-a`'s quarantined tenant membership
and any direct actor relations while preserving live secret non-disclosure! -/
theorem scenario_f_is_staged_reachable :
    let sw0 : StagedWorld := ⟨⟨⟨[], []⟩, twoTenantWitness, fun _ => recipientHolder .tenantMember⟩, [], [], [], []⟩
    let sw1 := suspendTenantStaged sw0 "node-1" "node-admin" "tenant-a"
    let sw2 : StagedWorld := { sw1 with joint := { sw1.joint with
      acp := admittedGrantAs "node-1" 6 sw1.joint.acp "op" none
        ⟨"nodes", "node-1", "runtime_reader", .actor "member-a"⟩ } }
    let sw3 : StagedWorld := { sw2 with joint := { sw2.joint with
      acp := admittedCreateSecret "node-1" sw2.joint.acp "node-admin" "member-a" none
        "secret_configuration" "ns-cross" "nodes" "node-1" } }
    let sw4 := reactivateTenant sw3 "node-1" "node-admin" "tenant-a" false
    StagedReachable "node-1" sw0 sw4 ∧
    allowed 6 sw4.joint.acp "member-a" "tenants" "tenant-a" "read" = false ∧
    allowed 6 sw4.joint.acp "user-a" "secret_configuration" "ns-cross" "read" = false := by
  refine ⟨?_, by decide, by decide⟩
  exact .step (.suspend _ "node-admin" "tenant-a")
    (stagedReachable_trans
      (stagedReachable_admitGrantAs "node-1" _ "op" none
        ⟨"nodes", "node-1", "runtime_reader", .actor "member-a"⟩ (fun _ h => nomatch h))
      (stagedReachable_trans
        (stagedReachable_admitCreateSecret "node-1" _ "node-admin" "member-a" none
          "secret_configuration" "ns-cross" "nodes" "node-1" (fun _ h => nomatch h))
        (.step (.reactivate _ "node-admin" "tenant-a" false) (.refl _))))

/-- **Crash + Suspension Between Approval & Grant Commit Aborts Cleanly
(`staged_approval_aborts_if_suspended_before_commit`):**
If a tenant is suspended after `stageApproval` (before `commitApprovalGrant`),
retrying `commitApprovalGrant` drops the staged approval and leaves `joint`
completely unchanged! -/
theorem staged_approval_aborts_if_suspended_before_commit
    (sw : StagedWorld) (hostingNodeId : String) (request : String) (pa : PendingApproval)
    (tenantId : TenantId) (role : UserEnrollmentRole)
    (hFound : sw.pendingApprovals.find? (·.request == request) = some pa)
    (hTarget : pa.target = .tenant tenantId role)
    (hSusp : tenantActive sw.joint.acp hostingNodeId tenantId = false) :
    (commitApprovalGrant sw hostingNodeId request).joint = sw.joint := by
  unfold commitApprovalGrant
  rw [hFound]
  dsimp only
  split
  · rfl
  · simp [hTarget, suspended_tenant_joint_enroll_is_noop, hSusp]

/-- **Failed Withdrawal Blocks Reactivation (`reactivation_refused_while_withdrawals_pending`):**
If `completeWithdrawalCleanup` cannot remove a pending withdrawal for `tenantId`
(from BOTH live ACP AND `quarantinedRelations`), `reactivateTenant` NEVER
restores `tenant_registrations` `tenantId`! -/
theorem reactivation_refused_while_withdrawals_pending
    (sw : StagedWorld) (hostingNodeId : String) (nodeOp : DID) (tenantId : TenantId)
    (useNodeOpCustodianCleanup : Bool)
    (hSusp : tenantActive sw.joint.acp hostingNodeId tenantId = false)
    (hStillPending :
      let custodianOp := if useNodeOpCustodianCleanup then some nodeOp else none
      let cancelled := (sw.pendingApprovals.filter fun pa =>
        match pa.target with | .tenant t _ => t == tenantId | .node _ => false).map (·.request)
      let purged := sw.pendingApprovals.filter fun pa =>
        match pa.target with | .tenant t _ => t != tenantId | .node _ => true
      let cleaned := completeWithdrawalCleanup
        { sw with pendingApprovals := purged, cancelledRequestIds := cancelled ++ sw.cancelledRequestIds }
        hostingNodeId custodianOp
      cleaned.pendingWithdrawals.any (fun pw =>
        match pw.target with | .tenant t _ => t == tenantId | .node _ => false) = true) :
    tenantActive (reactivateTenant sw hostingNodeId nodeOp tenantId useNodeOpCustodianCleanup).joint.acp
      hostingNodeId tenantId = false := by
  let custodianOperator := if useNodeOpCustodianCleanup then some nodeOp else none
  unfold reactivateTenant
  dsimp only
  dsimp only at hStillPending
  split
  · try rw [if_pos hStillPending]
    have hStepObjs : ∀ (e : EnrollmentState) (acc : State × List Relation × List PendingWithdrawal) (pw : PendingWithdrawal),
        (cleanupWithdrawalStep e hostingNodeId custodianOperator acc pw).1.objects = acc.1.objects := by
      intro e acc pw
      rcases acc with ⟨acp, q, rem⟩
      unfold cleanupWithdrawalStep
      dsimp only
      split
      · rfl
      · by_cases hDo : ((targetAcpRelation pw.member pw.target).relation != "parent" &&
            cleanupWithdrawalAuthorized hostingNodeId custodianOperator acp q pw) = true
        · simp only [hDo, ↓reduceIte]
          split
          · split <;> rfl
          · rfl
        · simp only [hDo, ↓reduceIte]
          rfl
    have hStepSub : ∀ (e : EnrollmentState) (acc : State × List Relation × List PendingWithdrawal) (pw : PendingWithdrawal) (f : Relation),
        f ∈ (cleanupWithdrawalStep e hostingNodeId custodianOperator acc pw).1.relations → f ∈ acc.1.relations := by
      intro e acc pw f hf
      rcases acc with ⟨acp, q, rem⟩
      unfold cleanupWithdrawalStep at hf
      dsimp only at hf
      split at hf
      · exact hf
      · by_cases hDo : ((targetAcpRelation pw.member pw.target).relation != "parent" &&
            cleanupWithdrawalAuthorized hostingNodeId custodianOperator acp q pw) = true
        · simp only [hDo, ↓reduceIte] at hf
          split at hf
          · split at hf
            · simp only [stripMemberRelationsInTenant] at hf
              exact (List.mem_filter.mp (List.mem_filter.mp hf).1).1
            · exact (List.mem_filter.mp hf).1
          · exact (List.mem_filter.mp hf).1
        · simp only [hDo, ↓reduceIte] at hf
          exact hf
    have hFoldObjs : ∀ (e : EnrollmentState) (l : List PendingWithdrawal)
        (acc : State × List Relation × List PendingWithdrawal),
        (l.foldl (cleanupWithdrawalStep e hostingNodeId custodianOperator) acc).1.objects = acc.1.objects := by
      intro e l
      induction l with
      | nil => intro acc; rfl
      | cons pw rest ih =>
        intro acc
        simp only [List.foldl_cons]
        rw [ih, hStepObjs]
    have hFoldSub : ∀ (e : EnrollmentState) (l : List PendingWithdrawal)
        (acc : State × List Relation × List PendingWithdrawal) (f : Relation),
        f ∈ (l.foldl (cleanupWithdrawalStep e hostingNodeId custodianOperator) acc).1.relations → f ∈ acc.1.relations := by
      intro e l
      induction l with
      | nil => intro acc f hf; exact hf
      | cons pw rest ih =>
        intro acc f hf
        simp only [List.foldl_cons] at hf
        exact hStepSub e acc pw f (ih _ f hf)
    unfold tenantActive at hSusp ⊢
    dsimp only [completeWithdrawalCleanup]
    rw [hFoldObjs]
    simp only [Bool.and_eq_false_iff] at hSusp ⊢
    rcases hSusp with (hNoObj | hNoPar) | hNoTenant
    · exact Or.inl (Or.inl hNoObj)
    · left; right
      simp only [List.any_eq_false] at hNoPar ⊢
      intro f hf
      exact hNoPar f (hFoldSub _ _ _ f hf)
    · right
      simp only [List.any_eq_false] at hNoTenant ⊢
      intro f hf
      exact hNoTenant f (hFoldSub _ _ _ f hf)
  · exact hSusp

/-- End-to-end hardened unified ACP + Quarantine + NAC + Approvals + Withdrawals +
Secret Purge + Reactivation witness on ONE `StagedWorld` covering ALL Codex &
Opus Round 1 + Round 2 + Round 3 counterexamples:
1. Manager (`mgr-a`) revoked BEFORE `sub-a` (whom `mgr-a` approved and who created
   private session `sess-sub`!) while natively suspended (quarantining ACP AND
   revoking NAC for single-tenant members!):
   - Unauthorized `custodianOperator := some "member-b"` is REFUSED (Opus N2!)!
   - `custodianOperator := none` RETAINS `req-sub` and REFUSES reactivation!
   - `purgeSuspendedSecretStaged` deletes `secret-a` directly on the unified state!
   - Authorized `custodianOperator := some "node-admin"` cleans BOTH `mgr-a` and
     `sub-a` (including `sub-a`'s `sessions#creator`!) from live ACP + quarantine,
     reactivates cleanly with `user-a` & `eng-a` ACP+NAC restored, and leaves
     ZERO raw `allowed` (even on `sess-sub`!) and ZERO NAC for `mgr-a`/`sub-a`!
2. Multi-tenant `user-a` (also in Tenant B, keeping NAC via B!) STILL gets raw
   `allowed = false` on `tools-a` and `sess-a` while Tenant A is suspended!
3. Pending withdrawal blocks re-enrollment AND blocks withdrawn approver `co-a`!
4. Pre-suspension staged approval cancelled by `suspendTenantStaged` leaves a
   tombstone; unauthorized `member-b` calling `stageWithdrawal`,
   `suspendTenantStaged`, or `reactivateTenant` is a COMPLETE NO-OP!
5. Full `.node` staged approval -> commit -> withdrawal -> cleanup lifecycle works! -/
theorem staged_crash_retry_suspension_and_reactivation_witness :
    let nac0 : DID → Holder := fun d =>
      if d == "eng-a" then recipientHolder .tenantEngineer
      else if d == "node-admin" then recipientHolder .adminUser
      else recipientHolder .tenantMember
    let sUserAInB := admittedGrant "node-1" 6 Identity.Tenant.twoTenantWitness "user-b"
      ⟨"tenants", "tenant-b", "member", .actor "user-a"⟩
    let sw0 : StagedWorld := ⟨⟨⟨[], []⟩, sUserAInB, nac0⟩, [], [], [], []⟩
    -- Scenario A: user-a enrolls mgr-a; mgr-a enrolls sub-a; sub-a creates private sess-sub;
    -- native suspend (quarantines tuples + revokes NAC!); purge secret-a; stageWithdrawal sub-a then mgr-a!
    let swM1 := commitApprovalGrant (stageApproval sw0 "node-1" "user-a" "req-mgr" "mgr-a" (.tenant "tenant-a" .owner)) "node-1" "req-mgr"
    let swM2 := commitApprovalGrant (stageApproval swM1 "node-1" "mgr-a" "req-sub" "sub-a" (.tenant "tenant-a" .owner)) "node-1" "req-sub"
    let swM2Sess : StagedWorld :=
      { swM2 with
        joint :=
          { swM2.joint with
            acp := admittedCreate "node-1" swM2.joint.acp "sub-a" "sessions" "sess-sub" "tenant_agents" "eng-a" } }
    let swMSusp := suspendTenantStaged swM2Sess "node-1" "node-admin" "tenant-a"
    let swMPurged := purgeSuspendedSecretStaged swMSusp "node-1" "user-a" "tenant-a" "secret-a"
    let swMW1 := stageWithdrawal swMPurged "mgr-a" "req-sub"
    let swMW2 := stageWithdrawal swMW1 "user-a" "req-mgr"
    let swUnauthCustodian := completeWithdrawalCleanup swMW2 "node-1" (some "member-b")
    let swBlockedReact := reactivateTenant swMW2 "node-1" "node-admin" "tenant-a" false
    let swCustodianReact := reactivateTenant swMW2 "node-1" "node-admin" "tenant-a" true
    -- Scenario B: pending withdrawal blocks re-enrollment, blocks withdrawn approver co-a from approving OR withdrawing!
    let swE1 := commitApprovalGrant (stageApproval sw0 "node-1" "user-a" "req-e1" "co-a" (.tenant "tenant-a" .owner)) "node-1" "req-e1"
    let swE2 := commitApprovalGrant (stageApproval swE1 "node-1" "user-a" "req-e2-sub" "co-b" (.tenant "tenant-a" .owner)) "node-1" "req-e2-sub"
    let swW1 := stageWithdrawal swE2 "user-a" "req-e1"
    let swTryReenrollBeforeCleanup := stageApproval swW1 "node-1" "user-a" "req-e2" "co-a" (.tenant "tenant-a" .owner)
    let swTryWithdrawnApprover := stageApproval swW1 "node-1" "co-a" "req-rogue" "rogue-a" (.tenant "tenant-a" .owner)
    let swTryWithdrawnWithdraw := stageWithdrawal swW1 "co-a" "req-e2-sub"
    -- Scenario C: staged approval cancelled on suspension + tombstone blocks replay; unauthorized member-b is NO-OP!
    let swStagedPreSusp := stageApproval sw0 "node-1" "user-a" "req-pre" "late-a" (.tenant "tenant-a" .owner)
    let swUnauthCancel := stageWithdrawal swStagedPreSusp "member-b" "req-pre"
    let swUnauthSusp := suspendTenantStaged swStagedPreSusp "node-1" "member-b" "tenant-a"
    let swSuspPurged := suspendTenantStaged swStagedPreSusp "node-1" "node-admin" "tenant-a"
    let swUnauthReact := reactivateTenant swSuspPurged "node-1" "member-b" "tenant-a" false
    let swReactAfterPurge := reactivateTenant swSuspPurged "node-1" "node-admin" "tenant-a" false
    let swTryReplay := stageApproval swReactAfterPurge "node-1" "user-a" "req-pre" "late-a" (.tenant "tenant-a" .owner)
    -- Scenario D: full .node staged approval -> commit -> withdrawal -> cleanup!
    let swNode1 := commitApprovalGrant (stageApproval sw0 "node-1" "op" "req-node-1" "op2" (.node "node-1")) "node-1" "req-node-1"
    let swNode2 := completeWithdrawalCleanup (stageWithdrawal swNode1 "op" "req-node-1") "node-1" none
    -- Scenario E (Opus H2 + Codex H2 + M7): cold-root-only orphan recovery, quarantined-owner protection,
    -- and source_receipts#workspace surviving suspend -> reactivate!
    let swTryRecSusp := recoverOrphanedTenantOwnerStaged swSuspPurged "node-1" "op" "tenant-a" "user-a2"
    let swOrphaned := revokeMemberStaged swSuspPurged "node-1" "user-a" "tenant-a" "user-a"
    let swTryRecDailyOp := recoverOrphanedTenantOwnerStaged swOrphaned "node-1" "node-admin" "tenant-a" "user-a2"
    let swTryRecNodeTier := recoverOrphanedTenantOwnerStaged swOrphaned "node-1" "op" "tenant-a" "node-admin"
    let swRecoveredSusp := recoverOrphanedTenantOwnerStaged swOrphaned "node-1" "op" "tenant-a" "user-a2"
    let swRecoveredReact := reactivateTenant swRecoveredSusp "node-1" "node-admin" "tenant-a" false
    let sAtt := admittedGrant "node-1" 6 sUserAInB "op" ⟨"nodes", "node-1", "attestor", .actor "runtime"⟩
    let sWs := admittedCreate "node-1" sAtt "eng-a" "tenant_source_workspaces" "ws-a" "tenants" "tenant-a"
    let sRcpt := admittedCreateSourceReceipt "node-1" sWs "runtime" "rcpt-a" "ws-a"
    let swRcptSusp := suspendTenantStaged ⟨⟨⟨[], []⟩, sRcpt, nac0⟩, [], [], [], []⟩ "node-1" "node-admin" "tenant-a"
    let swRcptReact := reactivateTenant swRcptSusp "node-1" "node-admin" "tenant-a" false
    -- Scenario F: quarantined backend retirement on delete + recreate, quarantined tenant delete refusal,
    -- quarantine-aware relation revocation, and suspend -> runtime_reader/secret -> reactivate role-disjointness defense!
    let swTryDelSuspTenant := deleteStagedObject swSuspPurged "node-1" "node-admin" "tenants" "tenant-a"
    let swRevokeQBackend := revokeRelationStaged swSuspPurged "node-1" "op"
      ⟨"shared_inference_backends", "backend-1", "uses", .entitySet "tenants" "tenant-a" "member"⟩
    let swRevokeQBackendReact := reactivateTenant swRevokeQBackend "node-1" "node-admin" "tenant-a" false
    let swDelBackend := deleteStagedObject swSuspPurged "node-1" "node-admin" "shared_inference_backends" "backend-1"
    let swRecreatedBackend : StagedWorld :=
      { swDelBackend with
        joint :=
          { swDelBackend.joint with
            acp := admittedCreate "node-1" swDelBackend.joint.acp "node-admin"
              "shared_inference_backends" "backend-1" "nodes" "node-1" } }
    let swBackendReact := reactivateTenant swRecreatedBackend "node-1" "node-admin" "tenant-a" false
    let swMemRt : StagedWorld :=
      { swSuspPurged with
        joint :=
          { swSuspPurged.joint with
            acp := admittedCreateSecret "node-1"
              (admittedGrant "node-1" 6 swSuspPurged.joint.acp "op"
                ⟨"nodes", "node-1", "runtime_reader", .actor "member-a"⟩)
              "node-admin" "member-a" none "secret_configuration" "ns-cross" "nodes" "node-1" } }
    let swMemRtReact := reactivateTenant swMemRt "node-1" "node-admin" "tenant-a" false
    -- Assertions A:
    allowed 6 swMSusp.joint.acp "user-a" "tenant_configuration" "tools-a" "read" = false ∧
    allowed 6 swMSusp.joint.acp "user-a" "sessions" "sess-a" "read" = false ∧
    nacPermitsGraphqlRead (swMSusp.joint.nac "user-a") = true ∧
    nacPermitsGraphqlRead (swMSusp.joint.nac "eng-a") = false ∧
    sseStreamRemainsOpen (swMSusp.joint.nac "eng-a") = false ∧
    swMPurged.joint.acp.objects.any (fun o => o.id == "secret-a") = false ∧
    -- Unauthorized custodianOperator `some "member-b"` leaves req-sub pending (Opus N2!):
    swUnauthCustodian.pendingWithdrawals.any (·.request == "req-sub") = true ∧
    tenantActive swBlockedReact.joint.acp "node-1" "tenant-a" = false ∧
    !swBlockedReact.pendingWithdrawals.isEmpty = true ∧
    tenantActive swCustodianReact.joint.acp "node-1" "tenant-a" = true ∧
    swCustodianReact.pendingWithdrawals.isEmpty = true ∧
    allowed 6 swCustodianReact.joint.acp "user-a" "tenant_configuration" "tools-a" "read" = true ∧
    nacPermitsGraphqlRead (swCustodianReact.joint.nac "eng-a") = true ∧
    allowed 6 swCustodianReact.joint.acp "mgr-a" "tenants" "tenant-a" "tenant_owner" = false ∧
    allowed 6 swCustodianReact.joint.acp "sub-a" "tenants" "tenant-a" "tenant_owner" = false ∧
    -- Opus N1: sub-a's private session `sess-sub` is ALSO revoked (raw allowed = false & NAC = false)!
    allowed 6 swCustodianReact.joint.acp "sub-a" "sessions" "sess-sub" "read" = false ∧
    nacPermitsGraphqlRead (swCustodianReact.joint.nac "sub-a") = false ∧
    -- Assertions B:
    swTryReenrollBeforeCleanup.pendingApprovals.isEmpty = true ∧
    swTryWithdrawnApprover.pendingApprovals.isEmpty = true ∧
    swTryWithdrawnWithdraw.pendingWithdrawals.any (·.request == "req-e2-sub") = false ∧
    -- Assertions C:
    swUnauthCancel.pendingApprovals.length = 1 ∧
    swUnauthSusp.pendingApprovals.length = 1 ∧
    swSuspPurged.pendingApprovals.isEmpty = true ∧
    tenantActive swUnauthReact.joint.acp "node-1" "tenant-a" = false ∧
    swTryReplay.pendingApprovals.isEmpty = true ∧
    -- Assertions D (.node lifecycle):
    allowed 6 swNode1.joint.acp "op2" "nodes" "node-1" "administrator" = true ∧
    allowed 6 swNode2.joint.acp "op2" "nodes" "node-1" "administrator" = false ∧
    -- Assertions E (Opus H2 + Codex H2 + M7):
    swTryRecSusp.quarantinedRelations.any (fun f => f.subject == .actor "user-a2") = false ∧
    swTryRecDailyOp.quarantinedRelations.any (fun f => f.subject == .actor "user-a2") = false ∧
    swTryRecNodeTier.quarantinedRelations.any (fun f => f.subject == .actor "node-admin") = false ∧
    allowed 6 swRecoveredSusp.joint.acp "user-a2" "tenants" "tenant-a" "tenant_owner" = false ∧
    allowed 6 swRecoveredReact.joint.acp "user-a2" "tenants" "tenant-a" "tenant_owner" = true ∧
    allowed 6 swRecoveredReact.joint.acp "user-a" "tenants" "tenant-a" "tenant_owner" = false ∧
    allowed 6 swRcptSusp.joint.acp "user-a" "source_receipts" "rcpt-a" "read" = false ∧
    allowed 6 swRcptReact.joint.acp "user-a" "source_receipts" "rcpt-a" "read" = true ∧
    -- Assertions F (quarantined tenant delete blocked, quarantined relation revoke sticks, deleted backend grants retired, role-disjoint restore):
    swTryDelSuspTenant.joint.acp.objects.any (fun o => o.resource == "tenants" && o.id == "tenant-a") = true ∧
    allowed 6 swRevokeQBackendReact.joint.acp "member-a" "shared_inference_backends" "backend-1" "use" = false ∧
    allowed 6 swBackendReact.joint.acp "user-a" "shared_inference_backends" "backend-1" "use" = false ∧
    allowed 6 swMemRtReact.joint.acp "member-a" "tenants" "tenant-a" "read" = false := by
  decide

/-! ## Engineer Provisioning (`AdminEngineer` vs `TenantEngineer`) -/

inductive EngineerKind where
  | adminEngineer (nodeId : String) (defaultTenant : TenantId)
  | tenantEngineer (tenantId : TenantId)
  deriving DecidableEq, Repr

def engineerTuples : EngineerKind → List ScopedTuple
  | .adminEngineer nodeId defaultTenant =>
      .nodeAdministrator nodeId ::
      .tenantRelation defaultTenant .administrator ::
      (GrantSet.policyDelegate.permissions ++ GrantSet.agentBaseline.permissions).map
        ScopedTuple.nacPermission
  | .tenantEngineer tenantId =>
      .tenantRelation tenantId .administrator ::
      tenantEngineerNacPermissions.map ScopedTuple.nacPermission

theorem tenant_engineer_receives_only_own_tenant_admin (tenantId otherTenant : TenantId)
    (hNe : otherTenant ≠ tenantId) (nodeId : String) (otherRole : TenantRole)
    (p : String) (hp : p ∈ Identity.GrantSets.adminClass) :
    ScopedTuple.tenantRelation tenantId .administrator ∈ engineerTuples (.tenantEngineer tenantId) ∧
    ScopedTuple.nodeAdministrator nodeId ∉ engineerTuples (.tenantEngineer tenantId) ∧
    ScopedTuple.tenantRelation otherTenant otherRole ∉ engineerTuples (.tenantEngineer tenantId) ∧
    ScopedTuple.nacPermission p ∉ engineerTuples (.tenantEngineer tenantId) := by
  refine ⟨by simp [engineerTuples], ?_, ?_, ?_⟩
  · simp [engineerTuples]
  · simp [engineerTuples, hNe]
  · simp only [Identity.GrantSets.adminClass, List.mem_cons, List.not_mem_nil, or_false] at hp
    rcases hp with rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl <;>
      simp [engineerTuples, tenantEngineerNacPermissions, Identity.NodeProvisioning.requiredPermissions]

end Identity.TenantEnrollment

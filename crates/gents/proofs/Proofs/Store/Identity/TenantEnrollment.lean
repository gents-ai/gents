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
  admittedRevoke admittedDelete tenantActive effectiveTenantAllowed tenantMemberNacPermissions
  tenantEngineerNacPermissions isCustodianDid resolveOwningTenant tenantNodeId deletePermitted
  suspendTenantAcpRelations tenantPolicy)
open Identity.GrantSets (GrantSet withheldFromNode)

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
    rcases hp with rfl | rfl | rfl | rfl | rfl | rfl | rfl <;>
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

/-- Combined enrollment-receipt and `tenantPolicy` ACP world so receipt
accounting and ACP tuples evolve atomically under one authorization gate. -/
structure JointWorld where
  enroll : EnrollmentState
  acp : State
  deriving Repr

/-- Joint tenant enrollment:
1. Refuses any replayed `request` ID (live OR withdrawn!) BEFORE mutating
   either `enroll` or `acp` (prevents conflicting replay from creating an
   unreceipted ACP grant).
2. Requires `tenantActive w.acp hostingNodeId tenantId = true` (suspended
   tenants refuse new enrollments).
3. Checks ACP `linkAllowed` for `approver`.
4. Synchronizes pre-existing direct ACP grants into `enroll.held` before
   recording the receipt, so later revoking this receipt never clobbers a
   pre-existing direct ACP grant! -/
def jointEnrollTenant (w : JointWorld) (hostingNodeId : String) (approver : DID)
    (request : String) (member : DID) (tenantId : TenantId)
    (role : UserEnrollmentRole) : JointWorld :=
  let rel := enrollmentAcpRelation tenantId member role
  let tup := ScopedTuple.tenantRelation tenantId role.toTenantRole
  if w.enroll.receipts.any (·.request == request) then w
  else if !tenantActive w.acp hostingNodeId tenantId then w
  else if linkAllowed 6 w.acp approver rel then
    let hadInAcp := w.acp.relations.contains rel
    let baseEnroll :=
      if hadInAcp then
        if !holds w.enroll member tup then grantIndependent w.enroll member tup else w.enroll
      else
        { w.enroll with held := w.enroll.held.filter (· != ⟨member, tup⟩) }
    let nextEnroll := enrollTenant baseEnroll request member tenantId role
    let nextAcp :=
      if hadInAcp then w.acp
      else admittedGrant hostingNodeId 6 w.acp approver rel
    { enroll := nextEnroll, acp := nextAcp }
  else w

/-- Joint node-operator enrollment (`nodes#administrator`): enforces `linkAllowed`
and non-custodian approver, records receipt in `enroll`, and grants ACP tuple! -/
def jointEnrollNode (w : JointWorld) (hostingNodeId : String) (approver : DID)
    (request : String) (member : DID) (nodeId : String) : JointWorld :=
  let rel : Relation := ⟨"nodes", nodeId, "administrator", .actor member⟩
  let tup := ScopedTuple.nodeAdministrator nodeId
  let fresh := !(w.enroll.receipts.any (·.request == request))
  if !isCustodianDid approver && !isCustodianDid member && fresh &&
      linkAllowed 6 w.acp approver rel then
    let hadInAcp := w.acp.relations.contains rel
    let baseEnroll :=
      if hadInAcp && !holds w.enroll member tup then
        { w.enroll with held := ⟨member, tup⟩ :: w.enroll.held }
      else w.enroll
    let nextEnroll := enroll baseEnroll request member (.node nodeId)
    let nextAcp :=
      if hadInAcp then w.acp
      else admittedGrant hostingNodeId 6 w.acp approver rel
    { enroll := nextEnroll, acp := nextAcp }
  else w

/-- Joint tenant & node revocation:
NO `tenantActive` precondition! A compromised member or node operator can ALWAYS
be revoked while a tenant is suspended so they never resurrect on reactivation.
Checks `!isCustodianDid approver` and `mayManage` for `approver` on the receipt's
ACP relation FIRST; withdraws the receipt in `enroll`, and removes the ACP
relation from `acp` IF AND ONLY IF no remaining live receipt or pre-existing
independent grant still holds that tuple (`holds nextEnroll r.member tup = false`). -/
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
            let nextAcp :=
              if holds nextEnroll r.member tup then w.acp
              else admittedRevoke hostingNodeId 6 w.acp approver rel
            { enroll := nextEnroll, acp := nextAcp }
          else w
      | .node nodeId =>
          let rel : Relation := ⟨"nodes", nodeId, "administrator", .actor r.member⟩
          let tup := ScopedTuple.nodeAdministrator nodeId
          if !isCustodianDid approver && mayManage 6 w.acp approver rel then
            let nextEnroll := revoke w.enroll request
            let nextAcp :=
              if holds nextEnroll r.member tup then w.acp
              else admittedRevoke hostingNodeId 6 w.acp approver rel
            { enroll := nextEnroll, acp := nextAcp }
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
  have hNotParent : (enrollmentAcpRelation tenantId r.member role).relation ≠ "parent" := by
    cases role <;> simp [enrollmentAcpRelation, UserEnrollmentRole.toTenantRole,
      TenantRole.acpRelationName]
  dsimp only
  simp only [jointRevokeTenant, hLive, hTarget, hNotCust, Bool.not_false, hMgr, Bool.and_self, ↓reduceIte]
  refine ⟨trivial, ?_⟩
  intro hNotHeld
  simp only [hNotHeld, Bool.false_eq_true, ↓reduceIte]
  exact Identity.Tenant.admittedRevoke_always_admissible_while_suspended
    hostingNodeId 6 w.acp approver (enrollmentAcpRelation tenantId r.member role) hNotCust hNotParent hMgr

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
    hLink, hPre, Bool.true_and]
  show (jointRevokeTenant
      { enroll := enrollTenant baseEnroll request member tenantId role, acp := w.acp }
      hostingNodeId approver request).acp = w.acp
  simp only [jointRevokeTenant, hLive, rNew]
  split
  · simp [hHoldAfter]
  · rfl

/-- Overlapping two-receipt synchronization + replay + suspension + pre-existing
ACP grant preservation proof on the legally reachable `twoTenantWitness`. -/
theorem joint_two_receipt_overlap_stays_in_sync :
    let w0 : JointWorld := ⟨⟨[], []⟩, Identity.Tenant.twoTenantWitness⟩
    let wDenied := jointEnrollTenant w0 "node-1" "user-b" "req-forged" "co-owner-a" "tenant-a" .owner
    let w1 := jointEnrollTenant w0 "node-1" "user-a" "req-1" "co-owner-a" "tenant-a" .owner
    let wReplayLive := jointEnrollTenant w1 "node-1" "user-a" "req-1" "attacker" "tenant-a" .owner
    let w2 := jointEnrollTenant w1 "node-1" "user-a" "req-2" "co-owner-a" "tenant-a" .owner
    let w3 := jointRevokeTenant w2 "node-1" "user-a" "req-1"
    let wReplayWithdrawn := jointEnrollTenant w3 "node-1" "user-a" "req-1" "attacker" "tenant-a" .owner
    let w4 := jointRevokeTenant w3 "node-1" "user-a" "req-2"
    let wPre1 := jointEnrollTenant w0 "node-1" "user-a" "req-pre" "member-a" "tenant-a" .member
    let wPre2 := jointRevokeTenant wPre1 "node-1" "user-a" "req-pre"
    let wPreDirectRevoked : JointWorld :=
      { enroll := wPre2.enroll
        acp := admittedRevoke "node-1" 6 wPre2.acp "user-a" (enrollmentAcpRelation "tenant-a" "member-a" .member) }
    let wPreReenroll := jointEnrollTenant wPreDirectRevoked "node-1" "user-a" "req-pre-2" "member-a" "tenant-a" .member
    let wPreReRevoke := jointRevokeTenant wPreReenroll "node-1" "user-a" "req-pre-2"
    let wSusp : JointWorld := ⟨⟨[], []⟩, admittedDelete "node-1" 6 Identity.Tenant.twoTenantWitness
      "node-admin" "tenant_registrations" "tenant-a"⟩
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

structure StagedWorld where
  joint : JointWorld
  quarantinedRelations : List Relation := []
  pendingApprovals : List PendingApproval := []
  pendingWithdrawals : List PendingWithdrawal := []
  cancelledRequestIds : List String := []
  deriving Repr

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

/-- Step 4 (Unified withdrawal cleanup across BOTH live ACP AND
`quarantinedRelations` — NO `tenantActive` precondition, idempotent on
crash/retry, NEVER drops failed withdrawals or quarantined tuples!):
If `holds = false` AND `rel` STILL exists in EITHER `acp.relations` OR
`quarantinedRelations` after attempting removal (with `pw.approver` OR
node-audited `useCustodianCleanup = true`), the withdrawal is **RETAINED** in
`pendingWithdrawals`! -/
def cleanupWithdrawalStep (enrollState : EnrollmentState) (useCustodianCleanup : Bool)
    (acc : State × List Relation × List PendingWithdrawal) (pw : PendingWithdrawal) :
    State × List Relation × List PendingWithdrawal :=
  let (acp, qRels, rem) := acc
  let rel := targetAcpRelation pw.member pw.target
  let tup := targetScopedTuple pw.target
  if holds enrollState pw.member tup then
    (acp, qRels, rem)
  else
    let comb : State := { acp with relations := acp.relations ++ qRels }
    let authorized :=
      if useCustodianCleanup then
        match pw.target with
        | .tenant t _ => resolveOwningTenant 6 comb rel.resource rel.id == some t
        | .node _ => mayManage 6 comb pw.approver rel
      else
        !isCustodianDid pw.approver && mayManage 6 comb pw.approver rel
    let (acp', qRels') :=
      if rel.relation != "parent" && authorized then
        ({ acp with relations := acp.relations.filter (· != rel) },
         qRels.filter (· != rel))
      else (acp, qRels)
    let rem' :=
      if acp'.relations.contains rel || qRels'.contains rel then pw :: rem else rem
    (acp', qRels', rem')

def completeWithdrawalCleanup (sw : StagedWorld) (hostingNodeId : String)
    (useCustodianCleanup : Bool := false) : StagedWorld :=
  let (nextAcp, nextQ, remaining) :=
    sw.pendingWithdrawals.foldl (cleanupWithdrawalStep sw.joint.enroll useCustodianCleanup)
      (sw.joint.acp, sw.quarantinedRelations, [])
  let _ := hostingNodeId
  { sw with
    joint := { sw.joint with acp := nextAcp }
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
        if mayManage 6 comb approver rel then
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
            if approver == pa.approver || mayManage 6 comb approver rel then
              { sw with
                pendingApprovals := sw.pendingApprovals.filter (·.request != request)
                cancelledRequestIds := request :: sw.cancelledRequestIds }
            else sw

/-- Step 5 (Unified native suspension in staged world):
FIRST verifies `tenantActive`, `tenantNodeId == some hostingNodeId`, and
`deletePermitted ... nodeOp "tenant_registrations" tenantId` (unauthorized actor
is a COMPLETE NO-OP — never purges another tenant's approvals!).
Then deletes `tenant_registrations`, quarantines tenant ACP relations via
`suspendTenantAcpRelations` into `quarantinedRelations` (EXACT SAME state as
`suspendTenantNative`!), purges uncommitted `pendingApprovals` for `tenantId`,
and records their tombstones in `cancelledRequestIds`! -/
def suspendTenantStaged (sw : StagedWorld) (hostingNodeId : String) (nodeOp : DID)
    (tenantId : TenantId) : StagedWorld :=
  if tenantActive sw.joint.acp hostingNodeId tenantId &&
      tenantNodeId sw.joint.acp tenantId == some hostingNodeId &&
      deletePermitted hostingNodeId 6 sw.joint.acp nodeOp "tenant_registrations" tenantId then
    let sRegDeleted := admittedDelete hostingNodeId 6 sw.joint.acp nodeOp "tenant_registrations" tenantId
    let (sQuarantined, qRels) := suspendTenantAcpRelations sRegDeleted tenantId
    let cancelled := (sw.pendingApprovals.filter fun pa =>
      match pa.target with | .tenant t _ => t == tenantId | .node _ => false).map (·.request)
    let keptApprovals := sw.pendingApprovals.filter fun pa =>
      match pa.target with | .tenant t _ => t != tenantId | .node _ => true
    { sw with
      joint := { sw.joint with acp := sQuarantined }
      quarantinedRelations := qRels ++ sw.quarantinedRelations
      pendingApprovals := keptApprovals
      cancelledRequestIds := cancelled ++ sw.cancelledRequestIds }
  else sw

/-- Step 6 (Unified safe reactivation):
1. FIRST verifies `!tenantActive`, `tenantNodeId == some hostingNodeId`,
   `!isCustodianDid nodeOp`, and `gatedCreateAllowed ... nodeOp "tenant_registrations" "nodes" hostingNodeId`
   (unauthorized caller is a COMPLETE NO-OP — never mutates approvals or state!).
2. Purges stale `pendingApprovals` for `tenantId` (with tombstones).
3. Drains `pendingWithdrawals` across BOTH live ACP AND `quarantinedRelations`
   via `completeWithdrawalCleanup`.
4. **REFUSES to restore `tenant_registrations` `tenantId` OR `quarantinedRelations`**
   if ANY pending withdrawal for `tenantId` STILL remains!
5. Otherwise restores `tenant_registrations` `tenantId` AND restores ONLY the
   surviving non-withdrawn `quarantinedRelations` for `tenantId` back into ACP! -/
def reactivateTenant (sw : StagedWorld) (hostingNodeId : String) (nodeOp : DID)
    (tenantId : TenantId) (useCustodianCleanup : Bool := false) : StagedWorld :=
  if !tenantActive sw.joint.acp hostingNodeId tenantId &&
      tenantNodeId sw.joint.acp tenantId == some hostingNodeId &&
      !isCustodianDid nodeOp &&
      gatedCreateAllowed tenantPolicy sw.joint.acp nodeOp "tenant_registrations" "nodes" hostingNodeId then
    let cancelled := (sw.pendingApprovals.filter fun pa =>
      match pa.target with | .tenant t _ => t == tenantId | .node _ => false).map (·.request)
    let purgedApprovals := sw.pendingApprovals.filter fun pa =>
      match pa.target with | .tenant t _ => t != tenantId | .node _ => true
    let cleaned := completeWithdrawalCleanup
      { sw with
        pendingApprovals := purgedApprovals
        cancelledRequestIds := cancelled ++ sw.cancelledRequestIds }
      hostingNodeId useCustodianCleanup
    let hasTenantPending := cleaned.pendingWithdrawals.any fun pw =>
      match pw.target with | .tenant t _ => t == tenantId | .node _ => false
    if hasTenantPending then cleaned
    else
      let sRegRestored : State :=
        { cleaned.joint.acp with
          objects := ⟨"tenant_registrations", tenantId, nodeOp⟩ :: cleaned.joint.acp.objects
          relations := ⟨"tenant_registrations", tenantId, "parent", .object "nodes" hostingNodeId⟩ :: cleaned.joint.acp.relations }
      let belongsToT (f : Relation) : Bool :=
        resolveOwningTenant 6 sRegRestored f.resource f.id == some tenantId ||
        (f.resource == "shared_inference_backends" && f.relation == "uses" &&
          match f.subject with
          | .entitySet "tenants" tRef _ => tRef == tenantId
          | .actor d => cleaned.quarantinedRelations.any fun r =>
              r.resource == "tenants" && r.id == tenantId && r.subject == .actor d
          | _ => false)
      let toRestore := cleaned.quarantinedRelations.filter belongsToT
      let remainingQ := cleaned.quarantinedRelations.filter (!belongsToT ·)
      let sRestored : State := { sRegRestored with relations := toRestore ++ sRegRestored.relations }
      { cleaned with
        joint := { cleaned.joint with acp := sRestored }
        quarantinedRelations := remainingQ }
  else sw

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
    (useCustodianCleanup : Bool)
    (hSusp : tenantActive sw.joint.acp hostingNodeId tenantId = false)
    (hStillPending :
      let cancelled := (sw.pendingApprovals.filter fun pa =>
        match pa.target with | .tenant t _ => t == tenantId | .node _ => false).map (·.request)
      let purged := sw.pendingApprovals.filter fun pa =>
        match pa.target with | .tenant t _ => t != tenantId | .node _ => true
      let cleaned := completeWithdrawalCleanup
        { sw with pendingApprovals := purged, cancelledRequestIds := cancelled ++ sw.cancelledRequestIds }
        hostingNodeId useCustodianCleanup
      cleaned.pendingWithdrawals.any (fun pw =>
        match pw.target with | .tenant t _ => t == tenantId | .node _ => false) = true) :
    tenantActive (reactivateTenant sw hostingNodeId nodeOp tenantId useCustodianCleanup).joint.acp
      hostingNodeId tenantId = false := by
  unfold reactivateTenant
  split
  · simp only [hStillPending, ↓reduceIte]
    have hStepObjs : ∀ (e : EnrollmentState) (acc : State × List Relation × List PendingWithdrawal) (pw : PendingWithdrawal),
        (cleanupWithdrawalStep e useCustodianCleanup acc pw).1.objects = acc.1.objects := by
      intro e acc pw
      rcases acc with ⟨acp, q, rem⟩
      unfold cleanupWithdrawalStep
      dsimp only
      split
      · rfl
      · by_cases hDo : ((targetAcpRelation pw.member pw.target).relation != "parent" &&
            (if useCustodianCleanup then
              match pw.target with
              | .tenant t _ => resolveOwningTenant 6 { acp with relations := acp.relations ++ q }
                  (targetAcpRelation pw.member pw.target).resource (targetAcpRelation pw.member pw.target).id == some t
              | .node _ => mayManage 6 { acp with relations := acp.relations ++ q } pw.approver
                  (targetAcpRelation pw.member pw.target)
            else
              !isCustodianDid pw.approver && mayManage 6 { acp with relations := acp.relations ++ q }
                pw.approver (targetAcpRelation pw.member pw.target))) = true
        · simp [hDo]
        · simp [hDo]
    have hStepSub : ∀ (e : EnrollmentState) (acc : State × List Relation × List PendingWithdrawal) (pw : PendingWithdrawal) (f : Relation),
        f ∈ (cleanupWithdrawalStep e useCustodianCleanup acc pw).1.relations → f ∈ acc.1.relations := by
      intro e acc pw f hf
      rcases acc with ⟨acp, q, rem⟩
      unfold cleanupWithdrawalStep at hf
      dsimp only at hf
      split at hf
      · exact hf
      · by_cases hDo : ((targetAcpRelation pw.member pw.target).relation != "parent" &&
            (if useCustodianCleanup then
              match pw.target with
              | .tenant t _ => resolveOwningTenant 6 { acp with relations := acp.relations ++ q }
                  (targetAcpRelation pw.member pw.target).resource (targetAcpRelation pw.member pw.target).id == some t
              | .node _ => mayManage 6 { acp with relations := acp.relations ++ q } pw.approver
                  (targetAcpRelation pw.member pw.target)
            else
              !isCustodianDid pw.approver && mayManage 6 { acp with relations := acp.relations ++ q }
                pw.approver (targetAcpRelation pw.member pw.target))) = true
        · simp only [hDo, ↓reduceIte] at hf
          exact (List.mem_filter.mp hf).1
        · simp only [hDo, ↓reduceIte] at hf
          exact hf
    have hFoldObjs : ∀ (e : EnrollmentState) (l : List PendingWithdrawal)
        (acc : State × List Relation × List PendingWithdrawal),
        (l.foldl (cleanupWithdrawalStep e useCustodianCleanup) acc).1.objects = acc.1.objects := by
      intro e l
      induction l with
      | nil => intro acc; rfl
      | cons pw rest ih =>
        intro acc
        simp only [List.foldl_cons]
        rw [ih, hStepObjs]
    have hFoldSub : ∀ (e : EnrollmentState) (l : List PendingWithdrawal)
        (acc : State × List Relation × List PendingWithdrawal) (f : Relation),
        f ∈ (l.foldl (cleanupWithdrawalStep e useCustodianCleanup) acc).1.relations → f ∈ acc.1.relations := by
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

/-- End-to-end hardened crash/retry/suspension/quarantine/custodian-cleanup
witness covering ALL Codex & Opus Round 1 + Round 2 adversarial counterexamples
on ONE unified `StagedWorld` (with `quarantinedRelations` + `cancelledRequestIds`):
1. Manager revoked BEFORE the owner that manager approved while NATIVELY
   suspended (with relations in `quarantinedRelations`!): cleanup without
   custodian RETAINS `req-sub` (even though `sub-a`'s tuple is in quarantine!)
   and REFUSES reactivation; cleanup WITH custodian removes BOTH from live ACP
   AND quarantine and reactivates cleanly with `user-a` restored and ZERO access
   for `mgr-a` or `sub-a`!
2. Pending withdrawal blocks re-enrollment AND blocks the withdrawn approver
   (`mgr-a`) from approving a new owner (`rogue-a`) before cleanup!
3. Pre-suspension staged approval cancelled by `suspendTenantStaged` OR
   `stageWithdrawal` leaves a tombstone and CANNOT be replayed with the same ID!
4. Unauthorized `member-b` calling `stageWithdrawal`, `suspendTenantStaged`, OR
   `reactivateTenant` is a COMPLETE NO-OP (never cancels Tenant A's approval)!
5. Full `.node` staged approval -> commit -> withdrawal -> cleanup lifecycle works! -/
theorem staged_crash_retry_suspension_and_reactivation_witness :
    let sw0 : StagedWorld := ⟨⟨⟨[], []⟩, Identity.Tenant.twoTenantWitness⟩, [], [], [], []⟩
    -- Scenario A: user-a enrolls mgr-a; mgr-a enrolls sub-a; native suspend (quarantines tuples!);
    -- stageWithdrawal sub-a then mgr-a so mgr-a is cleaned first!
    let swM1 := commitApprovalGrant (stageApproval sw0 "node-1" "user-a" "req-mgr" "mgr-a" (.tenant "tenant-a" .owner)) "node-1" "req-mgr"
    let swM2 := commitApprovalGrant (stageApproval swM1 "node-1" "mgr-a" "req-sub" "sub-a" (.tenant "tenant-a" .owner)) "node-1" "req-sub"
    let swMSusp := suspendTenantStaged swM2 "node-1" "node-admin" "tenant-a"
    let swMW1 := stageWithdrawal swMSusp "mgr-a" "req-sub"
    let swMW2 := stageWithdrawal swMW1 "user-a" "req-mgr"
    let swBlockedReact := reactivateTenant swMW2 "node-1" "node-admin" "tenant-a" false
    let swCustodianReact := reactivateTenant swMW2 "node-1" "node-admin" "tenant-a" true
    -- Scenario B: pending withdrawal blocks re-enrollment AND blocks withdrawn approver mgr-a!
    let swE1 := commitApprovalGrant (stageApproval sw0 "node-1" "user-a" "req-e1" "co-a" (.tenant "tenant-a" .owner)) "node-1" "req-e1"
    let swW1 := stageWithdrawal swE1 "user-a" "req-e1"
    let swTryReenrollBeforeCleanup := stageApproval swW1 "node-1" "user-a" "req-e2" "co-a" (.tenant "tenant-a" .owner)
    let swTryWithdrawnApprover := stageApproval swW1 "node-1" "co-a" "req-rogue" "rogue-a" (.tenant "tenant-a" .owner)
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
    let swNode2 := completeWithdrawalCleanup (stageWithdrawal swNode1 "op" "req-node-1") "node-1" false
    -- Assertions A (unified quarantine + cleanup + reactivation):
    allowed 6 swMSusp.joint.acp "user-a" "tenant_configuration" "tools-a" "read" = false ∧
    tenantActive swBlockedReact.joint.acp "node-1" "tenant-a" = false ∧
    !swBlockedReact.pendingWithdrawals.isEmpty = true ∧
    tenantActive swCustodianReact.joint.acp "node-1" "tenant-a" = true ∧
    swCustodianReact.pendingWithdrawals.isEmpty = true ∧
    allowed 6 swCustodianReact.joint.acp "user-a" "tenant_configuration" "tools-a" "read" = true ∧
    allowed 6 swCustodianReact.joint.acp "mgr-a" "tenants" "tenant-a" "tenant_owner" = false ∧
    allowed 6 swCustodianReact.joint.acp "sub-a" "tenants" "tenant-a" "tenant_owner" = false ∧
    -- Assertions B:
    swTryReenrollBeforeCleanup.pendingApprovals.isEmpty = true ∧
    swTryWithdrawnApprover.pendingApprovals.isEmpty = true ∧
    -- Assertions C:
    swUnauthCancel.pendingApprovals.length = 1 ∧
    swUnauthSusp.pendingApprovals.length = 1 ∧
    swSuspPurged.pendingApprovals.isEmpty = true ∧
    tenantActive swUnauthReact.joint.acp "node-1" "tenant-a" = false ∧
    swTryReplay.pendingApprovals.isEmpty = true ∧
    -- Assertions D (.node lifecycle):
    allowed 6 swNode1.joint.acp "op2" "nodes" "node-1" "administrator" = true ∧
    allowed 6 swNode2.joint.acp "op2" "nodes" "node-1" "administrator" = false := by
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

import Proofs.Store.Identity.Tenant
import Proofs.Store.Identity.GrantSets
import Proofs.Store.Identity.EnrollmentGrant

/-!
# Multi-Tenant Enrollment Grants, Joint ACP Synchronization & Engineer Provisioning

Extends `Identity.EnrollmentGrant` to the two-tier `Node` (`sudo`) + `Tenant`
policy (`Identity.Tenant.tenantPolicy`) with a **joint Receipt + ACP state
machine** (`JointWorld`, `jointEnrollTenant`, `jointRevokeTenant`):

* **Operator vs Tenant Enrollment:**
  External tenant enrollment accepts ONLY `UserEnrollmentRole := owner | member`,
  making it impossible by construction to mint `.administrator`,
  `nodes#administrator`, `bypass-dac`, or any `withheldFromNode` permission.
* **Joint Receipt + ACP Synchronization (no drift under overlapping receipts!):**
  - `jointEnrollTenant` checks `linkAllowed 6 w.acp approver rel = true` BEFORE
    recording any receipt or adding any tuple, so an unauthorized approver
    changes neither receipts nor ACP.
  - `jointRevokeTenant` withdraws the request's receipt and removes the ACP
    relation from `w.acp` **if and only if** `holds enroll' member tup = false`
    (no remaining live receipt or independent grant still accounts for it) AND
    `mayManage 6 w.acp approver rel = true`.
  - Proven in `joint_two_receipt_overlap_stays_in_sync`: enrolling `co-owner`
    under two distinct requests `req-1` and `req-2`, revoking `req-1` keeps
    BOTH `holds = true` AND `allowed ... "tenant_owner" = true`, and revoking
    `req-2` withdraws BOTH!
* **Engineer Provisioning (`AdminEngineer` vs `TenantEngineer`):**
  `TenantEngineer` receives `tenants#administrator` on its own `tenantId` ONLY.
-/

namespace Identity.TenantEnrollment

open Identity (DID)
open Identity.Household (Relation State)
open Identity.Tenant (TenantId allowed linkAllowed mayManage admittedGrant admittedRevoke
  admittedDelete tenantActive tenantMemberNacPermissions tenantEngineerNacPermissions)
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

/-- Joint tenant revocation: checks `tenantActive` and `mayManage` for
`approver` on the receipt's ACP relation FIRST; withdraws the receipt in
`enroll`, and removes the ACP relation from `acp` IF AND ONLY IF no remaining
live receipt or pre-existing independent grant still holds that tuple
(`holds nextEnroll r.member tup = false`). -/
def jointRevokeTenant (w : JointWorld) (hostingNodeId : String) (approver : DID)
    (request : String) : JointWorld :=
  match liveReceipt w.enroll request with
  | none => w
  | some r =>
      match r.target with
      | .tenant tenantId role =>
          let rel := enrollmentAcpRelation tenantId r.member role
          let tup := ScopedTuple.tenantRelation tenantId role.toTenantRole
          if tenantActive w.acp hostingNodeId tenantId && mayManage 6 w.acp approver rel then
            let nextEnroll := revoke w.enroll request
            let nextAcp :=
              if holds nextEnroll r.member tup then w.acp
              else admittedRevoke hostingNodeId 6 w.acp approver rel
            { enroll := nextEnroll, acp := nextAcp }
          else w
      | .node _ => w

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
    allowed 6 wAfterSusp.acp "co-owner-a" "tenants" "tenant-a" "tenant_owner" = false := by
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

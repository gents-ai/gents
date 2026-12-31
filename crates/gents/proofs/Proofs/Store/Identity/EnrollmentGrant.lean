import Proofs.Store.Identity.GrantSets
import Proofs.Store.Identity.Household

/-!
The authority an explicit enrollment grant derives for one verified client
enrollment, and what revoking that enrollment withdraws.

Rust owner: `crates/gents-store/src/identity/enrollment_grant.rs`
(`EnrollmentGrantTuple`, `plan_grant`, `plan_withdrawal`, `approve_enrollment`),
written by every enrollment approval and by `gents p2p enrollment grant`;
withdrawn directly by an approver's decision (`withdraw_as`), and retired with
its administration withdrawal owed by `GraphqlEnrollmentStore` in the
transaction that publishes the denial or revocation (`oweRevoke`), which the
owner's client then issues (`settle`, `ClientAccessOwner::settle_withdrawals`).
-/
namespace Identity.EnrollmentGrant
open Identity.GrantSets

/-- One native authority tuple a grant derives for its member: the Node
document's `administrator` relation, `session_writer` on one Agent document,
or one node permission. -/
inductive Tuple where
  | nodeAdministrator
  | agentInvoker (agent : String)
  | permission (name : String)
  deriving DecidableEq, Repr

def Tuple.name : Tuple → String
  | .nodeAdministrator => "node-administrator"
  | .agentInvoker agent => "agent-invoker:" ++ agent
  | .permission p => p

/-- A document relation, which only a manager of the User-owned document may
change, as opposed to a node permission, which the runtime changes as the NAC
owner. -/
def Tuple.relation : Tuple → Bool
  | .permission _ => false
  | _ => true

/-- What an approval admits its member as.

Decision (gents#3628): the approver names the level; no surface assumes one.
`operator` is Node administration with the `operatorUser` permissions.
`participant` may start and use its own sessions with the Agents the approval
names, through `session_writer` on each and the `participantUser` permissions,
and holds no relation on the Node document. The Agents are those that existed
at the approval: one created later is not shared by it.

Decision: `peer` is network membership alone. Its approval publishes the signed
enrollment decision, authorization revision and discovery route like any other,
and derives no relation and no node permission, so a peer that only replicates
is neither a Node administrator nor a user of an Agent, and admitting one needs
no shareable Agent.

External premise: DefraDB admits a replicated block by the document policy of
its collection (`DbBlockReadGate`) and never by a node permission, so
replication, `@policy` shared collections and pack streams need none of the
tuples the other levels derive. -/
inductive Level where
  | peer
  | participant (agents : List String)
  | operator
  deriving DecidableEq, Repr

/-- Exactly the authority an approval at one level derives. -/
def Level.tuples : Level → List Tuple
  | .peer => []
  | .participant agents => agents.map Tuple.agentInvoker ++
      (receives .participantUser).flatMap (·.permissions.map Tuple.permission)
  | .operator => .nodeAdministrator ::
      (receives .enrolledUser).flatMap (·.permissions.map Tuple.permission)

/-- The operator level's authority. -/
def derived : List Tuple := Level.operator.tuples

/-- A native tuple held by a subject. -/
structure Held where
  subject : String
  tuple : Tuple
  deriving DecidableEq, Repr

/-- The durable receipt one enrollment grant writes before it issues any
tuple. Native DAC relations and direct NAC permissions carry no provenance:
an identical grant from another source is the same tuple. The receipt is
therefore the only record of which tuples the enrollment accounts for. It is
written first, so a grant interrupted after it leaves no unrecorded authority,
and revocation withdraws it in the revision's transaction.

External premise: any actor admitted to create documents can create a row in
the receipt collection, whose resource has no create rule; the receipts this
model reads are exactly the rows whose native owner is the runtime principal,
and no other row is ever read (`keep_runtime_owned`).

`owed` marks a withdrawn receipt whose member's document relation
was due to be withdrawn by an actor that may not remove it (`oweRevoke`): the
withdrawal waits for a manager of that relation (`settle`). -/
structure Receipt where
  request : String
  member : String
  tuples : List Tuple
  withdrawn : Bool := false
  owed : Bool := false
  restore : Bool := false
  /-- The approval's full level, including independently held tuples. -/
  requested : List Tuple
  deriving DecidableEq, Repr

structure State where
  held : List Held
  receipts : List Receipt
  deriving DecidableEq, Repr

def holds (s : State) (member : String) (t : Tuple) : Bool :=
  s.held.contains ⟨member, t⟩

def accounts (r : Receipt) (member : String) (t : Tuple) : Bool :=
  !r.withdrawn && r.member == member && r.tuples.contains t

/-- Some live enrollment receipt accounts for this tuple. -/
def accounted (s : State) (member : String) (t : Tuple) : Bool :=
  s.receipts.any (accounts · member t)

/-- Some retired receipt still owes the withdrawal of document relations of
`member`: the Node `administrator` relation, or a participant's
`session_writer` relations. Only relations are ever owed: node permissions
are withdrawn by the runtime as the NAC owner (`NodeProvisioning.nacOwner`). -/
def owedFor (s : State) (member : String) : Bool :=
  s.receipts.any (fun r => r.owed && r.member == member)

/-- `t` is a relation whose withdrawal from `member` is owed. -/
def owes (s : State) (member : String) (t : Tuple) : Bool :=
  t.relation && s.receipts.any (fun r => r.owed && r.member == member && r.tuples.contains t)

/-- Held by another, independent grant: present natively, accounted for by
no live enrollment receipt and not an owed withdrawal. The owner's own
authority (Node ownership and the native `admin` relation) is never a derived
tuple and is independent. -/
def independent (s : State) (member : String) (t : Tuple) : Bool :=
  holds s member t && !accounted s member t && !owes s member t

/-- A grant records every tuple of its level except those held independently. A
tuple another live enrollment already accounts for is recorded again, so it
stays held until the last enrollment accounting for it is revoked. -/
def record (s : State) (member : String) (want : List Tuple := derived) : List Tuple :=
  want.filter (fun t => !independent s member t)

def liveReceipt (s : State) (request : String) : Option Receipt :=
  s.receipts.find? (fun r => r.request == request && !r.withdrawn)

/-- A tuple some level derives. The participant's permissions are operator
permissions (`participant_permissions_are_operator_permissions`). -/
def derivable : Tuple → Bool
  | .agentInvoker _ => true
  | t => derived.contains t

/-- A tuple a receipt may name that this build's grant no longer derives:
one a receipt recorded before the enrolled-User set was narrowed. -/
def retired (t : Tuple) : Bool := !derivable t

/-- What an approval at the tuples `want` does with the member's earlier
receipts.

Decision (gents#3628): an approval never leaves its member holding, by any
enrollment, more than the level it names. The earlier authority is ended
explicitly rather than narrowed under the member, and an approval whose issuing
failed is retried at the level it recorded. -/
inductive LevelStep where
  | admit
  /-- The request already has a receipt for other authority. -/
  | differs
  /-- A withdrawal, or a restoration, of a relation outside `want` is owed:
  taking it over would keep that relation. The approver, who manages it,
  settles it and decides again. -/
  | settleFirst
  /-- A live enrollment of the member accounts for more than `want`. -/
  | revokeFirst
  deriving DecidableEq, Repr

/-- `want` includes `t`, or Node administration, which includes using every
Agent. -/
def covers (want : List Tuple) : Tuple → Bool
  | .agentInvoker a => want.contains (.agentInvoker a) || want.contains .nodeAdministrator
  | t => want.contains t

def Receipt.exceeds (r : Receipt) (within : Tuple → Bool) : Bool :=
  !r.withdrawn && r.tuples.any (fun t => derivable t && !within t)

def levelStep (s : State) (request member : String) (want : List Tuple) : LevelStep :=
  if s.receipts.any (fun r => r.request == request && !r.withdrawn &&
      (r.requested.any (fun t => !want.contains t) || want.any (fun t => !r.requested.contains t))) then .differs
  else if s.receipts.any (fun r => r.member == member && (r.owed || r.restore) &&
      r.tuples.any (fun t => t.relation && !want.contains t)) then .settleFirst
  else if s.receipts.any (fun r => r.member == member && r.exceeds (covers want)) then .revokeFirst
  else .admit

/-- The tuples of a live receipt a repeated grant for `member` issues again:
the derived ones it recorded and requested that `member` does not hold.
Withdrawal follows the receipt, not the derived set: a receipt may name a tuple
the enrolled-User set no longer contains, and revocation still withdraws it, or
authority a grant issued could not be revoked once the set narrows. A repeated
grant never issues a retired tuple again (`EnrollmentGrantTuple::parse`,
`plan_reissue`). -/
def reissued (s : State) (r : Receipt) (member : String) : List Tuple :=
  r.tuples.filter (fun t => derivable t && r.requested.contains t && !holds s member t)

/-- Issue again every derived tuple a live receipt recorded that `member` does
not hold. -/
def reissue (s : State) (r : Receipt) (member : String) : State :=
  { s with held := s.held ++ (reissued s r member).map (⟨member, ·⟩) }

/-- `member`'s owed withdrawal is closed once issued. -/
def clearOwed (rs : List Receipt) (member : String) : List Receipt :=
  rs.map (fun r => if r.member == member then { r with owed := false } else r)

/-- `member`'s owed withdrawal is taken over by a new enrollment, whose receipt
accounts for every relation the owed receipt names: those owed receipts stop
owing the removal and owe the relation's restoration instead, in the same
write. An owed receipt naming a relation outside `recorded` (such as an owed
`nodeAdministrator` during a participant grant) is never taken over. A
settlement pass whose removal was already in flight can still remove the
relation after the takeover; the restoration owed keeps that from being silent
(`restoreBy`, `tla/SettlementApproval.tla`).

Decision (owner, gents#3979 review): the repair of a removal that overtook an
approval stays pending durably until a manager's client confirms the relation
is held or a revocation withdraws it (`clearRestoreWhen`). -/
def takeOver (rs : List Receipt) (member : String) (recorded : List Tuple) : List Receipt :=
  rs.map (fun r =>
    if r.member == member && r.owed &&
        r.tuples.all (fun t => !t.relation || recorded.contains t) then
      { r with owed := false, restore := true }
    else r)

def clearRestore (rs : List Receipt) (member : String) : List Receipt :=
  rs.map (fun r => if r.member == member then { r with restore := false } else r)

/-- A withdrawal closes a receipt's restoration once it removes every relation
that receipt could restore. A surviving relation keeps its repair pending. -/
def clearRestoreWhen (removes : Tuple → Bool) (rs : List Receipt) (member : String) : List Receipt :=
  rs.map fun r => if r.member == member && r.tuples.any Tuple.relation && r.tuples.all (fun t => !t.relation || removes t)
    then { r with restore := false } else r

/-- A retry can rely on the tuples the receipt recorded and on those still
held independently. If independent access has since disappeared, a retry must
refuse before issuing any tuple. A new enrollment can record that authority. -/
def retryAdmitted (requested recorded held : List Tuple) : Bool :=
  requested.all (fun t => recorded.contains t || held.contains t)

theorem retry_covers_every_requested_tuple (requested recorded held : List Tuple)
    (admitted : retryAdmitted requested recorded held = true) (t : Tuple)
    (named : t ∈ requested) : t ∈ recorded ∨ t ∈ held := by
  simpa using List.all_eq_true.mp admitted t named

/-- One receipt per request, gated on `levelStep = .admit`: an approval that
differs from an existing receipt, narrows a live enrollment, or meets an
unsettled relation outside `want` changes nothing. A repeated grant of a
request with a live receipt for `member` reissues the still-derived tuples that
receipt recorded, and a withdrawn request grants nothing. A fresh grant to a
member whose relation withdrawal is owed records that relation (it is not
independent) and takes over only the owed receipts whose relations it records,
in the same receipt write. -/
def grant (s : State) (request member : String) (want : List Tuple := derived) : State :=
  if levelStep s request member want != .admit then s
  else if s.receipts.any (·.request == request) then
    match liveReceipt s request with
    | some r => if r.member == member then reissue s r member else s
    | none => s
  else
    let recorded := record s member want
    { held := s.held ++ (recorded.filter (fun t => !holds s member t)).map (⟨member, ·⟩)
      receipts := ⟨request, member, recorded, false, false, false, want⟩ ::
        takeOver s.receipts member recorded }

/-- A grant from any other source. Native tuples are a set: granting a held
tuple changes nothing and leaves no provenance. External premise: the pinned
DefraDB DAC relationship store and NAC actor relationships. -/
def grantIndependent (s : State) (a : Held) : State :=
  if s.held.contains a then s else { s with held := a :: s.held }

def withdraw (rs : List Receipt) (request : String) : List Receipt :=
  rs.map (fun r => if r.request == request then { r with withdrawn := true } else r)

/-- Removed by revoking `r`: a tuple `r` recorded for its member that no other
live receipt still accounts for. -/
def removedBy (s : State) (r : Receipt) (a : Held) : Bool :=
  a.subject == r.member && r.tuples.contains a.tuple &&
    !(withdraw s.receipts r.request).any (accounts · r.member a.tuple)

/-- A due withdrawal of a member's document relation: revoking
would remove it if held. The runtime cannot observe the relation (only a
manager of it can, `observeAdministrator`), so it owes the withdrawal whether
or not the member still holds it; issuing the withdrawal of an absent relation
changes nothing. -/
def relationDue (s : State) (r : Receipt) : Bool :=
  r.tuples.any (fun t => t.relation && removedBy s r ⟨r.member, t⟩)

/-- Revocation withdraws the request's live receipt and exactly the tuples it
alone accounted for, and closes owed restorations of withdrawn relations. Without a live receipt it changes
nothing. -/
def revoke (s : State) (request : String) : State :=
  match liveReceipt s request with
  | none => s
  | some r =>
      { held := s.held.filter (fun a => !removedBy s r a)
        receipts := clearRestoreWhen (fun t => removedBy s r ⟨r.member, t⟩) (withdraw s.receipts request) r.member }

/-- The tuples a grant of `request` issues, in order: those its receipt
records that the member does not hold yet. A fresh request records them
first. -/
def toIssue (s : State) (request member : String) (want : List Tuple := derived) : List Tuple :=
  match liveReceipt s request with
  | some r => reissued s r member
  | none => (record s member want).filter (fun t => !holds s member t)

/-- A grant whose issuing failed after its first `issued` tuples. The receipt
is written before any tuple, and tuples are issued one at a time. -/
def grantInterrupted (s : State) (request member : String) (issued : Nat)
    (want : List Tuple := derived) : State :=
  if levelStep s request member want != .admit then s
  else match liveReceipt s request with
  | some r =>
      if r.member == member then
        { s with held := s.held ++ ((toIssue s request member want).take issued).map (⟨member, ·⟩) }
      else s
  | none =>
      if s.receipts.any (·.request == request) then s
      else
        let recorded := record s member want
        { held := s.held ++ ((toIssue s request member want).take issued).map (⟨member, ·⟩)
          receipts := ⟨request, member, recorded, false, false, false, want⟩ ::
            takeOver s.receipts member recorded }

/-- Decision (gents#3930 review): an approval whose tuples could not all be
issued removes every tuple its receipt alone accounts for, as revoking would,
but keeps the receipt live and the request pending. A failed approval leaves
no authority it granted; a retried approval reissues every still-derived tuple, and denying
or revoking the request still withdraws its receipt. -/
def abandon (s : State) (request : String) : State :=
  match liveReceipt s request with
  | none => s
  | some r => { s with held := s.held.filter (fun a => !removedBy s r a) }

theorem any_accounts_clearRestoreWhen (removes : Tuple → Bool) (rs : List Receipt) (m member : String)
    (t : Tuple) : (clearRestoreWhen removes rs m).any (accounts · member t) =
      rs.any (accounts · member t) := by
  simp only [clearRestoreWhen, List.any_map]
  congr 1
  funext r
  simp only [Function.comp_apply]
  split <;> rfl

theorem liveReceipt_spec {s : State} {request : String} {r : Receipt}
    (h : liveReceipt s request = some r) :
    r ∈ s.receipts ∧ r.request = request ∧ r.withdrawn = false := by
  unfold liveReceipt at h
  have mem := List.mem_of_find?_eq_some h
  have p := List.find?_some h
  simp at p
  exact ⟨mem, p.1, p.2⟩

/-- After revocation the member holds none of the authority the enrollment
alone derived: each recorded tuple is gone unless another live enrollment
still accounts for it. -/
theorem revoke_withdraws_derived (s : State) (request : String) (r : Receipt)
    (live : liveReceipt s request = some r) (t : Tuple) (recorded : r.tuples.contains t = true)
    (alone : accounted (revoke s request) r.member t = false) :
    holds (revoke s request) r.member t = false := by
  have ⟨_, req, _⟩ := liveReceipt_spec live
  simp only [revoke, live] at alone ⊢
  simp only [accounted, any_accounts_clearRestoreWhen] at alone
  simp only [holds, removedBy, req]
  rw [Bool.eq_false_iff]
  intro hc
  simp only [List.contains_iff_mem, List.mem_filter] at hc
  have hr := hc.2
  simp only [recorded, Bool.true_and, beq_self_eq_true, alone, Bool.not_false,
    Bool.not_true] at hr
  exact absurd hr (by decide)

/-- Revocation never removes an independent grant. -/
theorem revoke_preserves_independent (s : State) (request subject : String) (t : Tuple)
    (indep : independent s subject t = true) :
    (revoke s request).held.contains ⟨subject, t⟩ = true := by
  have heldA : s.held.contains ⟨subject, t⟩ = true := by
    simp only [independent, holds, Bool.and_eq_true] at indep
    exact indep.1.1
  have notAcc : accounted s subject t = false := by
    simp only [independent, Bool.and_eq_true, Bool.not_eq_true'] at indep
    exact indep.1.2
  unfold revoke
  split
  · exact heldA
  · rename_i r live
    have ⟨mem, _, notWithdrawn⟩ := liveReceipt_spec live
    have notRemoved : removedBy s r ⟨subject, t⟩ = false := by
      rw [Bool.eq_false_iff]
      intro h
      simp only [removedBy, Bool.and_eq_true, beq_iff_eq] at h
      have acc : accounts r subject t = true := by
        simp only [accounts, notWithdrawn, h.1.1, h.1.2, beq_self_eq_true, Bool.not_false,
          Bool.and_self]
      have : accounted s subject t = true := List.any_eq_true.mpr ⟨r, mem, acc⟩
      rw [this] at notAcc
      exact absurd notAcc (by decide)
    rw [List.contains_iff_mem] at heldA ⊢
    exact List.mem_filter.mpr ⟨heldA, by simp [notRemoved]⟩

/-- Revocation removes nothing but tuples the revoked receipt recorded for its
member: never another subject's authority, never an unrecorded tuple. -/
theorem revoke_removes_only_recorded (s : State) (request : String) (a : Held)
    (before : a ∈ s.held) (after : a ∉ (revoke s request).held) :
    ∃ r, liveReceipt s request = some r ∧ a.subject = r.member ∧ a.tuple ∈ r.tuples := by
  unfold revoke at after
  split at after
  · exact absurd before after
  · rename_i r live
    refine ⟨r, live, ?_⟩
    have removed : removedBy s r a = true := by
      by_contra h
      apply after
      exact List.mem_filter.mpr ⟨before, by simpa using h⟩
    simp only [removedBy, Bool.and_eq_true, beq_iff_eq] at removed
    exact ⟨removed.1.1, List.contains_iff_mem.mp removed.1.2⟩

theorem withdraw_has_no_live (rs : List Receipt) (request : String) :
    (withdraw rs request).find? (fun r => r.request == request && !r.withdrawn) = none := by
  rw [List.find?_eq_none]
  intro x hx
  simp only [withdraw, List.mem_map] at hx
  obtain ⟨y, _, rfl⟩ := hx
  by_cases h : y.request == request <;> simp [h]

theorem no_live_after_clearRestoreWhen (removes : Tuple → Bool) (rs : List Receipt)
    (request member : String)
    (retired : rs.find? (fun r => r.request == request && !r.withdrawn) = none) :
    (clearRestoreWhen removes rs member).find? (fun r => r.request == request && !r.withdrawn) =
      none := by
  rw [List.find?_eq_none] at retired ⊢
  intro x hx
  simp only [clearRestoreWhen, List.mem_map] at hx
  obtain ⟨y, hy, rfl⟩ := hx
  have h := retired y hy
  split <;> exact h

theorem revoke_of_no_live (s : State) (request : String) (h : liveReceipt s request = none) :
    revoke s request = s := by
  simp [revoke, h]

/-- Revocation is idempotent. -/
theorem revoke_idempotent (s : State) (request : String) :
    revoke (revoke s request) request = revoke s request := by
  apply revoke_of_no_live
  cases live : liveReceipt s request with
  | none => rw [revoke_of_no_live s request live]; exact live
  | some r =>
      simp only [revoke, live]
      exact no_live_after_clearRestoreWhen _ _ request r.member
        (withdraw_has_no_live s.receipts request)

/-- An abandoned approval leaves its member none of the authority its receipt
alone accounted for: the Node administrator relation and every permission
another live receipt does not also account for are gone. -/
theorem abandon_withdraws_derived (s : State) (request : String) (r : Receipt)
    (live : liveReceipt s request = some r) (t : Tuple) (recorded : r.tuples.contains t = true)
    (alone : (withdraw s.receipts r.request).any (accounts · r.member t) = false) :
    holds (abandon s request) r.member t = false := by
  simp only [abandon, live, holds, removedBy]
  rw [Bool.eq_false_iff]
  intro hc
  simp only [List.contains_iff_mem, List.mem_filter] at hc
  have hr := hc.2
  simp only [recorded, Bool.true_and, beq_self_eq_true, alone, Bool.not_false,
    Bool.not_true] at hr
  exact absurd hr (by decide)

/-- Abandoning keeps every receipt as it was: the request stays pending and
its receipt live. -/
theorem abandon_keeps_receipts (s : State) (request : String) :
    (abandon s request).receipts = s.receipts := by
  unfold abandon
  split <;> rfl

/-- Abandoning never removes an independent grant. -/
theorem abandon_preserves_independent (s : State) (request subject : String) (t : Tuple)
    (indep : independent s subject t = true) :
    (abandon s request).held.contains ⟨subject, t⟩ = true := by
  have heldA : s.held.contains ⟨subject, t⟩ = true := by
    simp only [independent, holds, Bool.and_eq_true] at indep
    exact indep.1.1
  have notAcc : accounted s subject t = false := by
    simp only [independent, Bool.and_eq_true, Bool.not_eq_true'] at indep
    exact indep.1.2
  unfold abandon
  split
  · exact heldA
  · rename_i r live
    have ⟨mem, _, notWithdrawn⟩ := liveReceipt_spec live
    have notRemoved : removedBy s r ⟨subject, t⟩ = false := by
      rw [Bool.eq_false_iff]
      intro h
      simp only [removedBy, Bool.and_eq_true, beq_iff_eq] at h
      have acc : accounts r subject t = true := by
        simp only [accounts, notWithdrawn, h.1.1, h.1.2, beq_self_eq_true, Bool.not_false,
          Bool.and_self]
      have : accounted s subject t = true := List.any_eq_true.mpr ⟨r, mem, acc⟩
      rw [this] at notAcc
      exact absurd notAcc (by decide)
    rw [List.contains_iff_mem] at heldA ⊢
    exact List.mem_filter.mpr ⟨heldA, by simp [notRemoved]⟩

/-- Abandoning never removes a tuple another live approval accounts for. -/
theorem abandon_preserves_other_approvals (s : State) (request : String) (a : Held)
    (o : Receipt) (other : o ∈ s.receipts) (otherRequest : (o.request == request) = false)
    (owns : accounts o a.subject a.tuple = true) (before : a ∈ s.held) :
    a ∈ (abandon s request).held := by
  unfold abandon
  split
  · exact before
  · rename_i r live
    have ⟨_, req, _⟩ := liveReceipt_spec live
    refine List.mem_filter.mpr ⟨before, ?_⟩
    simp only [removedBy, Bool.not_and, Bool.not_not]
    by_cases hs : (a.subject == r.member) = true
    · have still : o ∈ withdraw s.receipts r.request := by
        simp only [withdraw, List.mem_map]
        refine ⟨o, other, ?_⟩
        rw [req, otherRequest]
        rfl
      have : (withdraw s.receipts r.request).any (accounts · r.member a.tuple) = true := by
        rw [beq_iff_eq] at hs
        rw [← hs]
        exact List.any_eq_true.mpr ⟨o, still, owns⟩
      simp [this]
    · simp [Bool.eq_false_iff.mpr hs]

/-- A grant never records a tuple the member held independently, so revoking
it can never withdraw that tuple. -/
theorem grant_records_no_independent (s : State) (member : String) (want : List Tuple)
    (t : Tuple) (indep : independent s member t = true) :
    (record s member want).contains t = false := by
  simp [record, indep]

/-- The participant's permissions are among the operator's. -/
theorem participant_permissions_are_operator_permissions :
    ((receives .participantUser).flatMap GrantSet.permissions).all
      (fun p => derived.contains (.permission p)) = true := by decide

/-- Every tuple a level derives is one this build derives. -/
theorem every_level_is_derivable (level : Level) (t : Tuple) (h : t ∈ level.tuples) :
    derivable t = true := by
  cases level with
  | peer => simp [Level.tuples] at h
  | operator =>
      cases t with
      | agentInvoker _ => rfl
      | _ => exact List.contains_iff_mem.mpr h
  | participant agents =>
      simp only [Level.tuples, List.mem_append, List.mem_map, List.mem_flatMap] at h
      rcases h with ⟨_, _, rfl⟩ | ⟨g, hg, p, hp, rfl⟩
      · rfl
      · exact List.all_eq_true.mp participant_permissions_are_operator_permissions p
          (List.mem_flatMap.mpr ⟨g, hg, hp⟩)

/-- A new receipt never names a retired tuple. -/
theorem record_names_no_retired_tuple (s : State) (member : String) (level : Level) (t : Tuple)
    (h : t ∈ record s member level.tuples) : retired t = false := by
  simp only [record, List.mem_filter] at h
  simp [retired, every_level_is_derivable level t h.1]

/-- A repeated grant never issues a retired tuple the member does not hold. -/
theorem reissue_never_issues_a_retired_tuple (s : State) (r : Receipt) (member : String)
    (t : Tuple) (ret : retired t = true) (absent : holds s member t = false) :
    holds (reissue s r member) member t = false := by
  simp only [retired, Bool.not_eq_true'] at ret
  unfold holds reissue reissued at *
  rw [Bool.eq_false_iff] at absent ⊢
  intro h
  rw [List.contains_iff_mem, List.mem_append] at h
  rcases h with h | h
  · exact absent (List.contains_iff_mem.mpr h)
  · obtain ⟨u, hu, eq⟩ := List.mem_map.mp h
    simp only [Held.mk.injEq, true_and] at eq
    subst eq
    simp [ret] at hu

/-- After an admitted fresh grant the member holds every tuple of its level. -/
theorem grant_derives_all (s : State) (request member : String) (want : List Tuple)
    (admitted : levelStep s request member want = .admit)
    (fresh : s.receipts.any (·.request == request) = false) (t : Tuple) (d : t ∈ want) :
    holds (grant s request member want) member t = true := by
  rw [grant, if_neg (by simp [admitted]), if_neg (by simp [fresh])]
  unfold holds
  rw [List.contains_iff_mem, List.mem_append]
  by_cases h : holds s member t = true
  · exact Or.inl (List.contains_iff_mem.mp h)
  · refine Or.inr (List.mem_map.mpr ⟨t, List.mem_filter.mpr ⟨?_, by rw [Bool.not_eq_true']; exact Bool.eq_false_iff.mpr h⟩, rfl⟩)
    exact List.mem_filter.mpr ⟨d, by simp [independent, h]⟩

/-- Revoking a membership withdraws every live receipt its member holds,
whichever request issued it, and every tuple only those receipts accounted
for. A renewal is a new request with its own receipt, so withdrawing by
request alone would leave the earlier generation's receipt accounting for
the member's authority after revocation. Decision (maintainer,
2026-11-11, #3681): a revoked member keeps no authority any enrollment of
its membership derived, and no restoration of a relation it withdraws stays
owed. -/
def revokeMember (s : State) (member : String) : State :=
  { held := s.held.filter (fun a =>
      !(a.subject == member && s.receipts.any (accounts · member a.tuple)))
    receipts := clearRestoreWhen (fun t => accounted s member t)
      (s.receipts.map (fun r =>
        if r.member == member then { r with withdrawn := true } else r)) member }

/-- After a membership is revoked no live receipt accounts for its member. -/
theorem revokeMember_leaves_no_live_receipt (s : State) (member : String) (t : Tuple) :
    accounted (revokeMember s member) member t = false := by
  simp only [accounted, revokeMember, any_accounts_clearRestoreWhen, List.any_map,
    Bool.eq_false_iff]
  intro h
  obtain ⟨r, _, hr⟩ := List.any_eq_true.mp h
  by_cases hm : r.member = member
  · simp [Function.comp, accounts, hm] at hr
  · simp [Function.comp, accounts, hm] at hr

/-- After a membership is revoked its member holds no tuple any of its
enrollments accounted for. -/
theorem revokeMember_withdraws_every_generation (s : State) (member : String) (t : Tuple)
    (acc : accounted s member t = true) : holds (revokeMember s member) member t = false := by
  simp only [holds, revokeMember, Bool.eq_false_iff]
  intro h
  rw [List.contains_iff_mem, List.mem_filter] at h
  simp only [accounted] at acc
  simp [acc] at h

/-- Revoking a membership never removes an independent grant. -/
theorem revokeMember_preserves_independent (s : State) (member subject : String) (t : Tuple)
    (indep : independent s subject t = true) :
    (revokeMember s member).held.contains ⟨subject, t⟩ = true := by
  simp only [independent, holds, accounted, Bool.and_eq_true, Bool.not_eq_true'] at indep
  rw [List.contains_iff_mem] at indep ⊢
  simp only [revokeMember, List.mem_filter]
  refine ⟨indep.1.1, ?_⟩
  by_cases hs : subject = member
  · subst hs; simp [indep.1.2]
  · simp [hs]

/-! ### Operator decisions -/

/-- An operator's decision on a pending client enrollment. Only a client
enrollment derives authority; approving another profile admits its route
alone.

Decision: approving is admission, at the `Level` the approver names. `gents p2p enrollment approve`, desktop pairing, the
desktop's Approve and the Agent `p2p` tool's `enrollment_approve` all run one
handler, `approve_enrollment`, which runs `grant` (receipt first, then the
derived tuples) before the approval commits, so an approval never stands
without its authority, a failed grant approves nothing, and a retried approval
finds the receipt and reissues it (`grant` is idempotent per request). An
approval whose tuples could not all be issued runs `abandon`, so a failed
approval leaves none of its authority behind. Denying
runs `revoke`, so a grant whose approval never committed is withdrawn and no
derived authority outlives a denial. Rust owners: `approve_enrollment` (grant,
then approve) and the runtime enrollment store's denial, which retires the
request's live receipt and owes its administration withdrawal
(`revokeBy nodeStanding`). -/
inductive Decision where
  | approve
  | deny
  | revoke
  deriving DecidableEq, Repr

/-- Denying withdraws only the denied request's grant: the member's current
membership, if any, stands. Revoking ends the membership and withdraws every
generation's grant (`revokeMember`). -/
def applyDecision (s : State) (request member : String) (decision : Decision)
    (level : Level := .operator) : State :=
  match decision with
  | .approve => grant s request member level.tuples
  | .deny => revoke s request
  | .revoke => revokeMember s member

/-- An admitted approval leaves its member holding every tuple of its level. -/
theorem approve_derives_all (s : State) (request member : String) (level : Level)
    (admitted : levelStep s request member level.tuples = .admit)
    (fresh : s.receipts.any (·.request == request) = false) (t : Tuple) (d : t ∈ level.tuples) :
    holds (applyDecision s request member .approve level) member t = true :=
  grant_derives_all s request member level.tuples admitted fresh t d

/-- Denying a request no grant recorded changes nothing. -/
theorem deny_without_grant_changes_nothing (s : State) (request member : String)
    (h : liveReceipt s request = none) : applyDecision s request member .deny = s :=
  revoke_of_no_live s request h

/-! ### One level at a time -/

/-- An admitted approval leaves no live enrollment accounting for a derivable
tuple beyond its level: a participant is never also administrator by an
earlier approval. -/
theorem admitted_approval_never_exceeds_its_level (s : State) (request member : String)
    (want : List Tuple) (admitted : levelStep s request member want = .admit) (t : Tuple)
    (known : derivable t = true) (acc : accounted (grant s request member want) member t = true) :
    covers want t = true := by
  have old : ∀ r ∈ s.receipts, accounts r member t = true → covers want t = true := by
    intro r mem h
    simp only [accounts, Bool.and_eq_true, Bool.not_eq_true'] at h
    unfold levelStep at admitted
    split at admitted
    · cases admitted
    · split at admitted
      · cases admitted
      · split at admitted
        · cases admitted
        · rename_i _ _ none
          rw [← Bool.not_eq_false]
          intro beyond
          apply none
          refine List.any_eq_true.mpr ⟨r, mem, ?_⟩
          simp only [Receipt.exceeds, Bool.and_eq_true, Bool.not_eq_true']
          refine ⟨h.1.2, h.1.1, List.any_eq_true.mpr ⟨t, List.contains_iff_mem.mp h.2, ?_⟩⟩
          simp [known, beyond]
  obtain ⟨r, mem, h⟩ := List.any_eq_true.mp acc
  rw [grant, if_neg (by simp [admitted])] at mem
  split at mem
  · split at mem
    · split at mem
      · exact old r mem h
      · exact old r mem h
    · exact old r mem h
  · rcases List.mem_cons.mp mem with rfl | mem
    · simp only [accounts, Bool.and_eq_true] at h
      have w := (List.mem_filter.mp (List.contains_iff_mem.mp h.2)).1
      cases t <;> simp [covers, List.contains_iff_mem, w]
    · simp only [takeOver, List.mem_map] at mem
      obtain ⟨x, hx, rfl⟩ := mem
      refine old x hx ?_
      split at h <;> simpa [accounts] using h

theorem participant_contains_no_node_admin (agents : List String) :
    (Level.participant agents).tuples.contains .nodeAdministrator = false := by
  rw [Bool.eq_false_iff]
  intro h
  simp only [Level.tuples, List.contains_iff_mem, List.mem_append, List.mem_map, List.mem_flatMap] at h
  rcases h with ⟨_, _, h⟩ | ⟨_, _, _, _, h⟩ <;> cases h

/-- An admitted participant grant never gives `nodeAdministrator` to a member
that did not already hold it, nor leaves it accounted for or owed. -/
theorem admitted_participant_never_grants_node_administrator
    (s : State) (request member : String) (agents : List String)
    (notHeld : holds s member .nodeAdministrator = false)
    (admitted : levelStep s request member (Level.participant agents).tuples = .admit) :
    holds (grant s request member (Level.participant agents).tuples) member .nodeAdministrator = false ∧
      accounted (grant s request member (Level.participant agents).tuples) member .nodeAdministrator = false := by
  set want := (Level.participant agents).tuples
  have noAdmin : want.contains .nodeAdministrator = false := participant_contains_no_node_admin agents
  have noCover : covers want .nodeAdministrator = false := noAdmin
  have notAcc : accounted (grant s request member want) member .nodeAdministrator = false := by
    rw [Bool.eq_false_iff]
    intro acc
    have cov := admitted_approval_never_exceeds_its_level s request member want admitted
      .nodeAdministrator (by decide) acc
    exact absurd cov (by simp [noCover])
  refine ⟨?_, notAcc⟩
  rw [grant, if_neg (by simp [admitted])]
  split
  · cases live : liveReceipt s request with
    | none => exact notHeld
    | some r =>
        by_cases hm : r.member == member
        · simp only [hm, if_true, holds, reissue, reissued]
          rw [Bool.eq_false_iff]
          intro h
          simp only [List.contains_iff_mem, List.mem_append, List.mem_map] at h
          rcases h with old | ⟨t, ht, eq⟩
          · have hhold : holds s member .nodeAdministrator = true := List.contains_iff_mem.mpr old
            exact absurd hhold (by simp [notHeld])
          · simp only [Held.mk.injEq, true_and] at eq
            subst eq
            have ⟨_, _, notW⟩ := liveReceipt_spec live
            have hreq : r.requested.contains .nodeAdministrator = true := by
              simp only [List.mem_filter, Bool.and_eq_true] at ht
              exact ht.2.1.2
            unfold levelStep at admitted
            split at admitted
            · cases admitted
            · rename_i noDiff
              apply noDiff
              refine List.any_eq_true.mpr ⟨r, (liveReceipt_spec live).1, ?_⟩
              simp [(liveReceipt_spec live).2.1, notW]
              exact Or.inl ⟨.nodeAdministrator, List.contains_iff_mem.mp hreq,
                fun h => Bool.false_ne_true (noAdmin ▸ List.contains_iff_mem.mpr h)⟩
        · simp [hm, notHeld]
  · simp only [holds]
    rw [Bool.eq_false_iff]
    intro h
    simp only [List.contains_iff_mem, List.mem_append, List.mem_map] at h
    rcases h with old | ⟨t, ht, eq⟩
    · have hhold : holds s member .nodeAdministrator = true := List.contains_iff_mem.mpr old
      exact absurd hhold (by simp [notHeld])
    · simp only [Held.mk.injEq, true_and] at eq
      subst eq
      have memWant : Tuple.nodeAdministrator ∈ want :=
        (List.mem_filter.mp (List.mem_filter.mp ht).1).1
      have hc : want.contains .nodeAdministrator = true := List.contains_iff_mem.mpr memWant
      rw [noAdmin] at hc
      exact Bool.false_ne_true hc

/-- The peer level derives no relation and no node permission. -/
theorem peer_grants_nothing : Level.peer.tuples = [] := rfl

/-- A peer approval issues nothing and records an empty receipt, whatever its
member already holds. -/
theorem peer_approval_issues_nothing (s : State) (request member : String)
    (fresh : s.receipts.any (·.request == request) = false) :
    (grant s request member Level.peer.tuples).held = s.held ∧
      ∀ t, accounted (grant s request member Level.peer.tuples) member t = true →
        accounted s member t = true := by
  unfold grant
  split
  · exact ⟨rfl, fun _ h => h⟩
  · rw [if_neg (by simp [fresh])]
    refine ⟨by simp [record, Level.tuples], ?_⟩
    intro t acc
    obtain ⟨r, mem, h⟩ := List.any_eq_true.mp acc
    rcases List.mem_cons.mp mem with rfl | mem
    · simp [accounts, record, Level.tuples] at h
    · simp only [takeOver, List.mem_map] at mem
      obtain ⟨x, hx, rfl⟩ := mem
      refine List.any_eq_true.mpr ⟨x, hx, ?_⟩
      split at h <;> simpa [accounts] using h

/-- A fresh peer approval the level check admits records one live receipt that
names its member and nothing else: no tuple recorded, none requested, nothing
owed. -/
theorem peer_approval_records_empty_receipt (s : State) (request member : String)
    (fresh : s.receipts.any (·.request == request) = false)
    (admitted : levelStep s request member Level.peer.tuples = .admit) :
    liveReceipt (grant s request member Level.peer.tuples) request =
      some ⟨request, member, [], false, false, false, []⟩ := by
  unfold grant
  rw [if_neg (by simp [admitted]), if_neg (by simp [fresh])]
  simp [liveReceipt, record, Level.tuples]

/-- The level a receipt's requested tuples name, as an enrollment's history
reports it: nothing is a peer, Node administration an operator, and anything
else a participant of the Agents named. -/
def Level.named (requested : List Tuple) : Level :=
  if requested.isEmpty then .peer
  else if requested.contains .nodeAdministrator then .operator
  else .participant (requested.filterMap fun
    | .agentInvoker agent => some agent
    | _ => none)

/-- A receipt names the level its approval was given. -/
theorem named_is_the_level_approved (level : Level) : Level.named level.tuples = level := by
  cases level with
  | peer => rfl
  | operator => simp [Level.named, Level.tuples]
  | participant agents =>
      have none := participant_contains_no_node_admin agents
      have some : (Level.participant agents).tuples.isEmpty = false := by
        have : ((receives .participantUser).flatMap
            (·.permissions.map Tuple.permission)).isEmpty = false := by decide
        simp only [Level.tuples, List.isEmpty_eq_false_iff, ne_eq, List.append_eq_nil_iff,
          not_and] at this ⊢
        exact fun _ => this
      have permissions : ((receives .participantUser).flatMap
          (·.permissions.map Tuple.permission)).filterMap (fun
            | .agentInvoker agent => Option.some agent
            | _ => Option.none) = [] := by decide
      have invokers : ∀ named : List String, (named.map Tuple.agentInvoker).filterMap (fun
            | .agentInvoker agent => Option.some agent
            | _ => Option.none) = named := by
        intro named
        induction named with
        | nil => rfl
        | cons _ _ ih => simp only [List.map_cons, List.filterMap_cons, ih]
      simp only [Level.named, some, none]
      simp [Level.tuples, permissions, invokers agents]

/-! ### What a participant may use

Granting `session_writer` makes an Agent's configured authority reachable to
its invokers (`Household.configuredAuthorityPremise`). An Agent that
administers the Node, as the Engineer does, or that may invoke or configure one
that does, would hand a participant Node administration by asking for it.

Decision (gents#3628): no approval shares such an Agent, whether the approver
named it or took every Agent of the Node. What a shared Agent's other tools
reach, such as a shell on the host, stays the configuring person's decision. -/

/-- One Agent as the approver observes it: whether it holds the Node's
`administrator` relation, and the Agents it may invoke, configure or
administer. -/
structure AgentReach where
  agent : String
  administers : Bool
  controls : List String
  deriving DecidableEq, Repr

def reachesAdministration : Nat → List AgentReach → String → Bool
  | 0, _, _ => false
  | fuel + 1, agents, a =>
      agents.any (fun x => x.agent == a &&
        (x.administers || x.controls.any (reachesAdministration fuel agents)))

/-- The Agents a participant approval may share. Every simple path is at most
as long as the list. -/
def shareable (agents : List AgentReach) : List String :=
  (agents.filter (fun x => !reachesAdministration agents.length agents x.agent)).map (·.agent)

theorem no_administrator_is_shared (agents : List AgentReach) (x : AgentReach)
    (mem : x ∈ agents) (administers : x.administers = true) : x.agent ∉ shareable agents := by
  intro h
  simp only [shareable, List.mem_map, List.mem_filter, Bool.not_eq_true'] at h
  obtain ⟨y, ⟨_, safe⟩, same⟩ := h
  rw [same] at safe
  have some : agents.length ≠ 0 := by
    cases agents <;> simp_all
  obtain ⟨n, hn⟩ := Nat.exists_eq_succ_of_ne_zero some
  rw [hn, reachesAdministration] at safe
  have : agents.any (fun z => z.agent == x.agent &&
      (z.administers || z.controls.any (reachesAdministration n agents))) = true :=
    List.any_eq_true.mpr ⟨x, mem, by simp [administers]⟩
  rw [this] at safe
  cases safe

theorem an_agent_that_reaches_an_administrator_is_not_shared :
    shareable [⟨"engineer", true, []⟩, ⟨"lead", false, ["worker"]⟩, ⟨"worker", false, ["engineer"]⟩,
      ⟨"writer", false, ["writer", "reviewer"]⟩, ⟨"reviewer", false, []⟩] =
        ["writer", "reviewer"] := by decide

/-- No live participant receipt names an Agent that reaches Node administration. -/
def participantAgentsShareable (s : State) (agents : List AgentReach) : Bool :=
  s.receipts.all fun r =>
    r.withdrawn || r.tuples.all fun t =>
      match t with
      | .agentInvoker a => !reachesAdministration agents.length agents a
      | _ => true

/-- A reach-changing write (elevating an Agent to Node administration or adding
a controlling edge toward an Agent) is admitted only when every live participant
receipt's Agents remain unable to reach Node administration under the resulting
graph. -/
def reachChangeAdmitted (s : State) (after : List AgentReach) : Bool :=
  participantAgentsShareable s after

theorem admitted_reach_change_preserves_shareability (s : State) (after : List AgentReach)
    (ok : reachChangeAdmitted s after = true) (r : Receipt) (mem : r ∈ s.receipts)
    (live : r.withdrawn = false) (a : String) (shared : Tuple.agentInvoker a ∈ r.tuples) :
    reachesAdministration after.length after a = false := by
  simp only [reachChangeAdmitted, participantAgentsShareable, List.all_eq_true,
    Bool.or_eq_true] at ok
  have hr := (ok r mem).resolve_left (by simp [live])
  simpa using hr (.agentInvoker a) shared

/-! ### What each level reaches

The two native gates a member passes, over the relations and permissions its
level derives: its node permissions (NAC) and the Household policy (DAC). -/

inductive Admission where
  | peer
  | participant
  | operator
  /-- A participant whose enrollment was revoked or expired, as the runtime
  leaves it before a manager settles the owed relations. -/
  | endedParticipant
  deriving DecidableEq, Repr

inductive Probe where
  | readNode
  | updateNode
  | administerNode
  | readConfiguration
  | updateConfiguration
  | readSharedAgent
  | updateSharedAgent
  | invokeSharedAgent
  | invokeOtherAgent
  | shareSharedAgent
  | readOwnersSession
  | readOwnSession
  | updateOwnSession
  deriving DecidableEq, Repr

def Admission.held : Admission → List Tuple
  | .peer => Level.peer.tuples
  | .participant => (Level.participant ["shared"]).tuples
  | .operator => Level.operator.tuples
  | .endedParticipant => (Level.participant ["shared"]).tuples.filter Tuple.relation

def Tuple.household (member : String) : Tuple → Option Household.Relation
  | .nodeAdministrator => some ⟨"nodes", "node", "administrator", .actor member⟩
  | .agentInvoker agent => some ⟨"agents", agent, "session_writer", .actor member⟩
  | .permission _ => none

/-- The owner's Node with two Agents, a configuration document and the owner's
session, and the session the member started with the shared Agent. -/
def admittedState (a : Admission) : Household.State :=
  { objects := [⟨"nodes", "node", "owner"⟩, ⟨"agents", "shared", "owner"⟩,
      ⟨"agents", "other", "owner"⟩, ⟨"configuration", "tools", "owner"⟩,
      ⟨"sessions", "owners", "owner"⟩, ⟨"sessions", "own", "member"⟩]
    relations := ["shared", "other"].flatMap (fun agent =>
        [⟨"agents", agent, "parent", .object "nodes" "node"⟩,
         ⟨"agents", agent, "administrator", .entitySet "nodes" "node" "owner"⟩,
         ⟨"agents", agent, "administrator", .entitySet "nodes" "node" "administrator"⟩]) ++
      [⟨"configuration", "tools", "parent", .object "nodes" "node"⟩,
       ⟨"sessions", "owners", "parent", .object "agents" "shared"⟩,
       ⟨"sessions", "own", "parent", .object "agents" "shared"⟩] ++
      a.held.filterMap (Tuple.household "member")
    enrolled := ["member"] }

def reaches (admission : Admission) (probe : Probe) : Bool :=
  let nac (name : String) := admission.held.contains (.permission name)
  let dac := Household.allowed 8 (admittedState admission) "member"
  let read (resource id : String) := nac "read-document" && dac resource id "read"
  let update (resource id : String) := nac "update-document" && dac resource id "update"
  let manage (relation : Household.Relation) :=
    nac "add-dac-relation" && Household.mayManage (admittedState admission) "member" relation
  match probe with
  | .readNode => read "nodes" "node"
  | .updateNode => update "nodes" "node"
  | .administerNode => manage ⟨"nodes", "node", "administrator", .actor "another"⟩
  | .readConfiguration => read "configuration" "tools"
  | .updateConfiguration => update "configuration" "tools"
  | .readSharedAgent => read "agents" "shared"
  | .updateSharedAgent => update "agents" "shared"
  | .invokeSharedAgent => nac "read-document" && dac "agents" "shared" "invoke"
  | .invokeOtherAgent => nac "read-document" && dac "agents" "other" "invoke"
  | .shareSharedAgent => manage ⟨"agents", "shared", "session_writer", .actor "another"⟩
  | .readOwnersSession => read "sessions" "owners"
  | .readOwnSession => read "sessions" "own"
  | .updateOwnSession => update "sessions" "own"

def probes : List Probe :=
  [.readNode, .updateNode, .administerNode, .readConfiguration, .updateConfiguration,
   .readSharedAgent, .updateSharedAgent, .invokeSharedAgent, .invokeOtherAgent, .shareSharedAgent,
   .readOwnersSession, .readOwnSession, .updateOwnSession]

/-- A participant reads and invokes the Agents shared with it and uses its own
sessions, and nothing else. -/
theorem a_participant_uses_shared_agents_and_its_own_sessions_only :
    probes.filter (reaches .participant) =
      [.readSharedAgent, .invokeSharedAgent, .readOwnSession, .updateOwnSession] := by
  native_decide

/-- A peer reaches none of the thirteen probes. It holds no node permission, so
the node permission gate (NAC) refuses every one of them, including reading and
updating the session it owns, which the Household policy (DAC) alone admits
(`a_peers_own_session_is_refused_by_node_permissions_alone`). -/
theorem a_peer_reaches_nothing :
    probes.all (fun p => !reaches .peer p) = true := by native_decide

/-- The Household policy admits a peer to the session it owns; only its missing
node permissions keep it out. -/
theorem a_peers_own_session_is_refused_by_node_permissions_alone :
    Household.allowed 8 (admittedState .peer) "member" "sessions" "own" "read" = true ∧
      Household.allowed 8 (admittedState .peer) "member" "sessions" "own" "update" = true ∧
      (Admission.held .peer).all (fun t => !t.relation) = true ∧
      reaches .peer .readOwnSession = false ∧ reaches .peer .updateOwnSession = false := by
  native_decide

theorem an_operator_reaches_everything :
    probes.all (reaches .operator) = true := by native_decide

/-- Access ends when the enrollment does: the runtime withdraws the node
permissions at once, before a manager removes the owed relations. -/
theorem an_ended_participant_reaches_nothing :
    probes.all (fun p => !reaches .endedParticipant p) = true := by native_decide

/-! ### Executable fixtures -/

def ops : List Tuple := GrantSet.operatorUser.permissions.map Tuple.permission

def heldOf (s : State) (member : String) : List String :=
  (derived.filter (holds s member)).map Tuple.name

def fresh : State := { held := [⟨"owner", .nodeAdministrator⟩], receipts := [] }

/-- Granting and revoking one enrollment returns the member to what it held. -/
theorem grant_then_revoke_restores :
    let s := revoke (grant fresh "request" "member") "request"
    heldOf s "member" = [] ∧ heldOf s "owner" = ["node-administrator"] := by decide

/-- A permission the member held independently before the grant survives. -/
theorem prior_independent_permission_survives :
    let s0 := grantIndependent fresh ⟨"member", .permission "read-document"⟩
    let s := revoke (grant s0 "request" "member") "request"
    heldOf s "member" = ["read-document"] := by decide

/-- A tuple a second live enrollment also accounts for stays until both are
revoked. -/
theorem shared_tuple_waits_for_last_enrollment :
    let s1 := grant (grant fresh "a" "member") "b" "member"
    heldOf (revoke s1 "a") "member" = derived.map Tuple.name ∧
      heldOf (revoke (revoke s1 "a") "b") "member" = [] := by decide


/-- An approval grants exactly the enrolled-User authority: the Node
`administrator` relation and every `operatorUser` permission. -/
theorem approve_grants_node_administrator_and_operator_user :
    heldOf (applyDecision fresh "request" "member" .approve) "member" =
      "node-administrator" :: GrantSet.operatorUser.permissions := by decide

/-- A participant's approval grants its Agents and permissions and no Node
relation; revoking the membership withdraws all of it. -/
theorem participant_approval_grants_no_node_relation :
    let s := applyDecision fresh "request" "member" .approve (.participant ["a", "b"])
    (s.held.filter (·.subject == "member")).map (·.tuple.name) =
      ["agent-invoker:a", "agent-invoker:b"] ++ GrantSet.participantUser.permissions ∧
      (applyDecision s "request" "member" .revoke).held = fresh.held := by native_decide

/-- Denying after a grant whose approval did not commit withdraws it. -/
theorem deny_withdraws_an_unapproved_grant :
    let s := applyDecision (applyDecision fresh "request" "member" .approve) "request" "member" .deny
    heldOf s "member" = [] ∧ heldOf s "owner" = ["node-administrator"] := by decide

/-- Denying a request nothing was granted for grants nothing. -/
theorem deny_grants_nothing :
    heldOf (applyDecision fresh "request" "member" .deny) "member" = [] := by decide

/-- Every point an approval's issuing can fail at. -/
def issuePoints : List Nat := List.range (derived.length + 1)

/-- An approval abandoned at any point leaves its member nothing, keeps a
permission the member held independently, and keeps what another approval
granted. -/
theorem abandoned_approval_leaves_no_authority :
    issuePoints.all (fun k =>
      heldOf (abandon (grantInterrupted fresh "request" "member" k) "request") "member" = [] &&
      heldOf (abandon (grantInterrupted
          (grantIndependent fresh ⟨"member", .permission "read-document"⟩) "request" "member" k)
          "request") "member" = ["read-document"] &&
      heldOf (abandon (grantInterrupted (grant fresh "other" "member") "request" "member" k)
          "request") "member" = derived.map Tuple.name) = true := by decide

/-- A retried approval after an abandoned one is exactly a clean approval,
and denying after an abandoned approval is exactly a denial of a clean one. -/
theorem retried_approval_after_abandon_is_a_clean_approval :
    issuePoints.all (fun k =>
      [fresh, grantIndependent fresh ⟨"member", .permission "read-document"⟩,
          grant fresh "other" "member"].all (fun s =>
        grant (abandon (grantInterrupted s "request" "member" k) "request") "request" "member" ==
            grant s "request" "member" &&
        revoke (abandon (grantInterrupted s "request" "member" k) "request") "request" ==
            revoke (grant s "request" "member") "request")) = true := by decide

/-- A renewed membership: revoking only the current request's receipt leaves
the first generation's receipt holding every derived tuple, which revoking
the membership withdraws. -/
theorem revoke_after_renewal_withdraws_every_generation :
    let s := grant (grant fresh "first" "member") "renewal" "member"
    heldOf (revoke s "renewal") "member" = derived.map Tuple.name ∧
      heldOf (revokeMember s "member") "member" = [] ∧
      heldOf (revokeMember s "member") "owner" = ["node-administrator"] := by decide

/-- A receipt an earlier build wrote with a permission this build no longer
derives: revoking the membership withdraws it with the rest, and re-approving
the live receipt issues only what is still derived. -/
def withRetired : State :=
  let recorded := derived ++ [.permission "get-nac-status"]
  { held := recorded.map (⟨"member", ·⟩)
    receipts := [⟨"request", "member", recorded, false, false, false, derived⟩] }

theorem a_retired_permission_is_withdrawn_and_never_reissued :
    let r : Receipt := ⟨"request", "member", derived ++ [.permission "get-nac-status"], false, false, false, derived⟩
    heldOf (revokeMember withRetired "member") "member" = [] ∧
      holds (revokeMember withRetired "member") "member" (.permission "get-nac-status") = false ∧
      reissued { withRetired with held := [] } r "member" = derived := by decide

/-! ### Who may decide

The approver writes the member's Node `administrator` relation under its own
identity: a User through its signed client, an Agent through its managed
identity. Native document ACP admits that write only for the Node owner or a
holder of a relation that manages `administrator`, which the Household policy
gives `administrator` alone. So whether an approval proceeds is decided by
ACP and by nothing else: no surface, tool grant or operator signature widens
it. The Node key signs the decision only after the grant committed.

Decision (maintainer, 2026-11-11, #3681):
1. An Agent that administers the Node (such as the Engineer) may approve an
   enrollment; a non-administrator Agent is refused by ACP.
2. Deny and revoke require the same Node-administrator standing as approve,
   enforced by ACP on every surface (`nonApprovalDecision`). -/

/-- The approver's standing on the Node an enrollment joins. -/
inductive Standing where
  | owner
  | administrator
  | runtimeReader
  | unrelated
  deriving DecidableEq, Repr

def Standing.relation : Standing → Option String
  | .administrator => some "administrator"
  | .runtimeReader => some "runtime_reader"
  | .owner | .unrelated => none

/-- A Node owned by `user`, with the approver holding its standing. -/
def standingState (standing : Standing) : Household.State :=
  { objects := [⟨"nodes", "node", if standing == .owner then "approver" else "user"⟩]
    relations := match standing.relation with
      | some relation => [⟨"nodes", "node", relation, .actor "approver"⟩]
      | none => []
    enrolled := [] }

/-- ACP admits the approver's write of the member's Node `administrator`
relation. External premise: the pinned DefraDB DAC relation management. -/
def grantAdmitted (standing : Standing) : Bool :=
  Household.mayManage (standingState standing) "approver"
    ⟨"nodes", "node", "administrator", .actor "member"⟩

/-- A named relation does not include the authority implied by ownership. -/
def holdsAdministratorRelation (state : Household.State) (member : String) : Bool :=
  Household.allowed 5 state member "nodes" "node" "administrator"

theorem administrator_observation_distinguishes_owner_from_direct_grant :
    holdsAdministratorRelation (standingState .owner) "approver" = false ∧
    holdsAdministratorRelation (standingState .administrator) "approver" = true ∧
    holdsAdministratorRelation (standingState .unrelated) "approver" = false ∧
    holdsAdministratorRelation (standingState .runtimeReader) "approver" = false := by
  native_decide

/-- A wildcard relation satisfies a named permission check without proving a
direct member tuple. A receipt must preserve the exact native tuple. -/
theorem wildcard_is_not_evidence_of_a_direct_administrator_tuple :
    let state : Household.State :=
      { objects := [⟨"nodes", "node", "owner"⟩]
        relations := [⟨"nodes", "node", "administrator", .wildcard⟩]
        enrolled := [] }
    (holdsAdministratorRelation state "member",
     state.relations.contains ⟨"nodes", "node", "administrator", .actor "member"⟩) =
      (true, false) := by native_decide

/-- Only an actor who can manage the administrator relation may observe a
member's exact administrator relationship. -/
def observeAdministrator (state : Household.State) (approver member : String) : Option Bool :=
  if Household.mayManage state approver
      ⟨"nodes", "node", "administrator", .actor member⟩ then
    some (state.relations.contains ⟨"nodes", "node", "administrator", .actor member⟩)
  else none

theorem administrator_observation_requires_native_management_authority :
    observeAdministrator (standingState .owner) "approver" "member" = some false ∧
    observeAdministrator (standingState .administrator) "approver" "approver" = some true ∧
    observeAdministrator (standingState .runtimeReader) "approver" "approver" = none ∧
    observeAdministrator (standingState .unrelated) "approver" "approver" = none := by
  native_decide

theorem exact_administrator_observation_excludes_wildcard :
    let state : Household.State :=
      { objects := [⟨"nodes", "node", "owner"⟩]
        relations := [⟨"nodes", "node", "administrator", .wildcard⟩]
        enrolled := [] }
    observeAdministrator state "owner" "member" = some false := by
  native_decide

/-- The approver's Node with the member's `administrator` relations: a direct
one naming the member, a wildcard one, both or neither. -/
def observationState (standing : Standing) (direct wildcard : Bool) : Household.State :=
  let base := standingState standing
  { base with relations := base.relations ++
      (if direct then [⟨"nodes", "node", "administrator", .actor "member"⟩] else []) ++
      (if wildcard then [⟨"nodes", "node", "administrator", .wildcard⟩] else []) }

/-- What the approver observes of the member's exact `administrator`
relationship (`observeAdministrator`): `none` when it may not manage the
relation, otherwise whether the direct tuple exists. A wildcard relation is
never a direct tuple. Rust owner: `ConfigAccess::observe_actor_relationship`. -/
def observeMemberAdministrator (standing : Standing) (direct wildcard : Bool) : Option Bool :=
  observeAdministrator (observationState standing direct wildcard) "approver" "member"

theorem a_wildcard_alone_is_not_observed_as_a_direct_administrator (standing : Standing) :
    observeMemberAdministrator standing false true ≠ some true := by
  cases standing <;> native_decide

/-- What an approval does once its grant has run as the approver. -/
inductive ApprovalStep where
  | approve
  | refuse
  deriving DecidableEq, Repr

/-- A committed grant is followed by the Node-signed approval; a refused or
failed grant approves nothing. -/
def afterGrant (grantCommitted : Bool) : ApprovalStep :=
  if grantCommitted then .approve else .refuse

def approval (standing : Standing) : ApprovalStep :=
  afterGrant (grantAdmitted standing)

/-- The Node owner and a Node administrator (the Engineer holds
`administrator`) approve; `runtime_reader` and an Agent with
no Node relation are refused by ACP, whatever its tool grant. -/
theorem approval_follows_node_administration :
    approval .owner = .approve ∧ approval .administrator = .approve ∧
    approval .runtimeReader = .refuse ∧
    approval .unrelated = .refuse := by native_decide

theorem refused_grant_approves_nothing : afterGrant false = .refuse := rfl

/-- Whether native document ACP admits `standing` as a manager of the Node's
`administrator` relation (`observeAdministrator`), without mutating any
relation. -/
def administrationStandingAdmitted (standing : Standing) : Bool :=
  (observeAdministrator (standingState standing) "approver" "member").isSome

/-- What a denial or revocation does once ACP has decided whether the decider
manages the Node's `administrator` relation. Rust owner:
`gents_store::identity::decide_enrollment` (`DecisionStep::after_standing`). -/
inductive DecisionStep where
  | decide
  | refuse
  deriving DecidableEq, Repr

/-- A verified Node-administrator standing check is followed by the Node-signed
denial or revocation; a refused or failed standing check decides nothing. -/
def afterStanding (standingAdmitted : Bool) : DecisionStep :=
  if standingAdmitted then .decide else .refuse

def nonApprovalDecision (standing : Standing) : DecisionStep :=
  afterStanding (administrationStandingAdmitted standing)

/-- The Node owner and a Node administrator (such as the Engineer) may deny or
revoke; `runtime_reader` and an Agent with no Node relation are refused by ACP,
whatever its tool grant. -/
theorem non_approval_decision_follows_node_administration :
    nonApprovalDecision .owner = .decide ∧
    nonApprovalDecision .administrator = .decide ∧
    nonApprovalDecision .runtimeReader = .refuse ∧
    nonApprovalDecision .unrelated = .refuse := by native_decide

/-- Approval, denial and revocation require the exact same Node-administrator
standing. -/
theorem every_decision_requires_same_standing (standing : Standing) :
    (approval standing == .approve) = (nonApprovalDecision standing == .decide) := by
  cases standing <;> native_decide

theorem refused_standing_decides_nothing : afterStanding false = .refuse := rfl

/-! ### Who may withdraw

Removing a member's Node `administrator` relation is admitted by native
document ACP on the rule that admits adding it (`Household.mayManage`): the
Node document's owner, or a holder of a relation that manages
`administrator`. The Node document is owned by the init User
(`NodeProvisioning.nacOwner`) and the Node holds `runtime_reader` on it and no
`bypass-dac` (`GrantSets.node_runtime_does_not_read_past_dac`), so the
runtime acting as itself can neither add nor remove the relation. Node
permissions are another matter: the runtime revokes them in process as the
NAC owner, as it issued them (`NodeProvisioning.nacOwner`).

So a withdrawal the runtime finds due on its own (the enrollment
reconciliation's denial or revocation) runs `oweRevoke` or
`oweRevokeMember`: it revokes the node permissions, retires the receipt and
marks it `owed`, in the revision's transaction; the member's `administrator`
relation stays until the owner's client issues it (`settle`), or a new
enrollment of the member takes it over (`grant`). An approver deciding as
itself (the client-access decision, `withdraw_as`) runs `revoke` directly.

What protects the home in between: the member holds no node permission the
receipt alone accounted for (`owing_withdraws_every_permission`), and native
node ACP, which the runtime requires enabled (`NodeProvisioning.runtimeMayStart`),
refuses every document read, write and relationship change of an actor
without those permissions, whatever its document relations; the revision that
retires the receipt also withdraws the member's routes and replication. What
remains exposed until the withdrawal is issued: the `administrator` relation
itself. The runtime grants the member no node permission meanwhile
(`permissionGrantAdmitted`), so it turns into access again only through a
node permission granted outside the runtime: natively over HTTP by the NAC
owner, or by a peer whose node ACP grants it against the same Vera
deployment. -/

/-- The Node's standing on its own Node document. -/
def nodeStanding : Standing := .runtimeReader

/-- Native admits the removal of a member's Node `administrator` relation on
the rule that admits adding it. External premise: the pinned DefraDB DAC
relation management decides deletes and adds by the same `manages` check. -/
def withdrawAdmitted (standing : Standing) : Bool := grantAdmitted standing

theorem withdrawal_follows_node_administration :
    withdrawAdmitted .owner = true ∧ withdrawAdmitted .administrator = true ∧
    withdrawAdmitted .runtimeReader = false ∧ withdrawAdmitted .unrelated = false := by
  native_decide

/-- Observing Node `administrator` standing admits exactly the actors that may
grant or withdraw Node administration. -/
theorem standing_matches_grant_and_withdrawal (standing : Standing) :
    administrationStandingAdmitted standing = grantAdmitted standing ∧
    administrationStandingAdmitted standing = withdrawAdmitted standing := by
  cases standing <;> native_decide

/-- The Node acting as itself may neither grant nor withdraw Node
administration. -/
theorem node_alone_neither_grants_nor_withdraws_administration :
    grantAdmitted nodeStanding = false ∧ withdrawAdmitted nodeStanding = false ∧
    approval nodeStanding = .refuse := by native_decide

/-- The tuples revoking `member`'s membership removes (`revokeMember`). -/
def removedByMembership (s : State) (member : String) (a : Held) : Bool :=
  a.subject == member && s.receipts.any (accounts · member a.tuple)

/-- `revoke` run by an actor that may not remove document relations: every other
tuple the receipt alone accounted for is removed, the receipt is retired, and
when a document relation is due it is kept and the retired receipt owes its
withdrawal, in the same step. While any document relation removal is owed,
every node permission any enrollment of `r.member` accounted for is suspended
(revoked immediately) so a surviving narrower receipt's permissions cannot
activate the withdrawn excess relation before settlement removes it
(`no_effective_excess_authority_while_owed`). Settlement re-issues the
surviving live receipts' permissions once the owed relation is removed
(`settle_restores_surviving_permissions`). -/
def oweRevoke (s : State) (request : String) : State :=
  match liveReceipt s request with
  | none => s
  | some r =>
      let due := relationDue s r
      { held := s.held.filter (fun a =>
          !(!a.tuple.relation && (removedBy s r a || (due && removedByMembership s r.member a))))
        receipts := clearRestoreWhen (fun t => removedBy s r ⟨r.member, t⟩)
          ((withdraw s.receipts request).map (fun x =>
            if x.request == request && due then { x with owed := true } else x))
          r.member }

/-- `revokeMember` run by an actor that may not remove document relations: the receipts of every generation are retired, and
those that accounted for the due relation owe its withdrawal. -/
def oweRevokeMember (s : State) (member : String) : State :=
  { held := s.held.filter (fun a =>
      !(removedByMembership s member a && !a.tuple.relation))
    receipts := clearRestoreWhen (fun t => accounted s member t)
      (s.receipts.map (fun r =>
        if r.member == member then
          { r with withdrawn := true
                   owed := r.owed || (!r.withdrawn && r.tuples.any Tuple.relation) }
        else r)) member }

/-- The still-derived node permissions accounted for by `member`'s surviving
live receipts, restored when settlement clears `member`'s owed removals. -/
def survivingPermissions (s : State) (member : String) : List Tuple :=
  ((s.receipts.filter (fun r => !r.withdrawn && r.member == member)).flatMap
    (·.tuples.filter (fun t => !t.relation && derivable t))).dedup

/-- An owed withdrawal issued by `issuer`. Native refuses it from an actor that
may not manage the relation, which leaves everything as it was; otherwise
every owed unaccounted relation is removed, the owed receipts are closed, and
any surviving live receipt's suspended node permissions are re-issued. -/
def settle (issuer : Standing) (s : State) (member : String) : State :=
  if withdrawAdmitted issuer && owedFor s member then
    let remaining := s.held.filter (fun a =>
        !(a.subject == member && owes s member a.tuple && !accounted s member a.tuple))
    let restored := (survivingPermissions s member).filter
        (fun t => !remaining.contains ⟨member, t⟩)
    { held := remaining ++ restored.map (⟨member, ·⟩)
      receipts := clearOwed s.receipts member }
  else s

/-- What an owed-settlement pass does about one member's owed withdrawal,
decided from the member's receipts. -/
inductive SettlementStep where
  /-- Remove the relation as the caller, under the credential its request
  carried, then decide again from the receipts read afresh (`afterRemoval`). -/
  | issue
  /-- A live receipt accounts for the relation: the member was approved again
  by an approval that did not take the withdrawal over. Close the owed
  receipts and keep the relation. -/
  | close
  | leave
  deriving DecidableEq, Repr

/-- Decision: the owner's client issues an owed withdrawal in the
owed-settlement pass it runs whenever it connects to its home
(`Identity.OwedRegistration`), on a local home as on a Vera home; the runtime
acts as the caller under the credential its request carried and signs
nothing. Native decides whether the caller may change the relation
(`withdrawAdmitted`); the pass asks it by observing the relation as the
caller first, which only a manager of the relation may do
(`observeAdministrator`), so a refused caller leaves the withdrawal owed and
is told nothing, since it is not the caller's to settle, and an absent
relation needs no removal. After removing the
relation the pass decides again from the receipts read afresh
(`afterRemoval`). So the relation ends held exactly when a live receipt
accounts for it; the interleaving with an approval is
`tla/SettlementApproval.tla`.
Rust owner: `ClientAccessOwner::settle_withdrawals`. -/
def settlementStep (owed takenOver : Bool) : SettlementStep :=
  if takenOver then (if owed then .close else .leave) else if owed then .issue else .leave

theorem settlement_removes_only_an_owed_unaccounted_relation (owed takenOver : Bool)
    (h : settlementStep owed takenOver = .issue) : owed = true ∧ takenOver = false := by
  cases owed <;> cases takenOver <;> simp_all [settlementStep]

theorem settlement_never_removes_a_relation_a_live_receipt_accounts_for (owed : Bool) :
    settlementStep owed true ≠ .issue := by
  cases owed <;> simp [settlementStep]

/-- What the pass does once it removed the relation, from the receipts read
afresh. -/
inductive AfterRemoval where
  /-- An approval recorded the relation while the pass ran: issue it again,
  as the caller. -/
  | reissue
  /-- Close the owed receipts. -/
  | close
  deriving DecidableEq, Repr

/-- An approval that took the relation over between the pass's first read and
its removal clears the owed receipts in its own receipt write, so only
whether a live receipt accounts for the relation decides. -/
def afterRemoval (takenOver : Bool) : AfterRemoval :=
  if takenOver then .reissue else .close

/-- Whatever an approval does while the pass runs, the relation ends held
exactly when a live receipt accounts for it. -/
theorem settlement_ends_held_exactly_when_accounted (takenOver : Bool) :
    (afterRemoval takenOver = .reissue) = (takenOver = true) := by
  cases takenOver <;> simp [afterRemoval]

/-- A withdrawal run by `issuer`: directly when it may remove the relation,
owed otherwise. -/
def revokeBy (issuer : Standing) (s : State) (request : String) : State :=
  if withdrawAdmitted issuer then revoke s request else oweRevoke s request

def revokeMemberBy (issuer : Standing) (s : State) (member : String) : State :=
  if withdrawAdmitted issuer then revokeMember s member else oweRevokeMember s member

/-- Decision (owner, gents#3979): the runtime grants no node permission to a
member whose administration removal is still owed, whatever grants it (a
grant set, a direct permission, a session share, an approval), so the
`administrator` relation left behind never turns into access again. An
enrollment grant of that member is admitted: its receipt write takes the
owed removal over before it issues any tuple
(`a_reapproval_closes_the_owed_removal_first`). Rust owner: the one funnel of
the runtime's node permission changes, `ConfigAccess::change_node_relation`,
which refuses with `ConfigClientError::AdministrationRemovalPending`. -/
def permissionGrantAdmitted (owed : Bool) : Bool := !owed

/-- A deliberate grant closes only the owed removals of its own relation. -/
def clearOwedRelation (rs : List Receipt) (member : String) (t : Tuple) : List Receipt :=
  rs.map (fun r => if r.member == member && r.owed && r.tuples.contains t then
      { r with owed := false }
    else r)

/-- A grant from outside any enrollment, checked by the runtime: a node
permission is refused to a member whose administration removal is owed
(`permissionGrantAdmitted`); the Node `administrator` relation, which only a
manager of it can add, is a deliberate grant that closes the owed removal.

Decision (owner, gents#3979): someone who may manage the relation and grants
it to a member whose removal is owed means it, so a later settlement must not
undo it. No receipt accounts for such a grant, so nothing is owed its
restoration (`restorationStep`); it waits for a settlement pass in flight and
the next pass finds the removal closed, so none overtakes it
(`tla/SettlementRevocation.tla`). Rust owner:
`ConfigAccess::add_actor_relationship` on the Node `administrator` relation,
under `client_access_gate`. The tuples an enrollment issues are not deliberate
grants: its receipt write takes the owed removal over, and a removal owed after
it stays owed (`ConfigAccess::add_enrollment_relationship`). -/
def grantOther (s : State) (a : Held) : State :=
  match a.tuple with
  | .permission _ =>
      if permissionGrantAdmitted (owedFor s a.subject) then grantIndependent s a else s
  | .nodeAdministrator =>
      { grantIndependent s a with receipts := clearOwedRelation s.receipts a.subject .nodeAdministrator }
  | .agentInvoker _ => grantIndependent s a

/-! ### Expiry -/

/-- The clock an enrollment lease lapses on.

Decision (owner, gents#3979): a lapsed lease withdraws the grant exactly as a
revocation does. The provider's time is used where there is one, so the
runtime and the provider agree on when a lease ended; the node's wall clock
bounds it, so a provider that has not produced a block since the home came
back (its time stands where it stopped, `UserDelegation.idleTrailSeconds`)
cannot extend a lease. A home that was offline past a lease withdraws it on
its first enrollment sweep after it starts, not after the provider catches
up. External premise: the provider's time is in Unix seconds
(`node_provider_time`). -/
def lapseClock (provider : Option Nat) (wall : Nat) : Nat := max (provider.getD 0) wall

def lapsed (provider : Option Nat) (wall expiresAt : Nat) : Bool :=
  decide (expiresAt ≤ lapseClock provider wall)

/-- A membership lapses when every current authorization of the member has:
a renewal approved before expiry carries a later lease and keeps it. Rust
owner: `membership_lapsed`, run by the enrollment sweep under the decision
lock on a projection read under it, so a renewal and an expiry of the same
member are decided one after the other; an expiry withdrawn first leaves a
renewal approved after it a fresh enrollment, which takes the owed removal
over (`grant`). -/
def membershipLapsed (provider : Option Nat) (wall : Nat) (leases : List Nat) : Bool :=
  !leases.isEmpty && leases.all (lapsed provider wall)

theorem a_lease_never_outlives_either_clock (provider : Option Nat) (wall expiresAt : Nat)
    (live : lapsed provider wall expiresAt = false) :
    wall < expiresAt ∧ ∀ t, provider = some t → t < expiresAt := by
  simp only [lapsed, lapseClock, decide_eq_false_iff_not, Nat.not_le, Nat.max_lt] at live
  refine ⟨live.2, fun t h => ?_⟩
  simpa [h] using live.1

/-- A home back after its lease withdraws it whatever its provider's stale
time says. -/
theorem a_home_back_after_its_lease_withdraws (provider : Option Nat) (wall expiresAt : Nat)
    (past : expiresAt ≤ wall) : lapsed provider wall expiresAt = true := by
  simp only [lapsed, lapseClock, decide_eq_true_eq]
  exact Nat.le_trans past (Nat.le_max_right _ _)

theorem a_fresh_renewal_keeps_the_membership (provider : Option Nat) (wall renewal : Nat)
    (leases : List Nat) (renewed : renewal ∈ leases) (fresh : lapsed provider wall renewal = false) :
    membershipLapsed provider wall leases = false := by
  simp only [membershipLapsed, Bool.and_eq_false_iff, Bool.not_eq_false', List.all_eq_false]
  exact Or.inr ⟨renewal, renewed, by simp [fresh]⟩

/-! ### Restoration -/

/-- Some receipt owes restoration of a recorded relation for `member` after
`takeOver`: Node `administrator` or Agent `session_writer`. -/
def restorationOwed (s : State) (member : String) : Bool :=
  s.receipts.any (fun r => r.restore && r.member == member)

/-- What a settlement pass does about one member's owed restoration. -/
inductive RestorationStep where
  /-- Add the relation as the caller, then close the restoration. -/
  | restore
  /-- Close the restoration: the relation is held, a later withdrawal owes its
  removal again, which supersedes the restoration, or no live receipt accounts
  for the relation any longer. -/
  | close
  deriving DecidableEq, Repr

/-- Decision (owner, gents#3979 review): the pass observes the relation as
the caller, which only a manager of it may do, and restores it unless it is
held, its removal is owed again or no live receipt accounts for it
(`accountedFor`). Only a successful restore or such an observation closes the
restoration, so a failed restore leaves it owed for the next pass. The receipts
are the only evidence that the member should hold the relation: a restoration
that outlived the enrollment it repairs would give a revoked member its
access back. Rust owner: `settle_owed_withdrawals`. -/
def restorationStep (owed held accountedFor : Bool) : RestorationStep :=
  if owed || held || !accountedFor then .close else .restore

theorem restoration_closes_only_when_held_superseded_or_unaccounted
    (owed held accountedFor : Bool) (h : restorationStep owed held accountedFor = .close) :
    owed = true ∨ held = true ∨ accountedFor = false := by
  cases owed <;> cases held <;> cases accountedFor <;> simp_all [restorationStep]

theorem restoration_needs_a_live_receipt (owed held accountedFor : Bool)
    (h : restorationStep owed held accountedFor = .restore) : accountedFor = true := by
  cases owed <;> cases held <;> cases accountedFor <;> simp_all [restorationStep]

/-- The relations whose restoration `member` is owed. -/
def restoring (s : State) (member : String) : List Tuple :=
  ((s.receipts.filter (fun r => r.restore && r.member == member)).flatMap
    (·.tuples.filter Tuple.relation)).dedup

/-- A pass by `issuer` over `member`'s owed restoration. -/
def restoreBy (issuer : Standing) (s : State) (member : String) : State :=
  if withdrawAdmitted issuer && restorationOwed s member then
    { held := s.held ++ ((restoring s member).filter (fun t =>
        restorationStep (owes s member t) (holds s member t) (accounted s member t) == .restore)).map (⟨member, ·⟩)
      receipts := clearRestore s.receipts member }
  else s

/-- The removal of a settlement pass that was already in flight when an
approval took the owed removal over: it lands after the takeover and removes
the relation named by the in-flight pass. Only the
interleaving produces it (`tla/SettlementApproval.tla`); the traces replay it
to show the restoration repairs it. -/
def overtakingRemoval (s : State) (member : String) (t : Tuple) : State :=
  { s with held := s.held.filter (· != ⟨member, t⟩) }

/-- An admitted approval that takes an owed removal over owes the
relation's restoration in the same step. -/
theorem a_takeover_owes_restoration (s : State) (request member : String)
    (admitted : levelStep s request member derived = .admit)
    (fresh : s.receipts.any (·.request == request) = false) (owed : owedFor s member = true) :
    restorationOwed (grant s request member) member = true := by
  rw [grant, if_neg (by simp [admitted]), if_neg (by simp [fresh])]
  obtain ⟨r, mem, hr⟩ := List.any_eq_true.mp owed
  simp only [Bool.and_eq_true, beq_iff_eq] at hr
  have rels : r.tuples.all (fun t => !t.relation || (record s member derived).contains t) = true := by
    rw [List.all_eq_true]
    intro t ht
    by_cases hrel : t.relation = true
    · simp only [hrel, Bool.not_true, Bool.false_or]
      have inWant : derived.contains t = true := by
        unfold levelStep at admitted
        split at admitted
        · cases admitted
        · split at admitted
          · cases admitted
          · rename_i noSettle
            rw [← Bool.not_eq_false]
            intro absent
            apply noSettle
            refine List.any_eq_true.mpr ⟨r, mem, ?_⟩
            simp only [hr.1, hr.2, beq_self_eq_true, Bool.true_and, Bool.true_or, Bool.and_true]
            exact List.any_eq_true.mpr ⟨t, ht, by simp only [hrel, absent, Bool.not_false, Bool.and_self]⟩
      have isOwed : owes s member t = true := by
        simp only [owes, hrel, Bool.true_and]
        exact List.any_eq_true.mpr ⟨r, mem, by simp [hr.1, hr.2, ht]⟩
      simp [record, independent, isOwed, List.contains_iff_mem.mp inWant]
    · simp [Bool.eq_false_iff.mpr hrel]
  simp only [restorationOwed, List.any_cons, takeOver, List.any_map]
  refine Bool.or_eq_true_iff.mpr (Or.inr (List.any_eq_true.mpr ⟨r, mem, ?_⟩))
  simp only [Function.comp_apply, hr.1, hr.2, rels, beq_self_eq_true, Bool.and_self, if_true]

/-- A manager's pass leaves the member holding every relation a restoration
names that a live receipt accounts for and whose removal is not owed again. -/
theorem a_managers_pass_restores (s : State) (issuer : Standing) (member : String) (t : Tuple)
    (admitted : withdrawAdmitted issuer = true) (owing : restorationOwed s member = true)
    (named : t ∈ restoring s member) (notOwed : owes s member t = false)
    (live : accounted s member t = true) :
    holds (restoreBy issuer s member) member t = true := by
  unfold restoreBy
  rw [if_pos (by simp [admitted, owing])]
  simp only [holds, List.contains_iff_mem]
  by_cases h : (⟨member, t⟩ : Held) ∈ s.held
  · exact List.mem_append_left _ h
  · refine List.mem_append_right _ (List.mem_map.mpr ⟨t, List.mem_filter.mpr ⟨named, ?_⟩, rfl⟩)
    simp [h, restorationStep, notOwed, live]

/-- A receipt still names this particular relation for restoration. -/
def repairs (rs : List Receipt) (member : String) (t : Tuple) : Prop :=
  ∃ r ∈ rs, r.member = member ∧ r.restore = true ∧ t ∈ r.tuples

theorem restore_of_map {rs : List Receipt} {f : Receipt → Receipt} {member : String} {t : Tuple}
    (keeps : ∀ r ∈ rs, (f r).member = r.member ∧ (f r).tuples = r.tuples ∧
      (r.restore = true → (f r).restore = true))
    (owing : repairs rs member t) : repairs (rs.map f) member t := by
  obtain ⟨r, mem, hm, hr, ht⟩ := owing
  have ⟨m, ts, o⟩ := keeps r mem
  exact ⟨f r, List.mem_map_of_mem _ mem, m.trans hm, o hr, ts.symm ▸ ht⟩

/-- Every step that changes enrollment authority, with its actor where the
actor decides what it may change. An approval's grant and an abandoned
approval run as the approver, which ACP admits only when it manages the
relation (`approval`). An expiry runs as the Node, like the enrollment
reconciliation's revocation. -/
inductive Step where
  | grant (request member : String) (want : List Tuple := derived)
  | independent (a : Held)
  | revoke (issuer : Standing) (request : String)
  | revokeMember (issuer : Standing) (member : String)
  | expire (member : String)
  | abandon (request : String)
  | settle (issuer : Standing) (member : String)
  | restore (issuer : Standing) (member : String)
  deriving DecidableEq, Repr

def Step.apply (s : State) : Step → State
  | .grant request member want => Identity.EnrollmentGrant.grant s request member want
  | .independent a => grantOther s a
  | .revoke issuer request => revokeBy issuer s request
  | .revokeMember issuer member => revokeMemberBy issuer s member
  | .expire member => revokeMemberBy nodeStanding s member
  | .abandon request => Identity.EnrollmentGrant.abandon s request
  | .settle issuer member => Identity.EnrollmentGrant.settle issuer s member
  | .restore issuer member => restoreBy issuer s member

theorem owed_of_map {rs : List Receipt} {f : Receipt → Receipt} {member : String}
    (keeps : ∀ r ∈ rs, (f r).member = r.member ∧ (r.owed = true → (f r).owed = true))
    (owed : rs.any (fun r => r.owed && r.member == member) = true) :
    (rs.map f).any (fun r => r.owed && r.member == member) = true := by
  obtain ⟨r, mem, hr⟩ := List.any_eq_true.mp owed
  simp only [Bool.and_eq_true, beq_iff_eq] at hr
  have ⟨m, o⟩ := keeps r mem
  refine List.any_eq_true.mpr ⟨f r, List.mem_map_of_mem _ mem, ?_⟩
  simp [o hr.1, m, hr.2]

theorem owed_after_clearRestoreWhen {rs : List Receipt} {m member : String} (removes : Tuple → Bool)
    (owed : rs.any (fun r => r.owed && r.member == member) = true) :
    (clearRestoreWhen removes rs m).any (fun r => r.owed && r.member == member) = true := by
  exact owed_of_map (fun r _ => by split <;> exact ⟨rfl, id⟩) owed

theorem owed_after_withdraw {rs : List Receipt} {request member : String}
    (owed : rs.any (fun r => r.owed && r.member == member) = true) :
    (withdraw rs request).any (fun r => r.owed && r.member == member) = true :=
  owed_of_map (fun r _ => by by_cases h : r.request == request <;> simp [h]) owed

theorem owed_after_clear_of_other {rs : List Receipt} {other member : String}
    (differs : other ≠ member) (owed : rs.any (fun r => r.owed && r.member == member) = true) :
    (clearOwed rs other).any (fun r => r.owed && r.member == member) = true := by
  obtain ⟨r, mem, hr⟩ := List.any_eq_true.mp owed
  simp only [Bool.and_eq_true, beq_iff_eq] at hr
  refine List.any_eq_true.mpr ⟨if r.member == other then { r with owed := false } else r,
    List.mem_map_of_mem _ mem, ?_⟩
  have ne : ¬ member = other := fun h => differs h.symm
  simp [hr.1, hr.2, ne]

theorem owed_after_takeOver_of_other {rs : List Receipt} {other member : String}
    {recorded : List Tuple}
    (differs : other ≠ member) (owed : rs.any (fun r => r.owed && r.member == member) = true) :
    (takeOver rs other recorded).any (fun r => r.owed && r.member == member) = true := by
  obtain ⟨r, mem, hr⟩ := List.any_eq_true.mp owed
  simp only [Bool.and_eq_true, beq_iff_eq] at hr
  refine List.any_eq_true.mpr ⟨_, List.mem_map_of_mem _ mem, ?_⟩
  have ne : ¬ member = other := fun h => differs h.symm
  simp [hr.1, hr.2, ne]

theorem owed_after_clearOwedRelation_of_other {rs : List Receipt} {other member : String}
    {t : Tuple} (differs : other ≠ member)
    (owed : rs.any (fun r => r.owed && r.member == member) = true) :
    (clearOwedRelation rs other t).any (fun r => r.owed && r.member == member) = true := by
  obtain ⟨r, mem, hr⟩ := List.any_eq_true.mp owed
  simp only [Bool.and_eq_true, beq_iff_eq] at hr
  refine List.any_eq_true.mpr ⟨if r.member == other && r.owed && r.tuples.contains t then
      { r with owed := false } else r, List.mem_map_of_mem _ mem, ?_⟩
  have ne : ¬ member = other := fun h => differs h.symm
  simp [hr.1, hr.2, ne]

theorem owed_after_grant_of_other (s : State) (request other member : String) (want : List Tuple)
    (differs : other ≠ member) (owed : owedFor s member = true) :
    owedFor (grant s request other want) member = true := by
  unfold grant
  split
  · exact owed
  · split
    · split
      · split
        · exact owed
        · exact owed
      · exact owed
    · simp only [owedFor, List.any_cons]
      rw [owed_after_takeOver_of_other differs owed, Bool.or_true]

theorem owed_after_independent (s : State) (a : Held) (member : String)
    (owed : owedFor s member = true) : owedFor (grantIndependent s a) member = true := by
  unfold grantIndependent
  split
  · exact owed
  · exact owed

theorem owed_after_other_grant (s : State) (a : Held) (member : String)
    (owed : owedFor s member = true)
    (notAdministration : a.subject ≠ member ∨ a.tuple ≠ .nodeAdministrator) :
    owedFor (grantOther s a) member = true := by
  unfold grantOther
  split
  · split
    · exact owed_after_independent s a member owed
    · exact owed
  · rename_i h
    rcases notAdministration with other | notAdmin
    · exact owed_after_clearOwedRelation_of_other other owed
    · exact absurd h notAdmin
  · exact owed_after_independent s a member owed

theorem owed_after_revoke (s : State) (request member : String)
    (owed : owedFor s member = true) : owedFor (revoke s request) member = true := by
  unfold revoke
  split
  · exact owed
  · exact owed_after_clearRestoreWhen _ (owed_after_withdraw owed)

theorem owed_after_oweRevoke (s : State) (request member : String)
    (owed : owedFor s member = true) : owedFor (oweRevoke s request) member = true := by
  unfold oweRevoke
  split
  · exact owed
  · rename_i r _
    exact owed_after_clearRestoreWhen _ (owed_of_map (fun x _ => by
      by_cases h : x.request == request && relationDue s r <;> simp [h])
      (owed_after_withdraw owed))

theorem owed_after_revokeMember (s : State) (issuer : Standing) (m member : String)
    (owed : owedFor s member = true) : owedFor (revokeMemberBy issuer s m) member = true := by
  unfold revokeMemberBy
  split
  · exact owed_after_clearRestoreWhen _
      (owed_of_map (fun r _ => by by_cases h : r.member == m <;> simp [h]) owed)
  · exact owed_after_clearRestoreWhen _ (owed_of_map (fun r _ => by
      by_cases h : r.member == m
      · simp_all
      · simp [h]) owed)

/-- An owed withdrawal is never dropped: it stays owed until a manager of the
relation issues it or a new enrollment of the member takes it over. -/
theorem owed_withdrawal_is_never_dropped (s : State) (member : String) (step : Step)
    (owed : owedFor s member = true) (gone : owedFor (step.apply s) member = false) :
    (∃ issuer, step = .settle issuer member ∧ withdrawAdmitted issuer = true) ∨
      (∃ request want, step = .grant request member want) ∨
      step = .independent ⟨member, .nodeAdministrator⟩ := by
  cases step with
  | grant request m want =>
      by_cases hm : m = member
      · exact Or.inr (Or.inl ⟨request, want, by rw [hm]⟩)
      · rw [Step.apply, owed_after_grant_of_other s request m member want hm owed] at gone
        exact absurd gone (by decide)
  | independent a =>
      by_cases deliberate : a.subject = member ∧ a.tuple = .nodeAdministrator
      · obtain ⟨subject, tuple⟩ := deliberate
        right; right
        cases a; simp_all
      · have : a.subject ≠ member ∨ a.tuple ≠ .nodeAdministrator := by
          by_cases h : a.subject = member
          · exact Or.inr fun t => deliberate ⟨h, t⟩
          · exact Or.inl h
        rw [Step.apply, owed_after_other_grant s a member owed this] at gone
        exact absurd gone (by decide)
  | expire m =>
      rw [Step.apply, owed_after_revokeMember s nodeStanding m member owed] at gone
      exact absurd gone (by decide)
  | revoke issuer request =>
      have : owedFor (Step.apply s (.revoke issuer request)) member = true := by
        simp only [Step.apply, revokeBy]
        split
        · exact owed_after_revoke s request member owed
        · exact owed_after_oweRevoke s request member owed
      rw [this] at gone
      exact absurd gone (by decide)
  | revokeMember issuer m =>
      rw [Step.apply, owed_after_revokeMember s issuer m member owed] at gone
      exact absurd gone (by decide)
  | abandon request =>
      have : owedFor (abandon s request) member = true := by
        simp only [owedFor, abandon_keeps_receipts]; exact owed
      rw [Step.apply, this] at gone
      exact absurd gone (by decide)
  | restore issuer m =>
      have : owedFor (restoreBy issuer s m) member = true := by
        unfold restoreBy
        split
        · exact owed_of_map (fun r _ => by by_cases h : r.member == m <;> simp [h]) owed
        · exact owed
      rw [Step.apply, this] at gone
      exact absurd gone (by decide)
  | settle issuer m =>
      by_cases admitted : withdrawAdmitted issuer = true
      · by_cases hm : m = member
        · exact Or.inl ⟨issuer, by rw [hm], admitted⟩
        · have : owedFor (settle issuer s m) member = true := by
            unfold settle
            split
            · exact owed_after_clear_of_other hm owed
            · exact owed
          rw [Step.apply, this] at gone
          exact absurd gone (by decide)
      · have : settle issuer s m = s := by
          simp [settle, Bool.eq_false_iff.mpr admitted]
        rw [Step.apply, this, owed] at gone
        exact absurd gone (by decide)

/-- No step the Node takes as itself removes a member's Node `administrator`
relation: its denials and revocations owe the withdrawal, and its settlement
is refused. With `node_alone_neither_grants_nor_withdraws_administration`, no
path lets the Node grant or remove Node administration by itself. -/
theorem node_withdrawal_keeps_administration (s : State) (member : String) (step : Step)
    (byNode : (∃ request, step = .revoke nodeStanding request) ∨
      (∃ m, step = .revokeMember nodeStanding m) ∨ (∃ m, step = .expire m) ∨
      (∃ m, step = .settle nodeStanding m))
    (holding : holds s member .nodeAdministrator = true) :
    holds (step.apply s) member .nodeAdministrator = true := by
  have refused : withdrawAdmitted nodeStanding = false := by native_decide
  simp only [holds, List.contains_iff_mem] at holding ⊢
  rcases byNode with ⟨request, rfl⟩ | ⟨m, rfl⟩ | ⟨m, rfl⟩ | ⟨m, rfl⟩
  · simp only [Step.apply, revokeBy, refused, Bool.false_eq_true, if_false]
    unfold oweRevoke
    split
    · exact holding
    · exact List.mem_filter.mpr ⟨holding, by simp [Tuple.relation]⟩
  · simp only [Step.apply, revokeMemberBy, refused, Bool.false_eq_true, if_false]
    exact List.mem_filter.mpr ⟨holding, by simp [Tuple.relation]⟩
  · simp only [Step.apply, revokeMemberBy, refused, Bool.false_eq_true, if_false]
    exact List.mem_filter.mpr ⟨holding, by simp [Tuple.relation]⟩
  · simp only [Step.apply, settle, refused, Bool.false_and, Bool.false_eq_true, if_false]
    exact holding

/-- When the Node finds a member's administration withdrawal due, the same
step retires the receipt and owes the withdrawal: no state has one without
the other. -/
theorem owing_retires_and_owes_together (s : State) (request : String) (r : Receipt)
    (live : liveReceipt s request = some r) (due : relationDue s r = true)
    (holding : holds s r.member .nodeAdministrator = true) :
    liveReceipt (oweRevoke s request) request = none ∧ owedFor (oweRevoke s request) r.member = true ∧
      holds (oweRevoke s request) r.member .nodeAdministrator = true := by
  have ⟨mem, req, _⟩ := liveReceipt_spec live
  have unfolded : oweRevoke s request =
      { held := s.held.filter (fun a =>
          !(!a.tuple.relation && (removedBy s r a || (relationDue s r && removedByMembership s r.member a))))
        receipts := clearRestoreWhen (fun t => removedBy s r ⟨r.member, t⟩)
          ((withdraw s.receipts request).map (fun x =>
            if x.request == request && relationDue s r then { x with owed := true } else x))
          r.member } := by
    unfold oweRevoke; rw [live]
  rw [unfolded]
  refine ⟨?_, ?_, ?_⟩
  · refine no_live_after_clearRestoreWhen _ _ request r.member ?_
    rw [List.find?_eq_none]
    intro x hx
    simp only [List.mem_map] at hx
    obtain ⟨y, hy, rfl⟩ := hx
    simp only [withdraw, List.mem_map] at hy
    obtain ⟨z, _, rfl⟩ := hy
    by_cases hz : z.request == request
    · by_cases hd : relationDue s r <;> simp [hz, hd]
    · simp [hz]
  · refine owed_after_clearRestoreWhen _ ?_
    refine List.any_eq_true.mpr ⟨{ r with withdrawn := true, owed := true }, ?_, by simp⟩
    simp only [List.mem_map, withdraw]
    refine ⟨{ r with withdrawn := true }, ⟨r, mem, by simp [req]⟩, by simp [req, due]⟩
  · simp only [holds, List.contains_iff_mem] at holding ⊢
    exact List.mem_filter.mpr ⟨holding, by simp [Tuple.relation]⟩

/-- While a member owes removal of a withdrawn document relation, `oweRevoke`
leaves it holding no node permission any enrollment accounted for, preventing a
surviving narrower receipt's permissions from activating the excess relation
before settlement removes it. -/
theorem no_effective_excess_authority_while_owed (s : State) (request p : String)
    (r : Receipt) (live : liveReceipt s request = some r) (due : relationDue s r = true)
    (acc : accounted s r.member (.permission p) = true) :
    holds (oweRevoke s request) r.member (.permission p) = false := by
  simp only [oweRevoke, live, holds, due, removedByMembership, Tuple.relation, Bool.not_false,
    Bool.true_and, Bool.eq_false_iff, List.contains_iff_mem, List.mem_filter]
  intro hc
  simp only [accounted] at acc
  simp [acc] at hc

/-- Once settlement removes `member`'s owed relations and closes the owed
receipts, every still-derived node permission accounted for by a surviving live
receipt is held again. -/
theorem settle_restores_surviving_permissions (s : State) (issuer : Standing) (member p : String)
    (admitted : withdrawAdmitted issuer = true) (owed : owedFor s member = true)
    (deriv : derivable (.permission p) = true)
    (acc : accounted s member (.permission p) = true) :
    holds (settle issuer s member) member (.permission p) = true := by
  unfold settle
  rw [if_pos (by simp [admitted, owed])]
  set remaining := s.held.filter (fun a =>
      !(a.subject == member && owes s member a.tuple && !accounted s member a.tuple))
  simp only [holds, List.contains_iff_mem, List.mem_append, List.mem_map]
  by_cases h : (⟨member, .permission p⟩ : Held) ∈ remaining
  · exact Or.inl h
  · refine Or.inr ⟨.permission p, List.mem_filter.mpr ⟨?_, by simp [h]⟩, rfl⟩
    obtain ⟨r, mem, hr⟩ := List.any_eq_true.mp acc
    simp only [accounts, Bool.and_eq_true, Bool.not_eq_true', beq_iff_eq] at hr
    rw [survivingPermissions, List.mem_dedup, List.mem_flatMap]
    refine ⟨r, List.mem_filter.mpr ⟨mem, by simp [hr.1.1, hr.1.2]⟩, ?_⟩
    exact List.mem_filter.mpr ⟨List.contains_iff_mem.mp hr.2, by simp [Tuple.relation, deriv]⟩

/-- Owing the withdrawal still withdraws, at once, every node permission the
receipt alone accounted for: what native node ACP gates the member on. -/
theorem owing_withdraws_every_permission (s : State) (request : String) (r : Receipt)
    (live : liveReceipt s request = some r) (p : String)
    (recorded : r.tuples.contains (.permission p) = true)
    (alone : (withdraw s.receipts r.request).any (accounts · r.member (.permission p)) = false) :
    holds (oweRevoke s request) r.member (.permission p) = false := by
  simp only [oweRevoke, live, holds, removedBy]
  rw [Bool.eq_false_iff]
  intro hc
  simp only [List.contains_iff_mem, List.mem_filter] at hc recorded
  have hr := hc.2
  simp [recorded, alone, Tuple.relation] at hr

/-- A membership revocation the Node finds due owes the withdrawal of the
member's administration on its retired receipts and withdraws every node
permission at once. -/
theorem owing_a_membership_keeps_only_administration :
    let s := oweRevokeMember (grant (grant fresh "first" "member") "renewal" "member") "member"
    heldOf s "member" = ["node-administrator"] ∧ owedFor s "member" = true ∧
      heldOf (settle .owner s "member") "member" = [] ∧
      heldOf (settle .runtimeReader s "member") "member" = ["node-administrator"] := by
  native_decide

/-- A member re-approved while its withdrawal is owed is administrator by the
new enrollment, and revoking that one withdraws the relation. -/
theorem reapproval_takes_the_owed_withdrawal_over :
    let s := grant (oweRevoke (grant fresh "a" "member") "a") "b" "member"
    owedFor s "member" = false ∧ accounted s "member" .nodeAdministrator = true ∧
      heldOf (revoke s "b") "member" = [] := by
  native_decide


/-- A member whose administration removal is owed gains no node permission
from any grant outside an enrollment. -/
theorem an_owed_member_gains_no_node_permission (s : State) (member p : String)
    (owed : owedFor s member = true) :
    grantOther s ⟨member, .permission p⟩ = s := by
  simp [grantOther, permissionGrantAdmitted, owed]

/-- An admitted fresh enrollment grant of the member writes its receipt and
closes the owed removal in one step, before it issues any tuple, so the
permission rule admits its tuples. -/
theorem a_reapproval_closes_the_owed_removal_first (s : State) (request member : String)
    (admitted : levelStep s request member derived = .admit)
    (fresh : s.receipts.any (·.request == request) = false) :
    owedFor (grant s request member) member = false := by
  rw [grant, if_neg (by simp [admitted]), if_neg (by simp [fresh])]
  simp only [owedFor, List.any_cons, takeOver, List.any_map, Bool.false_and, Bool.false_or]
  rw [List.any_eq_false]
  intro r mem
  by_cases hm : (r.member == member) = true
  · by_cases ho : r.owed = true
    · have rels : r.tuples.all (fun t => !t.relation || (record s member derived).contains t) = true := by
        rw [List.all_eq_true]
        intro t ht
        by_cases hrel : t.relation = true
        · simp only [hrel, Bool.not_true, Bool.false_or]
          have inWant : derived.contains t = true := by
            unfold levelStep at admitted
            split at admitted
            · cases admitted
            · split at admitted
              · cases admitted
              · rename_i noSettle
                rw [← Bool.not_eq_false]
                intro absent
                apply noSettle
                refine List.any_eq_true.mpr ⟨r, mem, ?_⟩
                simp only [hm, ho, Bool.true_and, Bool.true_or, Bool.and_true]
                exact List.any_eq_true.mpr ⟨t, ht, by simp only [hrel, absent, Bool.not_false, Bool.and_self]⟩
          have isOwed : owes s member t = true := by
            simp only [owes, hrel, Bool.true_and]
            exact List.any_eq_true.mpr ⟨r, mem, by simp [hm, ho, ht]⟩
          simp [record, independent, isOwed, List.contains_iff_mem.mp inWant]
        · simp [Bool.eq_false_iff.mpr hrel]
      simp only [Function.comp_apply, hm, ho, rels, Bool.and_self, if_true, Bool.false_and]
      exact Bool.false_ne_true
    · have hof : r.owed = false := Bool.eq_false_iff.mpr ho
      simp [hm, hof]
  · have hne : r.member ≠ member := fun h => hm (beq_iff_eq.mpr h)
    simp [hne]

/-- A deliberate grant of the relation by a manager closes the owed removal,
so a later settlement keeps the relation. -/
theorem a_deliberate_grant_closes_the_owed_removal (s : State) (member : String) :
    owes (grantOther s ⟨member, .nodeAdministrator⟩) member .nodeAdministrator = false ∧
      holds (settle .owner (grantOther s ⟨member, .nodeAdministrator⟩) member) member
        .nodeAdministrator = true := by
  have closed : owes (grantOther s ⟨member, .nodeAdministrator⟩) member .nodeAdministrator =
      false := by
    simp only [grantOther, owes, clearOwedRelation, List.any_map, Tuple.relation, Bool.true_and]
    rw [List.any_eq_false]
    intro r _
    by_cases h : r.member == member <;> by_cases o : r.owed <;>
      by_cases c : r.tuples.contains .nodeAdministrator <;> simp_all
  have held : holds (grantOther s ⟨member, .nodeAdministrator⟩) member .nodeAdministrator =
      true := by
    simp only [holds, grantOther, grantIndependent]
    split
    · assumption
    · simp
  refine ⟨closed, ?_⟩
  unfold settle
  split
  · simp only [holds, List.contains_iff_mem] at held ⊢
    exact List.mem_append_left _ (List.mem_filter.mpr ⟨held, by simp [closed]⟩)
  · exact held

/-- An expired member holds no node permission its grants alone accounted
for, from the moment of the expiry. -/
theorem expiry_withdraws_every_permission (s : State) (member p : String)
    (accountedFor : accounted s member (.permission p) = true) :
    holds (Step.apply s (.expire member)) member (.permission p) = false := by
  have refused : withdrawAdmitted nodeStanding = false := by native_decide
  simp only [Step.apply, revokeMemberBy, refused, Bool.false_eq_true, if_false, holds,
    oweRevokeMember, removedByMembership]
  rw [Bool.eq_false_iff]
  intro h
  simp only [accounted] at accountedFor
  simp [List.contains_iff_mem, List.mem_filter, accountedFor, Tuple.relation] at h

/-- An expiry owes the administration removal like a revocation; a renewal
approved after it is a fresh enrollment and takes the removal over. -/
theorem expiry_owes_administration_and_a_later_renewal_takes_it_over :
    let s := Step.apply (grant fresh "first" "member") (.expire "member")
    heldOf s "member" = ["node-administrator"] ∧ owedFor s "member" = true ∧
      owedFor (grant s "renewal" "member") "member" = false ∧
      heldOf (grant s "renewal" "member") "member" = derived.map Tuple.name := by
  native_decide


theorem restore_after_clearRestoreWhen {rs : List Receipt} {m member : String}
    {t : Tuple} {removes : Tuple → Bool} (rel : t.relation = true)
    (survives : m = member → removes t = false) (owing : repairs rs member t) :
    repairs (clearRestoreWhen removes rs m) member t := by
  obtain ⟨r, mem, hm, hr, ht⟩ := owing
  refine ⟨_, List.mem_map_of_mem _ mem, ?_⟩
  split
  · rename_i hc
    simp only [Bool.and_eq_true, List.all_eq_true, Bool.or_eq_true, Bool.not_eq_true',
      beq_iff_eq] at hc
    exact absurd ((hc.2 t ht).resolve_left (by simp [rel])) (by simp [survives (hc.1.1.symm.trans hm)])
  · exact ⟨hm, hr, ht⟩

/-- A withdrawn receipt never accounts again, whatever else a write changes. -/
theorem unaccounted_of_map {rs : List Receipt} {f : Receipt → Receipt} {member : String}
    {t : Tuple}
    (keeps : ∀ r, (f r).member = r.member ∧ (f r).tuples = r.tuples ∧
      (r.withdrawn = true → (f r).withdrawn = true))
    (retired : rs.any (accounts · member t) = false) :
    (rs.map f).any (accounts · member t) = false := by
  rw [List.any_eq_false] at retired ⊢
  intro x hx
  obtain ⟨r, mem, rfl⟩ := List.mem_map.mp hx
  have ⟨m, ts, w⟩ := keeps r
  have h := retired r mem
  cases hw : r.withdrawn
  · simp only [accounts, hw, m, ts, Bool.not_false, Bool.true_and, Bool.and_eq_true] at h ⊢
    exact fun c => h ⟨c.1.2, c.2⟩
  · simp [accounts, w hw]

theorem membership_revocation_leaves_the_relation_unaccounted (s : State) (issuer : Standing)
    (member : String) (t : Tuple) :
    accounted (revokeMemberBy issuer s member) member t = false := by
  unfold revokeMemberBy
  split
  · exact revokeMember_leaves_no_live_receipt s member t
  · simp only [oweRevokeMember, accounted, any_accounts_clearRestoreWhen, List.any_map]
    rw [List.any_eq_false]
    intro r _
    by_cases h : r.member = member <;> simp [Function.comp, accounts, h]

theorem restoration_after_membership_revocation (s : State) (issuer : Standing)
    (m member : String) (t : Tuple) (rel : t.relation = true) (owing : repairs s.receipts member t)
    (still : accounted (revokeMemberBy issuer s m) member t = true) :
    repairs (revokeMemberBy issuer s m).receipts member t := by
  have other : m ≠ member := by
    intro hm
    subst hm
    rw [membership_revocation_leaves_the_relation_unaccounted] at still
    cases still
  unfold revokeMemberBy
  split
  · exact restore_after_clearRestoreWhen rel (fun h => absurd h other)
      (restore_of_map (fun r _ => by by_cases h : r.member == m <;> simp [h]) owing)
  · exact restore_after_clearRestoreWhen rel (fun h => absurd h other)
      (restore_of_map (fun r _ => by by_cases h : r.member == m <;> simp [h]) owing)

theorem restoration_after_revocation (s : State) (issuer : Standing) (request member : String)
    (t : Tuple) (rel : t.relation = true) (owing : repairs s.receipts member t)
    (still : accounted (revokeBy issuer s request) member t = true) :
    repairs (revokeBy issuer s request).receipts member t := by
  cases live : liveReceipt s request with
  | none =>
      unfold revokeBy
      split
      · simpa [revoke, live] using owing
      · simpa [oweRevoke, live] using owing
  | some r =>
      have retired : repairs (withdraw s.receipts request) member t :=
        restore_of_map (fun x _ => by by_cases h : x.request == request <;> simp [h]) owing
      have survives : r.member = member → removedBy s r ⟨r.member, t⟩ = false := by
        intro hm
        have req := (liveReceipt_spec live).2.1
        have kept : (withdraw s.receipts request).any (accounts · member t) = true := by
          by_contra gone
          have no := Bool.eq_false_iff.mpr (fun h => gone h)
          unfold revokeBy at still
          split at still
          · simp only [revoke, live, accounted, any_accounts_clearRestoreWhen, no] at still
            cases still
          · simp only [oweRevoke, live, accounted, any_accounts_clearRestoreWhen] at still
            rw [unaccounted_of_map (fun x => by
              by_cases h : x.request == request && relationDue s r <;> simp [h]) no] at still
            cases still
        simp [removedBy, req, hm, kept]
      unfold revokeBy
      split
      · simp only [revoke, live]
        exact restore_after_clearRestoreWhen rel survives retired
      · simp only [oweRevoke, live]
        exact restore_after_clearRestoreWhen rel survives (restore_of_map (fun x _ => by
          by_cases h : x.request == request && relationDue s r <;> simp [h]) retired)

/-- A repair for a specific relation stays owed while that same relation is
accounted for, unless an admitted manager runs the restoration pass. -/
theorem restoration_is_never_dropped (s : State) (member : String) (t : Tuple) (step : Step)
    (rel : t.relation = true) (owing : repairs s.receipts member t)
    (still : accounted (step.apply s) member t = true) :
    repairs (step.apply s).receipts member t ∨
      ∃ issuer, step = .restore issuer member ∧ withdrawAdmitted issuer = true := by
  by_cases exception : ∃ issuer, step = .restore issuer member ∧ withdrawAdmitted issuer = true
  · exact Or.inr exception
  left
  cases step with
  | grant request m want =>
      simp only [Step.apply, grant]
      split
      · exact owing
      · split
        · split
          · split
            · exact owing
            · exact owing
          · exact owing
        · obtain ⟨r, mem, hr⟩ := restore_of_map
            (f := fun x => if x.member == m && x.owed &&
                x.tuples.all (fun u => !u.relation || (record s m want).contains u)
              then { x with owed := false, restore := true } else x)
            (fun x _ => by dsimp only; split <;> simp_all) owing
          exact ⟨r, List.mem_cons_of_mem _ mem, hr⟩
  | independent a =>
      simp only [Step.apply, grantOther]
      split
      · split
        · simp only [grantIndependent]; split <;> exact owing
        · exact owing
      · exact restore_of_map (fun r _ => by split <;> simp) owing
      · simp only [grantIndependent]; split <;> exact owing
  | revoke issuer request =>
      exact restoration_after_revocation s issuer request member t rel owing still
  | revokeMember issuer m =>
      exact restoration_after_membership_revocation s issuer m member t rel owing still
  | expire m =>
      exact restoration_after_membership_revocation s nodeStanding m member t rel owing still
  | abandon request =>
      simp only [Step.apply, abandon_keeps_receipts]; exact owing
  | settle issuer m =>
      simp only [Step.apply, settle]
      split
      · exact restore_of_map (fun r _ => by by_cases h : r.member == m <;> simp [h]) owing
      · exact owing
  | restore issuer m =>
      simp only [Step.apply, restoreBy]
      split
      · rename_i hif
        have admitted : withdrawAdmitted issuer = true := by
          simp only [Bool.and_eq_true] at hif; exact hif.1
        have other : m ≠ member := fun h => exception ⟨issuer, by rw [h], admitted⟩
        obtain ⟨r, mem, hm, hr, ht⟩ := owing
        refine ⟨_, List.mem_map_of_mem _ mem, ?_⟩
        simp [hm, hr, ht, Ne.symm other]
      · exact owing

/-- A member ends one level before another level narrows it, and an operator
approval may widen a participant. -/
theorem levels_change_only_by_widening_or_ending :
    let participant := (Level.participant ["a"]).tuples
    let wider := (Level.participant ["a", "b"]).tuples
    let independent := grantIndependent fresh ⟨"member", .agentInvoker "a"⟩
    levelStep (grant fresh "1" "member") "2" "member" participant = .revokeFirst ∧
    levelStep (grant fresh "1" "member" participant) "2" "member" derived = .admit ∧
    levelStep (grant fresh "1" "member" participant) "1" "member" derived = .differs ∧
    levelStep (grant fresh "1" "member" participant) "1" "member" wider = .differs ∧
    levelStep (grant independent "1" "member" participant) "1" "member" participant = .admit ∧
    levelStep (grant fresh "1" "member" participant) "2" "member" wider = .admit ∧
    levelStep (grant fresh "1" "member" wider) "2" "member" participant = .revokeFirst ∧
    levelStep (oweRevokeMember (grant fresh "1" "member") "member") "2" "member" participant =
      .settleFirst ∧
    levelStep (revokeMember (grant fresh "1" "member") "member") "2" "member" participant =
      .admit := by native_decide

/-- A peer is widened to a participant or an operator by a later approval, and
neither is narrowed to a peer while its enrollment is live. -/
theorem a_peer_widens_and_is_never_narrowed_to :
    let peer := Level.peer.tuples
    let participant := (Level.participant ["a"]).tuples
    levelStep (grant fresh "1" "member" peer) "1" "member" peer = .admit ∧
    levelStep (grant fresh "1" "member" peer) "2" "member" participant = .admit ∧
    levelStep (grant fresh "1" "member" peer) "2" "member" derived = .admit ∧
    levelStep (grant fresh "1" "member" peer) "1" "member" participant = .differs ∧
    levelStep (grant fresh "1" "member" participant) "2" "member" peer = .revokeFirst ∧
    levelStep (grant fresh "1" "member") "2" "member" peer = .revokeFirst ∧
    levelStep (oweRevokeMember (grant fresh "1" "member") "member") "2" "member" peer =
      .settleFirst ∧
    levelStep (revokeMember (grant fresh "1" "member") "member") "2" "member" peer =
      .admit := by native_decide

/-- No approval narrows a member to a peer: while any live receipt of the member
records a tuple some level derives, a peer approval is not admitted, whatever
request it names. -/
theorem never_narrowed_to_peer (s : State) (request member : String) (r : Receipt)
    (mem : r ∈ s.receipts) (own : r.member = member) (live : r.withdrawn = false)
    (t : Tuple) (recorded : t ∈ r.tuples) (derives : derivable t = true) :
    levelStep s request member Level.peer.tuples ≠ .admit := by
  subst own
  have notCovered : covers Level.peer.tuples t = false := by
    cases t <;> simp [covers, Level.tuples]
  have exceeds : s.receipts.any
      (fun x => x.member == r.member && x.exceeds (covers Level.peer.tuples)) = true := by
    refine List.any_eq_true.mpr ⟨r, mem, ?_⟩
    simp only [Receipt.exceeds, live, beq_self_eq_true, Bool.not_false, Bool.true_and]
    exact List.any_eq_true.mpr ⟨t, recorded, by simp [derives, notCovered]⟩
  unfold levelStep
  repeat' split
  all_goals first | exact absurd exceeds (by assumption) | simp

/-! ### A withdrawn relation stays withdrawn -/

/-- `member` has no claim on `t`: no live receipt accounts for it, and the
member holds it only as a relation whose removal is owed. -/
def Withdrawn (s : State) (member : String) (t : Tuple) : Prop :=
  accounted s member t = false ∧
    (holds s member t = true → owes s member t = true)

/-- A step that gives a member authority it is not accounted for: an approval,
or a grant from outside any enrollment. -/
def Step.givesAuthority : Step → Bool
  | .grant .. | .independent .. => true
  | _ => false

theorem holds_of_filter {s : State} {p : Held → Bool} {rs : List Receipt} {member : String}
    {t : Tuple} (h : holds { held := s.held.filter p, receipts := rs } member t = true) :
    holds s member t = true := by
  simp only [holds, List.contains_iff_mem, List.mem_filter] at h ⊢
  exact h.1

theorem owes_after_map {s : State} {member : String} {t : Tuple}
    {rs : List Receipt} {held : List Held}
    (keeps : ∀ r ∈ s.receipts, r.owed = true → r.member = member → ∃ x ∈ rs,
      x.owed = true ∧ x.member = r.member ∧ x.tuples = r.tuples)
    (owing : owes s member t = true) : owes ⟨held, rs⟩ member t = true := by
  obtain ⟨rel, h⟩ := Bool.and_eq_true_iff.mp owing
  obtain ⟨r, mem, hr⟩ := List.any_eq_true.mp h
  simp only [Bool.and_eq_true, beq_iff_eq, List.contains_iff_mem] at hr
  obtain ⟨x, hx, ox, mx, tx⟩ := keeps r mem hr.1.1 hr.1.2
  exact Bool.and_eq_true_iff.mpr ⟨rel, List.any_eq_true.mpr ⟨x, hx, by simp [ox, mx, tx, hr.1.2, hr.2]⟩⟩

theorem owes_after_clearRestoreWhen {s : State} {member : String} {t : Tuple}
    {rs : List Receipt} {held : List Held} {removes : Tuple → Bool} {m : String}
    (keeps : ∀ r ∈ s.receipts, r.owed = true → r.member = member → ∃ x ∈ rs,
      x.owed = true ∧ x.member = r.member ∧ x.tuples = r.tuples)
    (owing : owes s member t = true) : owes ⟨held, clearRestoreWhen removes rs m⟩ member t = true := by
  apply owes_after_map _ owing
  intro r mem o hm
  obtain ⟨x, hx, ox, mx, tx⟩ := keeps r mem o hm
  refine ⟨_, List.mem_map_of_mem _ hx, ?_⟩
  split <;> exact ⟨ox, mx, tx⟩

theorem withdrawn_after_revocation (s : State) (issuer : Standing) (request member : String)
    (t : Tuple) (h : Withdrawn s member t) : Withdrawn (revokeBy issuer s request) member t := by
  have retired : (withdraw s.receipts request).any (accounts · member t) = false :=
    unaccounted_of_map (fun r => by by_cases h : r.request == request <;> simp [h]) h.1
  unfold revokeBy
  split
  · refine ⟨?_, fun holding => ?_⟩
    · unfold revoke
      split
      · exact h.1
      · simp only [accounted, any_accounts_clearRestoreWhen]; exact retired
    · have before : holds s member t = true := by
        revert holding
        unfold revoke
        split
        · exact id
        · exact holds_of_filter
      unfold revoke
      split
      · exact h.2 before
      · apply owes_after_clearRestoreWhen _ (h.2 before)
        intro r mem o _
        refine ⟨_, List.mem_map_of_mem _ mem, ?_⟩
        split <;> exact ⟨o, rfl, rfl⟩
  · refine ⟨?_, fun holding => ?_⟩
    · unfold oweRevoke
      split
      · exact h.1
      · rename_i r _
        simp only [accounted, any_accounts_clearRestoreWhen]
        exact unaccounted_of_map (fun x => by
          by_cases h : x.request == request && relationDue s r <;> simp [h]) retired
    · have before : holds s member t = true := by
        revert holding
        unfold oweRevoke
        split
        · exact id
        · exact holds_of_filter
      unfold oweRevoke
      split
      · exact h.2 before
      · apply owes_after_clearRestoreWhen _ (h.2 before)
        intro r mem o _
        refine ⟨_, List.mem_map_of_mem _ (List.mem_map_of_mem _ mem), ?_⟩
        split <;> split <;> simp [o]

theorem withdrawn_after_membership_revocation (s : State) (issuer : Standing)
    (m member : String) (t : Tuple) (h : Withdrawn s member t) :
    Withdrawn (revokeMemberBy issuer s m) member t := by
  refine ⟨?_, fun holding => ?_⟩
  · unfold revokeMemberBy
    split
    · simp only [revokeMember, accounted, any_accounts_clearRestoreWhen]
      exact unaccounted_of_map (fun r => by by_cases h : r.member == m <;> simp [h]) h.1
    · simp only [oweRevokeMember, accounted, any_accounts_clearRestoreWhen]
      exact unaccounted_of_map (fun r => by by_cases h : r.member == m <;> simp [h]) h.1
  · have before : holds s member t = true := by
      revert holding
      unfold revokeMemberBy
      split
      · exact holds_of_filter
      · exact holds_of_filter
    unfold revokeMemberBy
    split
    · apply owes_after_clearRestoreWhen _ (h.2 before)
      intro r mem o _
      refine ⟨_, List.mem_map_of_mem _ mem, ?_⟩
      split <;> exact ⟨o, rfl, rfl⟩
    · apply owes_after_clearRestoreWhen _ (h.2 before)
      intro r mem o _
      refine ⟨_, List.mem_map_of_mem _ mem, ?_⟩
      split <;> simp [o]

theorem withdrawn_after_settlement (s : State) (issuer : Standing) (m member : String)
    (t : Tuple) (h : Withdrawn s member t) : Withdrawn (settle issuer s m) member t := by
  unfold settle
  split
  · refine ⟨?_, fun holding => ?_⟩
    · exact unaccounted_of_map (fun r => by by_cases h : r.member == m <;> simp [h]) h.1
    · have inRem : (⟨member, t⟩ : Held) ∈ s.held.filter (fun a =>
          !(a.subject == m && owes s m a.tuple && !accounted s m a.tuple)) := by
        simp only [holds, List.contains_iff_mem, List.mem_append, List.mem_map] at holding
        refine holding.resolve_right fun ⟨u, hu, he⟩ => ?_
        simp only [Held.mk.injEq] at he
        rcases he with ⟨rfl, rfl⟩
        have hsurv := (List.mem_filter.mp hu).1
        rw [survivingPermissions, List.mem_dedup, List.mem_flatMap] at hsurv
        obtain ⟨r, hr, ht⟩ := hsurv
        simp only [List.mem_filter, Bool.and_eq_true, Bool.not_eq_true', beq_iff_eq] at hr ht
        have acc : accounted s r.member u = true :=
          List.any_eq_true.mpr ⟨r, hr.1, by simp [accounts, hr.2.1, ht.1]⟩
        rw [hr.2.2, h.1] at acc
        cases acc
      have before := h.2 (List.contains_iff_mem.mpr (List.mem_filter.mp inRem).1)
      by_cases hm : m = member
      · subst hm
        simp [List.mem_filter, before, h.1] at inRem
      · apply owes_after_map _ before
        intro r mem o rm
        exact ⟨_, List.mem_map_of_mem _ mem, by simp [o, rm, Ne.symm hm]⟩
  · exact h

theorem withdrawn_after_restoration (s : State) (issuer : Standing) (m member : String)
    (t : Tuple) (h : Withdrawn s member t) : Withdrawn (restoreBy issuer s m) member t := by
  unfold restoreBy
  split
  · refine ⟨?_, fun holding => ?_⟩
    · exact unaccounted_of_map (fun r => by by_cases h : r.member == m <;> simp [h]) h.1
    · have before : holds s member t = true := by
        simp only [holds, List.contains_iff_mem, List.mem_append, List.mem_map] at holding ⊢
        refine holding.resolve_right fun ⟨u, hu, he⟩ => ?_
        have live := restoration_needs_a_live_receipt _ _ _ (beq_iff_eq.mp (List.mem_filter.mp hu).2)
        cases he
        rw [h.1] at live
        exact absurd live (by decide)
      apply owes_after_map _ (h.2 before)
      intro r mem o _
      refine ⟨_, List.mem_map_of_mem _ mem, ?_⟩
      split <;> exact ⟨o, rfl, rfl⟩
  · exact h

/-- Without a step that gives authority, a withdrawn tuple stays withdrawn:
no order of revocations, expiries, abandoned approvals, settlements and
restorations, by whoever runs them, gives a member a tuple no live receipt
accounts for. -/
theorem withdrawn_stays_withdrawn (s : State) (member : String) (t : Tuple) (steps : List Step)
    (quiet : ∀ step ∈ steps, step.givesAuthority = false) (h : Withdrawn s member t) :
    Withdrawn (steps.foldl Step.apply s) member t := by
  induction steps generalizing s with
  | nil => exact h
  | cons step rest ih =>
      refine ih (step.apply s) (fun x hx => quiet x (List.mem_cons_of_mem _ hx)) ?_
      have here := quiet step (List.mem_cons_self _ _)
      cases step with
      | grant => simp [Step.givesAuthority] at here
      | independent => simp [Step.givesAuthority] at here
      | revoke issuer request => exact withdrawn_after_revocation s issuer request member t h
      | revokeMember issuer m =>
          exact withdrawn_after_membership_revocation s issuer m member t h
      | expire m => exact withdrawn_after_membership_revocation s nodeStanding m member t h
      | abandon request =>
          refine ⟨by simp only [Step.apply, accounted, abandon_keeps_receipts]; exact h.1,
            fun holding => ?_⟩
          have before : holds s member t = true := by
            revert holding
            simp only [Step.apply]
            unfold abandon
            split
            · exact id
            · exact holds_of_filter
          simp only [Step.apply, owes, abandon_keeps_receipts]
          exact h.2 before
      | settle issuer m => exact withdrawn_after_settlement s issuer m member t h
      | restore issuer m => exact withdrawn_after_restoration s issuer m member t h

/-- Revoking the last receipt that accounts for a tuple, as a manager of the
Node or as the Node itself, withdraws it. -/
theorem revocation_withdraws (s : State) (issuer : Standing) (request : String) (r : Receipt)
    (live : liveReceipt s request = some r) (t : Tuple) (recorded : r.tuples.contains t = true)
    (alone : (withdraw s.receipts request).any (accounts · r.member t) = false) :
    Withdrawn (revokeBy issuer s request) r.member t := by
  have ⟨_, req, _⟩ := liveReceipt_spec live
  have removed : removedBy s r ⟨r.member, t⟩ = true := by
    simp only [removedBy, req, alone, recorded, beq_self_eq_true, Bool.not_false, Bool.and_self]
  unfold revokeBy
  split
  · have unaccounted : accounted (revoke s request) r.member t = false := by
      simp only [revoke, live, accounted, any_accounts_clearRestoreWhen]; exact alone
    refine ⟨unaccounted, fun holding => ?_⟩
    rw [revoke_withdraws_derived s request r live t recorded unaccounted] at holding
    exact absurd holding (by decide)
  · refine ⟨?_, fun holding => ?_⟩
    · simp only [oweRevoke, live, accounted, any_accounts_clearRestoreWhen]
      exact unaccounted_of_map (fun x => by
        by_cases h : x.request == request && relationDue s r <;> simp [h]) alone
    · have relation : t.relation = true := by
        simp only [oweRevoke, live, holds, List.contains_iff_mem, List.mem_filter, removed,
          Bool.true_and] at holding
        simpa using holding.2
      have due : relationDue s r = true :=
        List.any_eq_true.mpr ⟨t, List.contains_iff_mem.mp recorded, by simp [relation, removed]⟩
      simp only [oweRevoke, live, owes, relation, Bool.true_and, clearRestoreWhen, List.any_map]
      simp only [withdraw, List.any_map]
      refine List.any_eq_true.mpr ⟨r, (liveReceipt_spec live).1, ?_⟩
      simp [Function.comp, req, due, recorded]
      split <;> simp [List.contains_iff_mem.mp recorded]

/-- Revoking a membership withdraws every tuple a live receipt of the member
accounted for, whoever revokes it. -/
theorem membership_revocation_withdraws (s : State) (issuer : Standing) (member : String)
    (t : Tuple) (acc : accounted s member t = true) :
    Withdrawn (revokeMemberBy issuer s member) member t := by
  refine ⟨membership_revocation_leaves_the_relation_unaccounted s issuer member t,
    fun holding => ?_⟩
  revert holding
  unfold revokeMemberBy
  split
  · rw [revokeMember_withdraws_every_generation s member t acc]
    exact fun h => absurd h (by decide)
  · intro holding
    simp only [accounted] at acc
    have relation : t.relation = true := by
      simp only [oweRevokeMember, holds, removedByMembership, List.contains_iff_mem,
        List.mem_filter, acc, beq_self_eq_true, Bool.true_and] at holding
      simpa using holding.2
    obtain ⟨r, mem, hr⟩ := List.any_eq_true.mp acc
    have hm : r.member = member := by
      simp only [accounts, Bool.and_eq_true, beq_iff_eq] at hr; exact hr.1.2
    simp only [oweRevokeMember, owes, relation, Bool.true_and, clearRestoreWhen, List.any_map]
    refine List.any_eq_true.mpr ⟨r, mem, ?_⟩
    have recorded := hr
    simp only [accounts, Bool.and_eq_true, Bool.not_eq_true'] at recorded
    simp [Function.comp, hm, recorded.1.1, List.any_eq_true.mpr ⟨t, List.contains_iff_mem.mp recorded.2, relation⟩]
    split <;> simp [List.contains_iff_mem.mp recorded.2]

/-- No sequence of steps after a revocation restores a revoked member's Node
administration, whoever revoked it and whatever restoration was owed: until a
new grant, the member holds the relation only while its removal is owed. -/
theorem no_restoration_after_revocation (s : State) (issuer : Standing) (request : String)
    (r : Receipt) (live : liveReceipt s request = some r)
    (due : removedBy s r ⟨r.member, .nodeAdministrator⟩ = true) (steps : List Step)
    (quiet : ∀ step ∈ steps, step.givesAuthority = false) :
    let after := steps.foldl Step.apply (revokeBy issuer s request)
    holds after r.member .nodeAdministrator = true → owes after r.member .nodeAdministrator = true := by
  have ⟨_, req, _⟩ := liveReceipt_spec live
  simp only [removedBy, req, beq_self_eq_true, Bool.true_and,
    Bool.and_eq_true, Bool.not_eq_true'] at due
  exact fun holding => ((withdrawn_stays_withdrawn _ r.member .nodeAdministrator steps quiet
    (revocation_withdraws s issuer request r live _ due.1 due.2)).2 holding)

theorem no_restoration_after_membership_revocation (s : State) (issuer : Standing)
    (member : String) (acc : accounted s member .nodeAdministrator = true) (steps : List Step)
    (quiet : ∀ step ∈ steps, step.givesAuthority = false) :
    let after := steps.foldl Step.apply (revokeMemberBy issuer s member)
    holds after member .nodeAdministrator = true → owes after member .nodeAdministrator = true :=
  fun holding => ((withdrawn_stays_withdrawn _ member .nodeAdministrator steps quiet
    (membership_revocation_withdraws s issuer member _ acc)).2 holding)

end Identity.EnrollmentGrant

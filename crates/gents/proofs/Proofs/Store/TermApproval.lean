/-! Who approves a switch of a shared home's active device, and what follows
when a device refuses its approval. vera.rs certifies a term change by a
majority (at least two) of the devices its state lists, or by the deployment's operators, the account key.
The interleaving of the devices' approvals is `tla/TermApproval.tla`. -/

namespace TermApproval

/-- Who approves a term change. -/
inductive Approvers where
  /-- A majority of listed devices, each with its transport key. -/
  | devices
  /-- The account key, the deployment's only operator. -/
  | account
  deriving DecidableEq, Repr

/-- Decision (owner): devices alone approve a term change while another
device the state lists is at hand to approve it with this one; with one
device left, the account key approves it.
External premise: vera.rs certifies a change by a majority of listed devices
(`term_device_quorum`) or by the operator policy. -/
def approvers (anotherAtHand : Bool) : Approvers :=
  if anotherAtHand then .devices else .account

theorem two_devices_approve_alone : approvers true = .devices := rfl

theorem the_last_device_needs_the_account : approvers false = .account := rfl

/-- What finalized state proves about the holder's hybrid transport binding. -/
inductive HolderBinding where
  | verifiedPresent
  | verifiedAbsent
  | unavailable
  deriving DecidableEq, Repr

inductive ApprovalScheme where
  | hybrid
  | classical
  | refuse
  deriving DecidableEq, Repr

/-- Decision: a majority uses the hybrid device approval when the holder's
binding is certified at the cut, classical approval only on proved absence,
and refuses when the binding cannot be verified. An unavailable proof never
allows classical approval in an enrolled home. -/
def approvalScheme (binding : HolderBinding) : ApprovalScheme :=
  match binding with
  | .verifiedPresent => .hybrid
  | .verifiedAbsent => .classical
  | .unavailable => .refuse

theorem classical_requires_proved_absence (binding : HolderBinding) :
    approvalScheme binding = .classical → binding = .verifiedAbsent := by
  cases binding <;> simp [approvalScheme]

/-- Decision: whether the collected approvals meet the quorum Vera calculates
from the devices listed at the proposed cut. -/
def enoughApprovals (required received : Nat) : Bool := received ≥ required

theorem insufficient_approvals_cannot_certify (required received : Nat)
    (h : received < required) : enoughApprovals required received = false := by
  simp [enoughApprovals, Nat.not_le.mpr h]

/-- Why a device did not approve a change. -/
inductive Refusal where
  /-- It approved another change for the term, or a change for a later term:
  it approves one change per term. -/
  | approvedOther
  /-- Any other reason: the change is not one it stands behind now. -/
  | other
  deriving DecidableEq, Repr

inductive Next where
  /-- Certify the same switch in the term after the one the device approved,
  by the account key: the outgoing device approves only the change it
  announced, so no second device approval of a later term is to be had. -/
  | nextTermByAccount
  /-- Give the switch up: the outgoing device proposes again. -/
  | resume
  deriving DecidableEq, Repr

/-- Decision: a refusing classical device that approved another change for
the term never approves this one; when the account key is at hand the
switch moves to a later term. Hybrid quorum handovers never escalate to
an account override: account recovery is a separate, explicit action.
Other refusals give up the attempted switch.
External premise: vera.rs refuses another change for a term a device
approved, accepts a certificate of any later term, and a handover whose
certificate was never issued is undone by resuming. -/
def afterRefusal : ApprovalScheme → Refusal → (accountHeld : Bool) → Next
  | .classical, .approvedOther, true => .nextTermByAccount
  | _, _, _ => .resume

theorem a_refused_term_is_never_asked_again (scheme : ApprovalScheme) (refusal : Refusal) (held : Bool) :
    afterRefusal scheme refusal held = .nextTermByAccount → refusal = .approvedOther := by
  cases scheme <;> cases refusal <;> cases held <;> simp [afterRefusal]

theorem a_hybrid_refusal_never_escalates (refusal : Refusal) (held : Bool) :
    afterRefusal .hybrid refusal held = .resume := by
  cases refusal <;> cases held <;> rfl

/-- Decision (owner): the term the account key approves after a peer refused
`proposed` having already approved `approved` for a term at or above it. The
new term is strictly greater than both `proposed` and `approved`, unless the
term counter is already at `maxTerm` (exhausted). -/
def nextAccountTerm (proposed : Nat) (approved : Option Nat) (maxTerm : Nat) : Option Nat :=
  let base := match approved with
    | none => proposed
    | some a => max proposed a
  if base < maxTerm then some (base + 1) else none

theorem next_account_term_exceeds_proposed (proposed maxTerm next : Nat) (approved : Option Nat)
    (h : nextAccountTerm proposed approved maxTerm = some next) :
    proposed < next := by
  unfold nextAccountTerm at h
  cases approved with
  | none =>
    split at h <;> simp_all
    omega
  | some a =>
    split at h <;> simp_all
    omega

theorem next_account_term_exceeds_approved (proposed approved maxTerm next : Nat)
    (h : nextAccountTerm proposed (some approved) maxTerm = some next) :
    approved < next := by
  unfold nextAccountTerm at h
  split at h <;> simp_all
  omega

theorem next_account_term_none_at_max (proposed maxTerm : Nat) (approved : Option Nat)
    (h : maxTerm ≤ proposed) :
    nextAccountTerm proposed approved maxTerm = none := by
  unfold nextAccountTerm
  cases approved with
  | none =>
    have : ¬ proposed < maxTerm := Nat.not_lt.mpr h
    simp [this]
  | some a =>
    have : ¬ max proposed a < maxTerm := by omega
    simp [this]

end TermApproval

import Proofs.Store.Identity.MailboxAccess

namespace Question.Addressee

open Identity.MailboxAccess (Admission Hop LineageRoot lineageRoot continues)

/-- Interactive recipient provenance is retained from the verified signed
request when its native claim commits. Physical targets belong to that same
signed record; a session owner or a logical request label cannot substitute
for the admitted signer. Subsequent permission changes do not retract a claim. -/
structure AdmittedRequest where
  signer : String
  requestDoc : String
  sessionDoc : String
  agentDoc : String
  deriving BEq, DecidableEq, Repr

def claimedRecipient (admitted : Option AdmittedRequest) (claimCommitted : Bool) :
    Option AdmittedRequest :=
  if claimCommitted then admitted else none

theorem admitted_delegate_is_recipient :
    claimedRecipient (some ⟨"delegate", "request", "session", "agent"⟩) true =
      some ⟨"delegate", "request", "session", "agent"⟩ := by rfl

theorem uncommitted_claim_has_no_recipient :
    claimedRecipient (some ⟨"delegate", "request", "session", "agent"⟩) false = none := by rfl

/-- Decision (gents#4191): whom a request's question, or mailbox item, is
addressed to. `lineage` lists the asking request's admission and then its
parents', read from the stored parent link and signed source request of each
continuation.

A request a client signed asks its signer once its claim commits
(`claimedRecipient`). A continuation of such a request (a background-completion
wake, a Goal turn, a follow-up turn) asks the signer of its lineage's root: a
continuation exists only after its parent ran, so the root's claim committed on
that signer, and admission fields are immutable. A run an event or schedule
trigger admitted, and every continuation in its lineage, asks the Node's owner:
automation is Node configuration, which the Node's owner administers, so the
run acts for that owner. The owner is the actor the store records as the Node
document's native owner, observed by the runtime reading its own Node. No
addressee is read from a field, the Task, the trigger's payload or the model,
so a run cannot name another person, and every addressee could message the
run's Agent. An unobservable owner leaves no addressee. Any other request (an
unclaimed one, a peer's) asks no one; its agent reports in its reply instead. -/
def addressee (claimedSigner : Option String) (lineage : List Hop)
    (nodeOwner : Option String) : Option String :=
  match claimedSigner, lineageRoot lineage with
  | some signer, _ => some signer
  | none, .automatedTrigger => nodeOwner
  | none, .signed signer => if continues lineage then some signer else none
  | none, .other => none

theorem signed_request_asks_its_signer (signer : String) (lineage : List Hop)
    (nodeOwner : Option String) :
    addressee (some signer) lineage nodeOwner = some signer := rfl

theorem unclaimed_asks_only_the_root_signer_or_the_owner (lineage : List Hop)
    (nodeOwner : Option String) (recipient : String)
    (h : addressee none lineage nodeOwner = some recipient) :
    (lineageRoot lineage = .signed recipient ∧ continues lineage = true) ∨
      (lineageRoot lineage = .automatedTrigger ∧ nodeOwner = some recipient) := by
  unfold addressee at h
  cases hroot : lineageRoot lineage with
  | signed signer =>
    rw [hroot] at h
    cases hc : continues lineage <;> simp_all
  | automatedTrigger => rw [hroot] at h; simp_all
  | other => rw [hroot] at h; simp at h

/-- Every addressee is an identity the runtime observed: the claimed signer,
the signer of a continued lineage's root, or the Node's owner. -/
theorem addressee_is_observed (claimedSigner : Option String) (lineage : List Hop)
    (nodeOwner : Option String) (recipient : String)
    (h : addressee claimedSigner lineage nodeOwner = some recipient) :
    claimedSigner = some recipient ∨
      (lineageRoot lineage = .signed recipient ∧ continues lineage = true) ∨
      (lineageRoot lineage = .automatedTrigger ∧ nodeOwner = some recipient) := by
  cases claimedSigner with
  | some signer => left; simp_all [addressee]
  | none =>
    right
    exact unclaimed_asks_only_the_root_signer_or_the_owner lineage nodeOwner recipient h

theorem unattended_request_asks_no_one (lineage : List Hop)
    (nodeOwner : Option String) (h : lineageRoot lineage = .other) :
    addressee none lineage nodeOwner = none := by
  simp [addressee, h]

theorem continuation_of_a_signed_turn_asks_its_signer :
    addressee none [⟨.localControl, "agent"⟩, ⟨.localControl, "agent"⟩, ⟨.client, "user"⟩]
      (some "owner") = some "user" := rfl

theorem unclaimed_signed_request_asks_no_one :
    addressee none [⟨.client, "user"⟩] (some "owner") = none := rfl

theorem trigger_continuation_asks_the_owner :
    addressee none [⟨.localControl, "agent"⟩, ⟨.automatedTrigger, "agent"⟩]
      (some "owner") = some "owner" := rfl

theorem broken_continuation_asks_no_one :
    addressee none [⟨.localControl, "agent"⟩, ⟨.other, "user"⟩] (some "owner") = none :=
  rfl

theorem unobservable_owner_leaves_automation_without_addressee :
    addressee none [⟨.automatedTrigger, "agent"⟩] none = none := rfl

end Question.Addressee

namespace Question.Addressee

/-! ## Request lineage -/

/-- How a request was admitted, read from its signed admission: by a client
key (a person's, or a delegating Agent's for a request it caused), by an event
or schedule trigger, as a runtime continuation of the request before it (a
retry, a Goal turn, a background-completion wake), or otherwise (a peer's).
A continuation whose signed source request is not the request its parent link
names continues nothing and reads as `other`. -/
inductive Admission where
  | client
  | automatedTrigger
  | localControl
  | other
  deriving DecidableEq, Repr

/-- One request of a lineage as the asking request's runtime reads it: its
admission and the DID that signed it. -/
structure Hop where
  admission : Admission
  signer : String
  deriving DecidableEq, Repr

/-- Where a run started: the first admission that is not a continuation,
reading from the asking request back through its parents. -/
inductive LineageRoot where
  | signed (signer : String)
  | automatedTrigger
  | other
  deriving DecidableEq, Repr

def lineageRoot : List Hop → LineageRoot
  | [] => .other
  | ⟨.localControl, _⟩ :: parents => lineageRoot parents
  | ⟨.client, signer⟩ :: _ => .signed signer
  | ⟨.automatedTrigger, _⟩ :: _ => .automatedTrigger
  | ⟨.other, _⟩ :: _ => .other

/-- Whether the asking request continues an earlier one. -/
def continues : List Hop → Bool
  | ⟨.localControl, _⟩ :: _ => true
  | _ => false

/-! ## Whom a request asks -/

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

/-- Decision (gents#4191): whom a request's question is addressed to. `lineage` lists the asking request's admission and then its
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

/-! ## Whom a request can have asked -/

/-- Decision (gents#5256): only the person asked can read a question, so a
reader who finds none cannot tell "nothing was asked" from "someone else was".
The reader has seen every question of a request that can ask no one else. A
lineage that cannot be read to its root proves nothing. -/
def asksOnly (reader : String) (lineage : List Hop) (nodeOwner : Option String) : Bool :=
  match lineageRoot lineage with
  | .signed signer => signer == reader
  | .automatedTrigger => nodeOwner == some reader
  | .other => false

/-- A claimed signer signed the asking request itself, so it is the lineage's
root. -/
theorem asksOnly_hides_no_question (reader : String) (claimedSigner : Option String)
    (lineage : List Hop) (nodeOwner : Option String) (recipient : String)
    (claimed : ∀ signer, claimedSigner = some signer → lineageRoot lineage = .signed signer)
    (only : asksOnly reader lineage nodeOwner = true)
    (asked : addressee claimedSigner lineage nodeOwner = some recipient) :
    recipient = reader := by
  rcases addressee_is_observed claimedSigner lineage nodeOwner recipient asked with
    signed | ⟨root, _⟩ | ⟨root, owner⟩
  · simpa [asksOnly, claimed recipient signed] using only
  · simpa [asksOnly, root] using only
  · simpa [asksOnly, root, owner] using only

theorem unread_lineage_proves_nothing (reader : String) (nodeOwner : Option String) :
    asksOnly reader [⟨.localControl, "agent"⟩] nodeOwner = false := rfl

end Question.Addressee

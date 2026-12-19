/-! The channel between the devices of a shared home: one device asks
another, over the peer transport their nodes share, and the other answers.
Each letter is signed with the sender's transport key, the key the home's
Vera state lists the device by, names the device it is for, carries a fresh
nonce and the time it was written, and an answer names the letter it
answers. The interleaving of honest devices, a listed device the letter does
not concern and a replaying network is `tla/DeviceChannel.tla`. -/

namespace DeviceChannel

/-- What a letter asks. -/
inductive Ask where
  /-- Where the device stands: its part and its newest block. -/
  | standing
  /-- Record the peer address of the device that signed the letter. -/
  | refreshAddress
  /-- Approve a term change with the device's transport key. -/
  | approveTerm
  /-- Approve a term change with both device keys and locally verified cut evidence. -/
  | approveHybridTerm
  /-- Take the home over under a term certificate. -/
  | takeOver
  /-- Deliver a hybrid majority certificate; the successor obtains its own evidence. -/
  | takeOverHybrid
  /-- Request a fresh authenticated route from the certified holder. -/
  | hybridRoute
  /-- Prove possession of this device's voter key for account approval. -/
  | voterEnrollment
  /-- Prove possession of this device's validator transport key. -/
  | transportEnrollment
  /-- Verify and keep this device's certified transport binding. -/
  | transportBinding
  deriving DecidableEq, Repr

/-- Why a device refuses a letter, or that it acts on it. -/
inductive Verdict where
  | accept
  /-- The sender is not a device the home's state lists, or a removed one. -/
  | unlisted
  /-- The signature is not the sender's over the letter. -/
  | forged
  /-- The letter is for another device or another home. -/
  | misaddressed
  /-- The letter was written outside the window around this device's
  clock. -/
  | stale
  /-- A letter with this sender and nonce was accepted already. -/
  | replayed
  /-- The term change, certificate or transport challenge does not name
  the device the request concerns. -/
  | notNamed
  deriving DecidableEq, Repr

/-- Decision: the holder named in a term approval is the sender, the recipient,
or a listed successor nominated by the incumbent. The incumbent is determined
from the accepted term of the receiving device. -/
def approvalNames (sender recipient incumbent listedSuccessor : Bool) : Bool :=
  sender || recipient || (incumbent && listedSuccessor)

theorem third_party_nomination_requires_incumbent (incumbent listed : Bool) :
    approvalNames false false incumbent listed = true → incumbent = true ∧ listed = true := by
  cases incumbent <;> cases listed <;> simp [approvalNames]

/-- Decision (owner): whether a device acts on a letter. A letter acts only
when a device the state lists signed it for this device and this home,
within the window, under a nonce not accepted before; a term change is
approved only for a change whose holder is the sender (a takeover it asks
for), this device (a handover to it), or a listed successor nominated by
the authenticated current holder, and a home is taken over only under
a certificate naming this device. Transport enrollment and binding also
require the challenge to name this device.
External premise: the transport delivers, drops, delays and repeats letters
and anyone may write one; only the holder of a listed transport key signs
as that device. -/
def admit (listed signed addressed fresh seen named : Bool) (ask : Ask) : Verdict :=
  if !listed then .unlisted
  else if !signed then .forged
  else if !addressed then .misaddressed
  else if !fresh then .stale
  else if seen then .replayed
  else match ask with
    | .standing | .refreshAddress | .voterEnrollment | .hybridRoute => .accept
    | .approveTerm | .approveHybridTerm | .takeOver | .takeOverHybrid | .transportEnrollment | .transportBinding =>
      if named then .accept else .notNamed

theorem accepted_letters_are_signed_by_a_listed_device
    (listed signed addressed fresh seen named : Bool) (ask : Ask) :
    admit listed signed addressed fresh seen named ask = .accept →
      listed = true ∧ signed = true ∧ addressed = true ∧ fresh = true ∧ seen = false := by
  cases listed <;> cases signed <;> cases addressed <;> cases fresh <;> cases seen <;>
    cases named <;> cases ask <;> simp [admit]

theorem a_replayed_letter_never_acts
    (listed signed addressed fresh named : Bool) (ask : Ask) :
    admit listed signed addressed fresh true named ask ≠ .accept := by
  cases listed <;> cases signed <;> cases addressed <;> cases fresh <;>
    cases named <;> cases ask <;> simp [admit]

theorem a_letter_that_requires_naming_concerns_the_named_device
    (listed signed addressed fresh seen : Bool) (ask : Ask) :
    (ask = .approveTerm ∨ ask = .approveHybridTerm ∨ ask = .takeOver ∨ ask = .takeOverHybrid ∨ ask = .transportEnrollment ∨ ask = .transportBinding) →
      admit listed signed addressed fresh seen false ask ≠ .accept := by
  cases listed <;> cases signed <;> cases addressed <;> cases fresh <;> cases seen <;>
    cases ask <;> simp [admit]

/-- The window, in seconds, either side of a device's clock that a letter's
time may fall in. A device remembers each accepted nonce for twice the
window, so a nonce leaves its memory only once a letter carrying it is
stale. -/
def windowSecs : Nat := 60

/-- Decision: whether a letter written at `written` is fresh at `now`. -/
def fresh (written now : Nat) : Bool :=
  written + windowSecs ≥ now && now + windowSecs ≥ written

/-- Decision: whether a nonce accepted at `accepted` is still remembered at
`now`. -/
def remembered (accepted now : Nat) : Bool :=
  now ≤ accepted + 2 * windowSecs

theorem a_forgotten_nonce_is_stale (written accepted now : Nat)
    (hw : accepted + windowSecs ≥ written) (hf : remembered accepted now = false) :
    fresh written now = false := by
  simp [remembered, fresh, windowSecs] at *
  omega

/-- Decision: whether the asking device takes an answer: signed by the
device it asked, for it, answering its letter's nonce. -/
def takesAnswer (signedByAsked addressed answersNonce : Bool) : Bool :=
  signedByAsked && addressed && answersNonce

end DeviceChannel

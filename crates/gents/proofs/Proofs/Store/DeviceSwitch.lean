/-! When a shared home's active role moves without anyone asking: the active
device hands it over when it sleeps or quits, and a backup takes it over
when the active device is gone. Who approves a switch is
`TermApproval.approvers`; what follows a refused approval is
`TermApproval.afterRefusal`. -/

namespace DeviceSwitch

/-- The eligibility of a device in the committee immediately after the cut. -/
inductive Eligibility where
  | unenrolled
  | pending
  | eligible
  deriving DecidableEq, Repr

/-- A certified transport key changes what Vera requires of a successor.
External premise: a node with a certified binding must already hold and use
its hybrid transport key to form the holder proof; installing the key in
local storage does not change the running host's startup credentials. A proved absent binding is
still usable under the classical transport suite. -/
def transportReady (bindingCertified credentialLoaded : Bool) : Bool :=
  !bindingCertified || credentialLoaded

/-- A listed voter awaiting its live transport credentials is still pending
as a takeover candidate. -/
def withTransport (eligibility : Eligibility) (transportReady : Bool) : Eligibility :=
  if eligibility == .eligible && !transportReady then .pending else eligibility

theorem a_certified_transport_without_a_loaded_credential_is_not_ready :
    transportReady true false = false := rfl

theorem a_voter_without_usable_transport_cannot_be_eligible :
    withTransport .eligible false = .pending := rfl

/-- A device of the home as the one that switches sees it: its transport key
(an abstract natural, ordered as the keys' bytes are) and the height of its
newest block. -/
structure Candidate where
  key : Nat
  height : Nat
  eligibility : Eligibility
  deriving DecidableEq, Repr

/-- The better of two candidates: the newer block, ties to the lower key. -/
def better (a b : Candidate) : Candidate :=
  if b.height > a.height then b
  else if a.height > b.height then a
  else if b.key < a.key then b else a

/-- Decision: the device a switch moves the home to: the most caught-up
eligible candidate, so the term voids as few blocks as it can, and of equally
caught-up ones the lowest key, so every device that sees the same
candidates picks the same one.
External premise: vera.rs approves a takeover only on a backup whose newest
block is at or below the cut, so the holder with the newest block is the one
another backup approves. -/
def chosen (candidates : List Candidate) : Option Candidate :=
  match candidates.filter (fun c => c.eligibility == .eligible) with
  | [] => none
  | c :: cs => some (cs.foldl better c)

theorem nobody_is_chosen_from_nobody : chosen [] = none := rfl

/-- Decision: a backup leads the takeover when it is the device chosen among
itself and the other backups that answer; the others approve when it asks. -/
def leads (own : Candidate) (others : List Candidate) : Bool :=
  chosen (own :: others) = some own

/-- What the active device does when it sleeps or quits. -/
inductive Leave where
  | handOver
  | stay
  deriving DecidableEq, Repr

/-- Decision: the active device hands the home to a backup that answers, and
stays active when none does: a home with nobody active serves no writes until
a device takes it over. -/
def onLeave (backupAnswers : Bool) : Leave :=
  if backupAnswers then .handOver else .stay

/-- Decision: a backup counts the active device gone when its own newest
block is older than the freshness Vera's switching uses and the active
device does not answer as active on the channel (`answers = true` requires the
peer to report `standing.active = true`; a peer that answers as a backup is not
serving as active). A device that answers as active is not gone however old the
blocks; one that is merely quiet produces blocks again before the freshness
passes.
External premise: an active vera.rs node with nothing to finalize still
proposes within its heartbeat, which is shorter than the freshness. -/
def activeGone (stale answers : Bool) : Bool :=
  stale && !answers

theorem an_answering_device_is_never_gone (stale : Bool) : activeGone stale true = false := by
  cases stale <;> rfl

/-- A stale backup probes the other devices after losing its holder. Submit
a later term to Vera only when a single active respondent names itself as
holder and no local switch is pending. A later term must also supersede
any undelivered outgoing handover. Verify before recording a pending
follow so a restart uses only a certified address. An active reply always prevents a competing election. -/
def tryFollow (uniqueActive namesPeer newer supersedesHandover settled : Bool) : Bool :=
  uniqueActive && namesPeer && newer && supersedesHandover && settled

theorem follow_needs_a_later_term (a b c d : Bool) : tryFollow a b false c d = false := by
  simp [tryFollow]

theorem pending_switch_blocks_follow (a b c d : Bool) : tryFollow a b c d false = false := by
  simp [tryFollow]

theorem undelivered_handover_protected (a b c d : Bool) :
    tryFollow a b c false d = false := by simp [tryFollow]

theorem ambiguous_holder_blocks_follow (a b c d : Bool) :
    tryFollow false a b c d = false := by simp [tryFollow]

theorem reply_names_its_sender (a b c d : Bool) :
    tryFollow a false b c d = false := by simp [tryFollow]

/-- How the successor answered the certificate of a handover. -/
inductive Delivery where
  | tookOver
  /-- It refused the certificate: it did not take the home over. -/
  | refused
  /-- No answer came: it may have taken the home over. -/
  | unanswered
  deriving DecidableEq, Repr

inductive AfterDelivery where
  /-- Follow the successor under the certificate. -/
  | follow
  /-- Undo the handover and stay active. -/
  | resume
  deriving DecidableEq, Repr

/-- Decision: the device that handed over follows the successor unless the
successor refused the certificate. A certificate the successor may have
accepted is followed: resuming then could leave two devices validating,
while following a successor that did not take over leaves the home without
an active device only until a backup counts it gone and takes it over.
External premise: vera.rs refuses a takeover before it accepts anything,
and a resumed handover forks the deployment if the successor took over. -/
def afterDelivery : Delivery → AfterDelivery
  | .tookOver => .follow
  | .refused => .resume
  | .unanswered => .follow

theorem only_a_refused_certificate_is_resumed (delivery : Delivery) :
    afterDelivery delivery = .resume ↔ delivery = .refused := by
  cases delivery <;> simp [afterDelivery]

/-- Decision: the outgoing device requests the successor's signed RPC route
only after confirmed delivery, within the remaining delivery budget.
A route refusal or timeout leaves `afterDelivery` unchanged: the outgoing
device must follow the certificate regardless of its ability to route RPCs.
An unanswered certificate may still have been accepted and remains fenced. -/
def requestFollowRoute (delivery : Delivery) : Bool :=
  delivery == .tookOver

theorem an_unanswered_successor_is_not_asked_for_a_route :
    requestFollowRoute .unanswered = false := rfl

end DeviceSwitch

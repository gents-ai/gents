/-! The part a device of a shared home records for itself, and how a start
settles it with the term its node holds. A switch of the active device is
Vera's: it stores the term it accepts in its node's directory before it
restarts the node in the new part. The home records the part afterwards, so a
process that ends between the two leaves the record behind Vera; the home
therefore records the switch it begins as pending before it asks Vera, and a
start tries the pending part first. The interleaving of a switch with a crash
and the next start is `tla/DeviceRole.tla`. -/

namespace DeviceRole

/-- The part a device takes in its home. -/
inductive Part where
  | active
  | backup
  deriving DecidableEq, Repr

/-- A switch this device began and has not recorded the outcome of. -/
inductive Pending where
  | none
  /-- A takeover: Vera may hold a certificate naming this device. -/
  | toActive
  /-- A handover or a follow: the certificate naming another device may have
  left this device. -/
  | toBackup
  deriving DecidableEq, Repr

/-- Decision: a start tries the part of a pending switch, else the recorded
one. A pending switch is recorded before Vera is asked and before a
certificate leaves this device, so the part it names is the one Vera may
hold. -/
def startPart (recorded : Part) : Pending → Part
  | .none => recorded
  | .toActive => .active
  | .toBackup => .backup

/-- How the node's start in a part ended. -/
inductive Start where
  | started
  /-- The directory last ran as a backup and holds no certificate naming
  this device: a takeover it never accepted. -/
  | notCertified
  /-- Vera holds a certificate of a later term naming another device. -/
  | superseded
  /-- The device announced a handover and resumed nothing. -/
  | handedOver
  | other
  deriving DecidableEq, Repr

/-- What a start does after its first attempt. -/
inductive Settle where
  /-- Record the part the node started in and drop the pending switch. -/
  | keep
  /-- Start again in the recorded part, the backup it was: the takeover
  never applied. -/
  | backToRecorded
  /-- Start again as the backup of the holder Vera's certificate names. -/
  | followHolder
  /-- Undo the announced handover and start again as the active device. -/
  | resume
  /-- Report the start's error and change nothing. -/
  | fail
  deriving DecidableEq, Repr

/-- Decision: how a start settles the home's part with Vera's term.
A device that may not validate starts again as the backup it was or of the
device that holds the later term; a handover that never issued a
certificate is resumed.
External premise: vera.rs refuses a start as the active device with
`NotCertified` in a directory that last ran as a backup and accepted no
certificate naming it, with `Superseded` carrying the certificate when it
holds one naming another device, and with `HandedOver` after an announced
handover; it lets a holder start as a backup; a resumed handover is safe only
while no certificate left the device, which the pending `toBackup` record
precedes. -/
def settle (recorded : Part) (pending : Pending) (start : Start) : Settle :=
  match startPart recorded pending, start with
  | _, .started => .keep
  | .active, .notCertified => if recorded = .backup then .backToRecorded else .fail
  | .active, .superseded => .followHolder
  | .active, .handedOver => if pending = .none then .resume else .fail
  | _, _ => .fail

theorem a_started_node_keeps_its_part (recorded : Part) (pending : Pending) :
    settle recorded pending .started = .keep := by
  cases recorded <;> cases pending <;> rfl

theorem a_start_never_resumes_after_a_certificate_may_have_left
    (recorded : Part) (start : Start) :
    settle recorded .toBackup start ≠ .resume := by
  cases recorded <;> cases start <;> simp [settle, startPart]

theorem only_a_takeover_that_never_applied_goes_back (pending : Pending) (start : Start) :
    settle .backup pending start = .backToRecorded →
      start = .notCertified ∧ startPart .backup pending = .active := by
  cases pending <;> cases start <;> simp [settle, startPart]

/-- Decision: a pending activation must reopen the verified genesis record
regardless of how the device originally entered the home. The creator's
initial activation alone may use the genesis it created locally. -/
def activeNeedsRecord (joined pendingActivation : Bool) : Bool :=
  joined || pendingActivation

inductive RecoveryVoter where
  | unverified
  | notListed
  | listed
  deriving DecidableEq, Repr

/-- External premise: Vera reports whether the certified committee of the
successor epoch lists the proposed holder at the exact cut. Until that is
known and true, an account vote must not be recorded: recording an ineligible
cut would fence recovery at a later, eligible cut in the same term. -/
def mayJournalRecovery (voter : RecoveryVoter) : Bool := decide (voter = .listed)

theorem creator_reopening_pending_activation_uses_record :
    activeNeedsRecord false true = true := rfl

theorem no_vote_without_certified_membership (voter : RecoveryVoter) :
    mayJournalRecovery voter = true → voter = .listed := by
  cases voter <;> simp [mayJournalRecovery]

end DeviceRole

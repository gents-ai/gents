/-!
# Undoing an agent's recorded edits to one file

A person reviews what an agent did after it did it. Undo returns one file to
the version before the first edit under review, and only while the file still
holds the version the last of those edits recorded: whatever was written since
belongs to someone else.
-/

namespace ReviewUndo

/-- One recorded side of the edits under review. `unavailable` is an image the
runtime could not retain: too large, unreadable, or an edit cut off part way. -/
inductive Recorded where
  | missing
  | file
  | unavailable
  deriving DecidableEq, Repr

/-- The file now, against the version the last edit under review recorded:
its bytes and its permissions, since Undo restores both. -/
inductive Disk where
  | missing
  | recorded
  | other
  deriving DecidableEq, Repr

structure Input where
  /-- The runtime that made the edits runs on this device, so its paths are
  this device's. -/
  onThisDevice : Bool
  /-- A turn of the session, or of a session it started, has not ended, or one
  of their tool calls, such as a command left running in the background, has not
  settled. -/
  agentWorking : Bool
  /-- The last edit the person was shown is still the file's last. -/
  shownLatest : Bool
  /-- Each edit under review began at the version the one before it left, its
  bytes and permission bits both. -/
  continuous : Bool
  before : Recorded
  after : Recorded
  disk : Disk
  deriving DecidableEq, Repr

inductive Settle where
  | discard
  | putBack
  deriving DecidableEq, Repr

inductive Decision where
  | restore
  | remove
  | nothing
  | refuseAnotherDevice
  | refuseAgentWorking
  | refuseNewerEdit
  | refuseChangedBetween
  | refuseNotRecorded
  | refuseChangedSince
  deriving DecidableEq, Repr

/-- The file holds what the last edit left. -/
def untouched (after : Recorded) (disk : Disk) : Bool :=
  match after, disk with
  | .file, .recorded => true
  | .missing, .missing => true
  | _, _ => false

def undo (input : Input) : Decision :=
  if !input.onThisDevice then .refuseAnotherDevice
  else if input.agentWorking then .refuseAgentWorking
  else if !input.shownLatest then .refuseNewerEdit
  else if !input.continuous then .refuseChangedBetween
  else if input.before == .unavailable || input.after == .unavailable then .refuseNotRecorded
  else if !untouched input.after input.disk then .refuseChangedSince
  else match input.before, input.after with
    | .file, _ => .restore
    | _, .file => .remove
    | _, _ => .nothing

/-- What a person finds at the file's path: nothing, or a file whose bytes and
permission bits may be the ones the last edit recorded. A recorded version with
no permissions, from a system that has none, matches any. -/
def observe (found sameBytes sameMode : Bool) : Disk :=
  if !found then .missing
  else if sameBytes && sameMode then .recorded
  else .other

theorem a_permission_change_is_someones_change (found sameBytes : Bool) :
    observe found sameBytes false ≠ .recorded := by
  cases found <;> simp [observe]

/-- What Undo does with a version it has pulled out of the file's place.

Undo never decides from a look at the file and then writes over it: a save
between the two would be lost. It pulls the file out of its place in one rename,
swapping its own version in when it restores one, and decides about what it
pulled. `expected` is the version it wanted out: the last edit's on the first
pull, its own unchanged copy when it takes that back. Anything else, including an
entry that cannot be read as a regular file, such as a link put in the file's place,
is someone's save and goes back, but only into an empty place: a version saved or a deletion
made after the pull is newer, and wins (`tla/ReviewUndoReplace.tla`).

External premise: a program saves a file through its path, by writing it or by
renaming a new version over it. A write through a descriptor opened before Undo
pulled the version, landing after Undo looked at it, goes to the version Undo
discards. And nobody both creates and deletes the file in the moment Undo holds
it out of its place: an empty place is the one Undo left, so a version goes back
into it over such a deletion. -/
def pulled (expected placeTaken : Bool) : Settle :=
  if expected || placeTaken then .discard else .putBack

theorem someones_version_is_discarded_only_for_a_newer_one (expected placeTaken : Bool)
    (h : pulled expected placeTaken = .discard) (other : expected = false) :
    placeTaken = true := by
  cases expected <;> cases placeTaken <;> simp_all [pulled]

def Decision.writes : Decision → Bool
  | .restore | .remove => true
  | _ => false

theorem writes_only_over_the_last_recorded_version (input : Input)
    (h : (undo input).writes = true) : untouched input.after input.disk = true := by
  rcases input with ⟨a, b, c, d, before, after, disk⟩
  cases a <;> cases b <;> cases c <;> cases d <;> cases before <;> cases after <;> cases disk <;>
    simp_all [undo, untouched, Decision.writes]

theorem never_writes_beside_a_working_agent (input : Input) (h : input.agentWorking = true) :
    (undo input).writes = false := by
  rcases input with ⟨a, b, c, d, before, after, disk⟩
  cases a <;> simp_all [undo, Decision.writes]

theorem never_writes_for_another_device (input : Input) (h : input.onThisDevice = false) :
    undo input = .refuseAnotherDevice := by
  simp [undo, h]

theorem removes_only_a_file_the_edits_created (input : Input) (h : undo input = .remove) :
    input.before = .missing ∧ input.after = .file := by
  rcases input with ⟨a, b, c, d, before, after, disk⟩
  cases a <;> cases b <;> cases c <;> cases d <;> cases before <;> cases after <;> cases disk <;>
    simp_all [undo, untouched]

end ReviewUndo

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

/-- The file now, against the version the last edit under review recorded. -/
inductive Disk where
  | missing
  | recorded
  | other
  deriving DecidableEq, Repr

structure Input where
  /-- The runtime that made the edits runs on this device, so its paths are
  this device's. -/
  onThisDevice : Bool
  /-- A turn of the session, or of a session it started, has not ended. -/
  agentWorking : Bool
  /-- The last edit the person was shown is still the file's last. -/
  shownLatest : Bool
  /-- Each edit under review began at the version the one before it left. -/
  continuous : Bool
  before : Recorded
  after : Recorded
  disk : Disk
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

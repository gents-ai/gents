import Proofs.Observe.ReviewUndo
import Proofs.Conformance.Family

namespace ReviewUndo

deriving instance Lean.ToJson for Recorded, Disk, Decision, Settle

attribute [conformance_function] observe pulled

/-- `undo` over each field of its input, so the cases are the whole domain. -/
@[conformance_function]
def undoDecision (onThisDevice agentWorking shownLatest continuous : Bool)
    (before after : Recorded) (disk : Disk) : Decision :=
  undo { onThisDevice, agentWorking, shownLatest, continuous, before, after, disk }

end ReviewUndo

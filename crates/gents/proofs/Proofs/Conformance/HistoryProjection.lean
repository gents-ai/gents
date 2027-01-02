import Proofs.Automation.GoalAutomation.HistoryProjection
import Proofs.Conformance.Family

namespace Conformance.HistoryProjection

open Lean GoalAutomation.HistoryProjection

@[conformance_family]
def reuse : Conformance.Family Facts Bool where
  inputs :=
    ([0, 1, 2, 3] : List Nat).flatMap fun parentCount =>
      [false, true].flatMap fun metadataComplete =>
        [false, true].map fun assignmentWritten =>
          { parentCount, metadataComplete, assignmentWritten }
  model := canReuse

end Conformance.HistoryProjection

import Proofs.Runtime.RequestEndReason
import Proofs.Conformance.Family

namespace Conformance.RequestEnd

open _root_.RequestEndReason

/-- Both endings a run that produced its reply can have: one that answered, and
one whose turn was the budget's wrap-up. -/
private def cases : List Input := [{}, { stop := some .turnBudget }]

/-- The family keeps covering both arms, so recording a stop cannot silently
become recording it for every run. -/
theorem cases_cover_both_endings :
    cases.any (·.stop.isNone) && cases.any (fun input => input.stop.isSome) := by
  decide

/-- A run the budget cut short is told apart from one that answered: the two
cases land on different reasons. -/
theorem cases_cover_the_recorded_stop :
    (cases.map resolve).any (·.reason.isNone) &&
      (cases.map resolve).any (fun observation => observation.reason.isSome) := by
  decide

@[conformance_family]
def reason : Conformance.Family Input Observation := ⟨cases, resolve⟩

end Conformance.RequestEnd

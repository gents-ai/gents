import Proofs.Conformance.ContractCases.RenderedCapture
import Proofs.Conformance.Family

namespace Conformance.CompletionWrapUp

open Conformance.ContractCases

deriving instance Lean.ToJson for CaptureScopeKind

/-- The wrap-up turn spends the budget's last turn asking the run to report
what it did, which a loop with one fixed purpose has nothing to report for. -/
def wrapUpAtLimit : CaptureScopeKind → Bool
  | .inference => true
  | _ => false

@[conformance_family]
def summaryAtLimit : Conformance.Family CaptureScopeKind Bool :=
  ⟨allCaptureScopeKinds, wrapUpAtLimit⟩

/-- Every loop kind is a case, so no kind escapes the decision. -/
theorem cases_cover_every_scope :
    summaryAtLimit.inputs = allCaptureScopeKinds := rfl

/-- Only the request's own loop is offered a wrap-up turn. -/
theorem wrap_up_is_offered_only_to_the_requests_own_loop :
    allCaptureScopeKinds.filter wrapUpAtLimit = [.inference] := by decide

end Conformance.CompletionWrapUp

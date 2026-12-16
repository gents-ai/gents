import Proofs.Runtime.CompletionBudget
import Proofs.Conformance.Family

namespace Conformance.CompletionBudget

open _root_.CompletionBudget

private def execution : Input := ⟨none, 1_000, .execution, none⟩

/-- The ceiling `gents-inference` resolves for an agent that configures none. -/
private def builtinCeiling : Nat := 1_000

def cases : List Input :=
  [⟨none, builtinCeiling, .default, none⟩,
   execution,
   ⟨none, builtinCeiling, .builder, none⟩,
   ⟨none, 1, .default, none⟩,
   ⟨some 5, builtinCeiling, .execution, none⟩,
   ⟨some 1, builtinCeiling, .default, none⟩,
   ⟨some 1_000, builtinCeiling, .default, none⟩,
   ⟨some 1_001, builtinCeiling, .default, none⟩,
   ⟨some 5, 5, .execution, none⟩,
   ⟨some 5, 4, .execution, none⟩,
   ⟨some 1_000_000, builtinCeiling, .builder, none⟩,
   ⟨some 2, 3, .default, none⟩,
   ⟨some 2, 1, .execution, none⟩,
   ⟨some 0, builtinCeiling, .default, none⟩,
   ⟨some 0, 1, .execution, none⟩,
   -- A pin the first claim wrote, resolved in place of the request's live
   -- `max_turns`, including one the live ceiling no longer reaches.
   ⟨some 3, builtinCeiling, .default, some 3⟩,
   ⟨none, builtinCeiling, .execution, some 7⟩,
   ⟨some 9, builtinCeiling, .default, some 2⟩,
   ⟨some 5, 4, .execution, some 4⟩,
   ⟨none, 2, .default, some 5⟩,
   ⟨some 0, builtinCeiling, .default, some 1⟩,
   ⟨none, builtinCeiling, .default, some 0⟩]

/-- The cases reach all four provenances and the refusal, so the family cannot
silently stop covering a branch of the owner. -/
theorem cases_cover_every_outcome :
    let results := cases.map _root_.CompletionBudget.resolve
    ([Provenance.request, .execution, .builder, .default].all fun provenance =>
        results.any fun result => result.provenance == provenance && !result.refused) ∧
      results.any (·.refused) := by
  decide

/-- The cases include a pinned request whose live `max_turns` asks for more, so
the family keeps covering the redrive the pin exists for. -/
theorem cases_cover_a_pin_wider_than_the_live_request :
    cases.any fun input => input.pinned.isSome && input.requested != input.pinned := by
  decide

@[conformance_family]
def turnBudget : Conformance.Family Input Observation :=
  ⟨cases, _root_.CompletionBudget.resolve⟩

end Conformance.CompletionBudget

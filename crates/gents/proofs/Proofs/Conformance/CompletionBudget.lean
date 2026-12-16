import Proofs.Runtime.CompletionBudget
import Proofs.Conformance.Family

namespace Conformance.CompletionBudget

open _root_.CompletionBudget

private def execution : Input := ⟨none, 1_000, .execution⟩

/-- The ceiling `gents-inference` resolves for an agent that configures none. -/
private def builtinCeiling : Nat := 1_000

def cases : List Input :=
  [⟨none, builtinCeiling, .default⟩,
   execution,
   ⟨none, builtinCeiling, .builder⟩,
   ⟨none, 1, .default⟩,
   ⟨some 5, builtinCeiling, .execution⟩,
   ⟨some 1, builtinCeiling, .default⟩,
   ⟨some 1_000, builtinCeiling, .default⟩,
   ⟨some 1_001, builtinCeiling, .default⟩,
   ⟨some 5, 5, .execution⟩,
   ⟨some 5, 4, .execution⟩,
   ⟨some 1_000_000, builtinCeiling, .builder⟩,
   ⟨some 2, 3, .default⟩,
   ⟨some 2, 1, .execution⟩,
   ⟨some 0, builtinCeiling, .default⟩,
   ⟨some 0, 1, .execution⟩]

/-- The cases reach all four provenances and the refusal, so the family cannot
silently stop covering a branch of the owner. -/
theorem cases_cover_every_outcome :
    let results := cases.map _root_.CompletionBudget.resolve
    ([Provenance.request, .execution, .builder, .default].all fun provenance =>
        results.any fun result => result.provenance == provenance && !result.refused) ∧
      results.any (·.refused) := by
  decide

@[conformance_family]
def turnBudget : Conformance.Family Input Observation :=
  ⟨cases, _root_.CompletionBudget.resolve⟩

end Conformance.CompletionBudget

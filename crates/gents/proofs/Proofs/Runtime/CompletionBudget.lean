import Lean

namespace CompletionBudget
open Lean

/-- Where a run's enforced turn budget came from. A request's `max_turns` is a
narrowing hint, so `request` never outranks the values configured on the agent. -/
inductive Provenance where
  | request
  /-- The `max_turns` of the agent's InferenceExecution document. -/
  | execution
  /-- A static builder's override, for an agent with no configuration documents. -/
  | builder
  /-- The built-in limit of an agent that configures none. -/
  | default
  deriving BEq, Repr, DecidableEq, ToJson

structure Input where
  /-- The request's `max_turns`; absence inherits the agent's ceiling. -/
  requested : Option Nat
  /-- The agent's resolved ceiling. -/
  ceiling : Nat
  /-- How that ceiling was set, which the enforced budget reports when it is
  the effective one. -/
  ceilingProvenance : Provenance := .default
  deriving ToJson

structure Observation where
  /-- The turns the run is enforced under. -/
  budget : Nat
  provenance : Provenance
  /-- The request asked for a budget no dispatch fits in, so admission refuses
  the request rather than running nothing. -/
  refused : Bool
  deriving ToJson

/-- The turn budget one request runs under: absence inherits the ceiling, a
lower value narrows it, a higher value is clamped because the ceiling is a
ceiling and not a default, and zero is refused because a budget of no turn
admits no dispatch and would end every request before its first call. -/
def resolve (input : Input) : Observation :=
  match input.requested with
  | none => ⟨input.ceiling, input.ceilingProvenance, false⟩
  | some requested =>
      if requested = 0 then ⟨0, .request, true⟩
      else if requested ≤ input.ceiling then ⟨requested, .request, false⟩
      else ⟨input.ceiling, input.ceilingProvenance, false⟩

/-- An enforced budget is never wider than the agent's ceiling, so no request can
grant itself more turns than its agent configures. -/
theorem resolve_never_exceeds_the_ceiling (input : Input) :
    (resolve input).budget ≤ input.ceiling := by
  unfold resolve
  split
  · exact Nat.le_refl _
  · split
    · exact Nat.zero_le _
    · split
      · assumption
      · exact Nat.le_refl _

/-- Every resolvable budget admits at least one dispatch, and the only budget
that admits none is refused rather than enforced. -/
theorem resolve_admits_a_turn (requested : Option Nat) (ceiling : Nat)
    (provenance : Provenance) (positive : 0 < ceiling) :
    0 < (resolve ⟨requested, ceiling, provenance⟩).budget ∨
      (resolve ⟨requested, ceiling, provenance⟩).refused := by
  unfold resolve
  split
  · exact Or.inl positive
  · split
    · exact Or.inr rfl
    · split
      · rename_i nonzero _
        exact Or.inl (Nat.pos_of_ne_zero nonzero)
      · exact Or.inl positive

/-- A request below the ceiling is the budget and the reason, so `sessions show`
can attribute a short run to the caller. -/
theorem resolve_honors_a_narrowing_request (input : Input) (requested : Nat)
    (configured : input.requested = some requested) (positive : 0 < requested)
    (narrowing : requested ≤ input.ceiling) :
    (resolve input).budget = requested ∧ (resolve input).provenance = .request ∧
      (resolve input).refused = false := by
  have nonzero : ¬ requested = 0 := Nat.pos_iff_ne_zero.mp positive
  simp [resolve, configured, nonzero, narrowing]

/-- A request above the ceiling keeps the ceiling's value and provenance, so the
enforced budget and the report of where it came from agree. -/
theorem resolve_clamps_a_widening_request (input : Input) (requested : Nat)
    (configured : input.requested = some requested) (widening : input.ceiling < requested) :
    (resolve input).budget = input.ceiling ∧
      (resolve input).provenance = input.ceilingProvenance ∧
      (resolve input).refused = false := by
  have nonzero : ¬ requested = 0 := by omega
  have notNarrowing : ¬ requested ≤ input.ceiling := by omega
  simp [resolve, configured, nonzero, notNarrowing]

end CompletionBudget

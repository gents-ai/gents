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
  /-- The turns the request's first claim pinned. A later claim reads this value
  instead of re-resolving the request's `max_turns`, so an agent ceiling that
  rose after the claim cannot widen a budget the run already ran under. -/
  pinned : Option Nat := none
  deriving ToJson

structure Observation where
  /-- The turns the run is enforced under. -/
  budget : Nat
  provenance : Provenance
  /-- The request asked for a budget no dispatch fits in, so admission refuses
  the request rather than running nothing. -/
  refused : Bool
  deriving ToJson

/-- The budget one turn request runs under once its `max_turns` is known:
absence inherits the ceiling, a lower value narrows it, a higher value is
clamped because the ceiling is a ceiling and not a default, and zero is refused
because a budget of no turn admits no dispatch and would end every request
before its first call. -/
def resolveRequested (requested : Option Nat) (ceiling : Nat)
    (ceilingProvenance : Provenance) : Observation :=
  match requested with
  | none => ⟨ceiling, ceilingProvenance, false⟩
  | some requested =>
      if requested = 0 then ⟨0, .request, true⟩
      else if requested ≤ ceiling then ⟨requested, .request, false⟩
      else ⟨ceiling, ceilingProvenance, false⟩

/-- The turn budget one request runs under. A claim's pin, when one was written,
is the budget a redrive enforces: resolving it again against a ceiling that
moved would dispatch past the value the run was admitted under. Only an
unpinned request resolves its `max_turns`. -/
def resolve (input : Input) : Observation :=
  match input.pinned with
  | none => resolveRequested input.requested input.ceiling input.ceilingProvenance
  | some pinned =>
      if pinned = 0 then ⟨0, .request, true⟩
      else
        ⟨pinned, if input.requested = some pinned then .request else input.ceilingProvenance,
          false⟩

/-- A claim's pin is the budget its redrive enforces, so the turns a run was
admitted under survive a ceiling that rose between claims. -/
theorem resolve_enforces_the_pin (input : Input) (pinned : Nat)
    (claimed : input.pinned = some pinned) (positive : 0 < pinned) :
    (resolve input).budget = pinned ∧ (resolve input).refused = false := by
  have nonzero : ¬ pinned = 0 := Nat.pos_iff_ne_zero.mp positive
  simp [resolve, claimed, nonzero]

/-- What the request currently asks for cannot change a budget a claim already
pinned, so a redrive of one request enforces one set of turns. -/
theorem resolve_ignores_the_live_request_when_pinned (input : Input) (live : Option Nat)
    (pinned : input.pinned.isSome = true) :
    (resolve { input with requested := live }).budget = (resolve input).budget := by
  obtain ⟨value, claimed⟩ := Option.isSome_iff_exists.mp pinned
  unfold resolve
  simp only [claimed]
  split <;> rfl

/-- A pin the request itself asked for is attributed to the request, and a pin
the ceiling clamped is attributed to the ceiling, so a short run names the knob
that set its budget. -/
theorem resolve_names_the_knob_that_set_the_pin (input : Input) (pinned : Nat)
    (claimed : input.pinned = some pinned) (positive : 0 < pinned) :
    (resolve input).provenance =
      (if input.requested = some pinned then .request else input.ceilingProvenance) := by
  have nonzero : ¬ pinned = 0 := Nat.pos_iff_ne_zero.mp positive
  simp [resolve, claimed, nonzero]

/-- An enforced budget is never wider than the agent's ceiling, so no request can
grant itself more turns than its agent configures. -/
theorem resolve_never_exceeds_the_ceiling (input : Input) (pinnedFits : ∀ pinned,
    input.pinned = some pinned → pinned ≤ input.ceiling) :
    (resolve input).budget ≤ input.ceiling := by
  obtain ⟨requested, ceiling, provenance, pinned⟩ := input
  unfold resolve resolveRequested
  cases pinned with
  | some pinned =>
      dsimp only
      split
      · exact Nat.zero_le _
      · exact pinnedFits pinned rfl
  | none =>
      dsimp only
      split
      · exact Nat.le_refl _
      · split
        · exact Nat.zero_le _
        · split
          · assumption
          · exact Nat.le_refl _

/-- Every resolvable budget admits at least one dispatch, and the only budget
that admits none is refused rather than enforced. -/
theorem resolve_admits_a_turn (requested pinned : Option Nat) (ceiling : Nat)
    (provenance : Provenance) (positive : 0 < ceiling) :
    0 < (resolve ⟨requested, ceiling, provenance, pinned⟩).budget ∨
      (resolve ⟨requested, ceiling, provenance, pinned⟩).refused := by
  unfold resolve resolveRequested
  cases pinned with
  | some pinned =>
      dsimp only
      split
      · exact Or.inr rfl
      · split <;> rename_i nonzero _ <;> exact Or.inl (Nat.pos_of_ne_zero nonzero)
  | none =>
      dsimp only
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
    (unpinned : input.pinned = none) (configured : input.requested = some requested)
    (positive : 0 < requested) (narrowing : requested ≤ input.ceiling) :
    (resolve input).budget = requested ∧ (resolve input).provenance = .request ∧
      (resolve input).refused = false := by
  have nonzero : ¬ requested = 0 := Nat.pos_iff_ne_zero.mp positive
  simp [resolve, resolveRequested, unpinned, configured, nonzero, narrowing]

/-- A request above the ceiling keeps the ceiling's value and provenance, so the
enforced budget and the report of where it came from agree. -/
theorem resolve_clamps_a_widening_request (input : Input) (requested : Nat)
    (unpinned : input.pinned = none) (configured : input.requested = some requested)
    (widening : input.ceiling < requested) :
    (resolve input).budget = input.ceiling ∧
      (resolve input).provenance = input.ceilingProvenance ∧
      (resolve input).refused = false := by
  have nonzero : ¬ requested = 0 := by omega
  have notNarrowing : ¬ requested ≤ input.ceiling := by omega
  simp [resolve, resolveRequested, unpinned, configured, nonzero, notNarrowing]

end CompletionBudget

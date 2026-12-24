import Proofs.Documents.Configuration

/-! The `thinking_level` a Google AI Ultra request carries for the reasoning
effort Gents selected. -/
namespace PromptAssembly.GoogleThinking

open Configuration

/-- A `thinking_level` value the Interactions API accepts, lowest first. -/
inductive Level where
  | minimal | low | medium | high | xhigh
  deriving DecidableEq, Repr

def Level.wireName : Level → String
  | .minimal => "minimal"
  | .low => "low"
  | .medium => "medium"
  | .high => "high"
  | .xhigh => "xhigh"

def Level.rank : Level → Nat
  | .minimal => 0
  | .low => 1
  | .medium => 2
  | .high => 3
  | .xhigh => 4

def Level.ofRank : Nat → Level
  | 0 => .minimal
  | 1 => .low
  | 2 => .medium
  | 3 => .high
  | _ => .xhigh

/-- The levels a model accepts: every level from `lowest` to `highest`. -/
structure Support where
  lowest : Level
  highest : Level
  deriving DecidableEq, Repr

/-- The plan's models. External premise: the Google AI Ultra plan endpoint
lists no models; Google's partner specification fixes them. -/
inductive Model where
  | hydrogen | neon | carbon | flashLite | helium
  deriving DecidableEq, Repr

def Model.id : Model → String
  | .hydrogen => "gemini-4-hydrogen"
  | .neon => "gemini-4-neon"
  | .carbon => "gemini-4-carbon"
  | .flashLite => "gemini-3.5-flash-lite"
  | .helium => "gemini-helium"

def Model.all : List Model := [.hydrogen, .neon, .carbon, .flashLite, .helium]

/-- External premise: Google's partner specification and thinking guide give
Hydrogen and Neon `low` to `xhigh`, Carbon `low` to `high`, Flash-Lite `minimal`
to `high` and Helium `minimal` to `xhigh`. -/
def Model.support : Model → Support
  | .hydrogen | .neon => ⟨.low, .xhigh⟩
  | .carbon => ⟨.low, .high⟩
  | .flashLite => ⟨.minimal, .high⟩
  | .helium => ⟨.minimal, .xhigh⟩

/-- A model outside the catalog is held to the Gemini 4 range. -/
def supportOf (model : String) : Support :=
  match Model.all.find? (·.id == model) with
  | some known => known.support
  | none => ⟨.low, .xhigh⟩

/-- The level each effort asks for; `max` and `ultra` ask for the highest. -/
def requestedRank : ReasoningEffort → Option Nat
  | .none => none
  | .minimal => some 0
  | .low => some 1
  | .medium => some 2
  | .high => some 3
  | .xhigh | .max | .ultra => some 4

/-- `none` leaves `thinking_level` out, so the model's default applies (Gemini 4
cannot turn thinking off); any other effort becomes the nearest level the model
accepts. -/
def clamp (support : Support) (effort : ReasoningEffort) : Option Level :=
  (requestedRank effort).map fun rank =>
    Level.ofRank (min (max rank support.lowest.rank) support.highest.rank)

def thinkingLevel (model : String) (effort : ReasoningEffort) : Option Level :=
  clamp (supportOf model) effort

def efforts : List ReasoningEffort :=
  [.none, .minimal, .low, .medium, .high, .xhigh, .max, .ultra]

theorem no_effort_sends_no_level (support : Support) : clamp support .none = none := rfl

theorem max_and_ultra_ask_for_the_highest_level (support : Support) :
    clamp support .max = clamp support .xhigh ∧ clamp support .ultra = clamp support .xhigh :=
  ⟨rfl, rfl⟩

/-- Whatever the effort, the level sent is one the model accepts. -/
theorem the_level_is_one_the_model_accepts (model : Model) (effort : ReasoningEffort) :
    (clamp model.support effort).all (fun level =>
      model.support.lowest.rank ≤ level.rank && level.rank ≤ model.support.highest.rank) := by
  cases model <;> cases effort <;> decide

/-- An effort the model accepts is sent unchanged. -/
theorem an_accepted_effort_is_sent_as_asked (model : Model) (effort : ReasoningEffort) :
    (requestedRank effort).all (fun rank =>
      !(model.support.lowest.rank ≤ rank && rank ≤ model.support.highest.rank) ||
        (clamp model.support effort).map Level.rank == some rank) := by
  cases model <;> cases effort <;> decide

/-- A higher effort never sends a lower level. -/
theorem a_higher_effort_sends_no_lower_level (model : Model) (lower higher : ReasoningEffort) :
    (requestedRank lower).all (fun l => (requestedRank higher).all (fun h =>
      !(l ≤ h) || ((clamp model.support lower).map Level.rank).getD 0 ≤
        ((clamp model.support higher).map Level.rank).getD 0)) := by
  cases model <;> cases lower <;> cases higher <;> decide

end PromptAssembly.GoogleThinking

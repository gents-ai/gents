import Proofs.Runtime.TurnProgress
import Proofs.Conformance.Family

namespace Conformance.TurnProgress

open Lean

/-- One turn of the streak: the prints the previous turn made, the prints this
turn makes, and whether it committed to the request's state. -/
structure Turn where
  previous : List Runtime.TurnProgress.Print := []
  calls : List Runtime.TurnProgress.Print := []
  committed : Bool := false
  deriving ToJson

private def read (arguments result : String) : Runtime.TurnProgress.Print :=
  ⟨"read", arguments, result⟩

private def firstRead : List Runtime.TurnProgress.Print := [read "{\"path\":\"a\"}" "1"]

private def progressedTurn : Turn :=
  { previous := firstRead, calls := [read "{\"path\":\"a\"}" "2"] }

private def repeatedTurn : Turn := { previous := firstRead, calls := firstRead }

/-- The turns whose progress decision the family pins: a fresh call, a repeat of
the previous turn's call as it returned then, the same call after the tool's
result changed, a repeat the turn committed beside, a new argument, a batch with
one new call, and a turn that called nothing. -/
private def turns : List Turn :=
  [{ calls := firstRead },
   repeatedTurn,
   progressedTurn,
   { repeatedTurn with committed := true },
   { previous := firstRead, calls := [read "{\"path\":\"b\"}" "1"] },
   { previous := firstRead, calls := firstRead ++ [read "{\"path\":\"b\"}" "1"] },
   { previous := firstRead }]

/-- The streak's progress rule on those turns: what a turn must do for the loop
to count it as progress rather than as one more turn without any. -/
@[conformance_family]
def streak : Conformance.Family Turn Bool where
  inputs := turns
  model := fun turn => Runtime.TurnProgress.progressed turn.previous turn.calls turn.committed

/-- A turn that committed to the request's state made progress whatever its
calls returned, so the changed-result rule only ever adds progress and never
takes a committing turn for one without any. -/
theorem committed_turns_always_progress (previous calls : List Runtime.TurnProgress.Print) :
    Runtime.TurnProgress.progressed previous calls true = true := rfl

end Conformance.TurnProgress

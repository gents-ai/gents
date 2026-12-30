import Proofs.Runtime.TurnProgress
import Proofs.Conformance.Family

namespace Conformance.TurnProgress

open Lean

/-- A run of provider turns: whether the context was reduced before the turn, the
calls it made and whether it committed to the request's state. -/
structure Turn where
  calls : List Runtime.TurnProgress.Print := []
  committed : Bool := false
  millis : Nat := 0
  limit : Option Nat := none
  reduced : Bool := false
  deriving ToJson

/-- What the loop acts on after a turn: the streak, whether a reminder or a
nudge is due, and whether the request ends. -/
structure Step where
  without : Nat
  reminded : Bool
  nudged : Bool
  stopped : Bool
  out_of_reads : Bool
  deriving ToJson

private def call (tool arguments result : String) : Runtime.TurnProgress.Print :=
  { tool := tool, arguments := arguments, result := result }

private def read (name : String) (result : String := "1") : List Runtime.TurnProgress.Print :=
  [call "read" s!"\{\"path\":\"{name}\"}" result]

private def reads (names : List String) : List Turn :=
  names.map fun name => { calls := read name }

private def write : Turn :=
  { calls := [{ call "edit" "{}" "ok" with writes := true }] }

private def waiting (millis : Nat) : Turn :=
  { calls := [call "bash" "sleep" "done"], millis := millis }

private def rereads (rounds : Nat) (names : List String) : List Turn :=
  (List.range rounds).flatMap fun round =>
    (reads names).mapIdx fun index turn => { turn with reduced := round > 0 && index == 0 }

private def silent (count : Nat) : List Turn := List.replicate count { calls := [] }

private def many (count : Nat) : Turn :=
  { calls := (List.range count).map fun index => call "read" (toString index) "x" }

private def limitedReads (limit : Option Nat) (names : List String) : List Turn :=
  (reads names).map fun turn => { turn with limit := limit }

private def limitedWrite (limit : Option Nat) : Turn :=
  { write with limit := limit }

/-- Runs of turns whose decisions the family pins: an identical call repeated,
an alternation, a call whose result changed, a write and a commit in the middle
of a run, re-reads after context reductions with and without a write-within
limit, a layout-only difference, long waits under and past the cap, turns
that called nothing, and enough calls without a write to be nudged. -/
private def runs : List (List Turn) :=
  [reads ["a", "a", "a", "a", "a", "a", "a"],
   reads ["a", "b", "a", "b", "a", "b", "a", "b"],
   reads ["a", "b", "c", "a", "b", "c", "a", "b", "c"],
   [{ calls := read "a" "1" }, { calls := read "a" "2" }, { calls := read "a" "3" }],
   reads ["a", "a", "a", "a"] ++ [write] ++ reads ["a", "a", "a"],
   reads ["a", "a", "a"] ++ [{ committed := true }] ++ reads ["a", "a"],
   [{ calls := read "a" "x  y\n z" }, { calls := read "a" "x y z" },
    { calls := read "a" " x y z " }, { calls := read "a" "x y z" }],
   [{ calls := read "a" }] ++ List.replicate 4 (waiting 60000),
   [{ calls := [call "bash" "sleep" "done"] }] ++ List.replicate 4 (waiting 59999),
   [waiting 900000, waiting 900000, waiting 900000, waiting 900000, waiting 900000],
   silent 7,
   [many 149, many 1, many 150, many 1],
   limitedReads none ["a", "b", "c", "d", "e", "f", "g"],
   limitedReads (some 3) ["a", "b", "c", "d", "e", "f", "g"],
   limitedReads (some 3) ["a", "b"] ++ [limitedWrite (some 3)] ++
     limitedReads (some 3) ["c", "d", "e", "f"],
   rereads 2 ["a", "b", "c", "d", "e", "f", "g"],
   rereads 8 ["a", "b"],
   rereads 5 ["a"] ++ [write] ++ rereads 2 ["a"],
   reads ["a", "a", "a", "a", "a", "a"] ++ [{ calls := read "a", reduced := true }] ++
     reads ["a", "a", "a", "a", "a", "a"],
   (rereads 4 ["a", "b"]).map fun turn => { turn with limit := some 3 }]

/-- The streak's decisions after every turn of those runs: what the loop does
with a turn that repeats, waits, writes or runs on without a write. -/
@[conformance_family]
def streak : Conformance.Family (List Turn) (List Step) where
  inputs := runs
  model := fun turns =>
    (turns.foldl (fun (acc : Runtime.TurnProgress.Streak × List Step) turn =>
      let before := if turn.reduced then acc.1.reduce else acc.1
      let next := before.record turn.limit turn.calls turn.committed turn.millis
      (next, acc.2 ++ [⟨next.without, next.reminded, next.nudged, next.stopped,
        next.outOfReads turn.limit⟩]))
      (Runtime.TurnProgress.Streak.start, [])).2

end Conformance.TurnProgress

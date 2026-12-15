import Lean

namespace Runtime.TurnProgress
open Lean

/-- One provider turn as the loop observed it: the tool it called, with its
argument text and the text the call returned. A turn's prose is not a print, so
rewording what the model says never makes a turn count as progress. -/
structure Print where
  tool : String
  arguments : String
  result : String
  deriving BEq, Repr, DecidableEq, ToJson

/-- Consecutive provider turns without progress after which the loop ends the
request. Premise: three turns that only re-read what the previous turn already
read predict more re-reading rather than a result, and the Goal owner pauses on
the same threshold (`GoalProgress.noProgressLimit`). -/
def noProgressLimit : Nat := 3

/-- A turn made progress when it committed something to the request's state or
staged the tools it uses, or called something the previous turn had not: a call
repeats only when its tool, its arguments and its result all match. A turn that
re-reads a source whose content changed made progress, so polling a job that is
advancing cannot be mistaken for re-reading a still one. -/
def progressed (previous : List Print) (calls : List Print) (committed : Bool) : Bool :=
  committed || calls.any fun call => !previous.contains call

/-- The streak the loop carries across turns: the prints of the turn just
finished and how many turns in a row made no progress. -/
structure Streak where
  previous : List Print := []
  without : Nat := 0
  deriving BEq, Repr

def Streak.start : Streak := {}

def Streak.record (s : Streak) (calls : List Print) (committed : Bool) : Streak :=
  if progressed s.previous calls committed then ⟨calls, 0⟩ else ⟨calls, s.without + 1⟩

def Streak.stopped (s : Streak) : Bool := noProgressLimit ≤ s.without

/-- A turn that made progress clears the streak, so only an unbroken run of
turns without progress can end the request. -/
theorem record_progress_clears (s : Streak) (calls : List Print) (committed : Bool) :
    (progressed s.previous calls committed = true) →
      (s.record calls committed).without = 0 := by
  intro progress
  simp [Streak.record, progress]

/-- A turn without progress advances the streak by exactly one, so no turn can
skip the limit. -/
theorem record_no_progress_succ (s : Streak) (calls : List Print) (committed : Bool) :
    (progressed s.previous calls committed = false) →
      (s.record calls committed).without = s.without + 1 := by
  intro noProgress
  simp [Streak.record, noProgress]

theorem started_is_not_stopped : Streak.start.stopped = false := by decide

end Runtime.TurnProgress

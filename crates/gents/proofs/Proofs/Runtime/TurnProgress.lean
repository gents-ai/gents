import Lean

namespace Runtime.TurnProgress
open Lean

/-- One tool call as the loop observed it: the tool, its argument text, the text
it returned, and whether the tool writes. A turn's prose
is not a print, so rewording what the model says never counts as progress. -/
structure Print where
  tool : String
  arguments : String
  result : String
  writes : Bool := false
  deriving BEq, Repr, DecidableEq, ToJson

/-- Consecutive repeating turns after which the loop reminds the model. Premise:
three turns that only repeat earlier calls predict more of the same rather than
a result, and the Goal owner pauses on the same threshold
(`GoalProgress.noProgressLimit`). -/
def noProgressLimit : Nat := 3

/-- The loop ends the request only after twice the reminder limit, so the model
has `noProgressLimit` turns to act on the reminder first. -/
def stopLimit : Nat := 2 * noProgressLimit

/-- Premise: real read loops repeat a call after 50 to 200 other calls, so the
memory of earlier calls must span far more than a few turns. -/
def seenLimit : Nat := 512

/-- Premise: a turn whose calls ran this long is waiting on a process, not
re-reading; a minute is longer than any read. -/
def waitingMillis : Nat := 60000

/-- Premise: an agent that waits longer than half an hour without any write has
stopped waiting for something real. -/
def waitingCapMillis : Nat := 1800000

/-- Premise: 150 calls without a write is far past a normal investigation, so a
nudge to write or say what blocks is due. -/
def nudgeEvery : Nat := 150

/-- Premise: whitespace layout in arguments or results is volatile output
formatting, so calls that differ only in it are the same call. -/
def canonicalText (text : String) : String :=
  " ".intercalate ((text.split fun c => c == ' ' || c == '\t' || c == '\r' || c == '\n').filter (· ≠ ""))

/-- What identifies a call: its tool, arguments and result, canonicalized. -/
def Print.key (print : Print) : Print :=
  { tool := print.tool, arguments := canonicalText print.arguments, result := canonicalText print.result }

/-- The streak the loop carries across turns: the keys of the calls seen since
the last progress (a write or a commit), the turns in a row that repeated them,
the waiting spent, the calls made without a write, and whether the last turn
reached a reminder or a nudge. -/
structure Streak where
  seen : List Print := []
  without : Nat := 0
  waited : Nat := 0
  calls : Nat := 0
  reminded : Bool := false
  nudged : Bool := false
  deriving BEq, Repr

def Streak.start : Streak := {}

def addSeen (seen : List Print) (keys : List Print) : List Print :=
  let all := keys.foldl (fun acc key => if acc.contains key then acc else acc ++ [key]) seen
  all.drop (all.length - seenLimit)

/-- A turn repeats when every call it made is already among the calls seen since
the last progress. A re-read whose content changed is a new call, so polling a
job that is advancing is never a repeat. -/
def repeats (seen : List Print) (calls : List Print) : Bool :=
  calls.all fun call => seen.contains call.key

/-- `millis` is the wall time the turn's calls ran together. -/
def Streak.record (s : Streak) (calls : List Print) (committed : Bool) (millis : Nat) : Streak :=
  if committed || calls.any (·.writes) then {}
  else
    let repeating := repeats s.seen calls
    let waiting := repeating && waitingMillis ≤ millis && s.waited + millis ≤ waitingCapMillis
    let without := if !repeating then 0 else if waiting then s.without else s.without + 1
    let total := s.calls + calls.length
    { seen := addSeen s.seen (calls.map Print.key)
      without := without
      waited := if waiting then s.waited + millis else s.waited
      calls := total
      reminded := without == noProgressLimit && without != s.without
      nudged := s.calls / nudgeEvery < total / nudgeEvery }

/-- Only the stop limit ends the request; the reminder and the nudge never do. -/
def Streak.stopped (s : Streak) : Bool := stopLimit ≤ s.without

/-- A turn that wrote or committed clears everything, so only an unbroken run of
repeating turns can end the request. -/
theorem record_progress_clears (s : Streak) (calls : List Print) (committed : Bool) (millis : Nat)
    (progress : (committed || calls.any (·.writes)) = true) :
    s.record calls committed millis = Streak.start := by
  simp [Streak.record, Streak.start, progress]

theorem a_write_resets (s : Streak) (calls : List Print) (call : Print) (millis : Nat)
    (member : call ∈ calls) (writes : call.writes = true) :
    s.record calls false millis = Streak.start := by
  apply record_progress_clears
  simp only [Bool.false_or]
  exact List.any_eq_true.mpr ⟨call, member, writes⟩

/-- A turn that repeats earlier calls without waiting advances the streak by
exactly one, so no turn can skip a limit. -/
theorem record_repeat_succ (s : Streak) (calls : List Print) (committed : Bool) (millis : Nat)
    (noWrite : (committed || calls.any (·.writes)) = false)
    (repeating : repeats s.seen calls = true)
    (notWaiting : (waitingMillis ≤ millis && s.waited + millis ≤ waitingCapMillis) = false) :
    (s.record calls committed millis).without = s.without + 1 := by
  simp [Streak.record, noWrite, repeating] at *
  simp_all

/-- A repeating turn that waited a minute or more, while the waiting since the
last progress stays under the cap, leaves the streak where it was, so it can
never bring the stop. -/
theorem a_waiting_turn_under_the_cap_never_advances (s : Streak) (calls : List Print) (millis : Nat)
    (noWrite : calls.any (·.writes) = false)
    (repeating : repeats s.seen calls = true)
    (long : waitingMillis ≤ millis) (cap : s.waited + millis ≤ waitingCapMillis) :
    (s.record calls false millis).without = s.without := by
  simp [Streak.record, noWrite, repeating, long, cap]

theorem started_is_not_stopped : Streak.start.stopped = false := by decide

private def pause (tool : String) : Print := { tool := tool, arguments := "a", result := "1" }

/-- A loop that alternates between two reads and never writes is reminded on the
third repeating turn and stopped on the sixth. -/
theorem an_alternation_without_a_write_is_reminded_then_stopped :
    let turns := [[pause "a"], [pause "b"], [pause "a"], [pause "b"], [pause "a"],
                  [pause "b"], [pause "a"], [pause "b"]]
    let after (n : Nat) := (turns.take n).foldl (fun s calls => s.record calls false 0) Streak.start
    (after 4).reminded = false ∧ (after 5).reminded = true ∧ (after 7).stopped = false ∧
      (after 8).stopped = true := by
  native_decide

/-- The nudge fires when the calls without a write reach the interval. It is
not an input to `stopped`, so it cannot stop a request. -/
theorem the_nudge_fires_at_the_interval :
    (({ calls := nudgeEvery - 1 } : Streak).record [pause "a"] false 0).nudged = true := by
  native_decide

theorem seen_stays_bounded (seen keys : List Print) : (addSeen seen keys).length ≤ seenLimit := by
  simp [addSeen]
  omega

end Runtime.TurnProgress

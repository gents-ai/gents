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

/-- Premise: a request that needs the same unchanged result again after each of
four context reductions, without writing in between, is cycling. -/
def rereadLimit : Nat := 4

/-- Premise: a turn whose calls ran this long is waiting on a process, not
re-reading; a minute is longer than any read. -/
def waitingMillis : Nat := 60000

/-- Premise: an agent that waits longer than half an hour without any write has
stopped waiting for something real. -/
def waitingCapMillis : Nat := 1800000

/-- Premise: 150 calls without a write is far past a normal investigation, so a
nudge to write or say what blocks is due. -/
def nudgeEvery : Nat := 150

/-- The calls between no-write reminders: the request's own limit when set, else
`nudgeEvery`. -/
def interval (limit : Option Nat) : Nat := limit.getD nudgeEvery

/-- Premise: whitespace layout in arguments or results is volatile output
formatting, so calls that differ only in it are the same call. -/
def canonicalText (text : String) : String :=
  " ".intercalate ((text.split fun c => c == ' ' || c == '\t' || c == '\r' || c == '\n').filter (· ≠ ""))

/-- What identifies a call: its tool, arguments and result, canonicalized. -/
def Print.key (print : Print) : Print :=
  { tool := print.tool, arguments := canonicalText print.arguments, result := canonicalText print.result }

/-- The streak the loop carries across turns: the keys of the calls seen since
the last progress (a write or a commit) whose results the model still has, those
whose results a context reduction took from it (once for each reduction), the
turns in a row that repeated them, the waiting spent, the calls made without a
write, and whether the last turn reached a reminder or a nudge. -/
structure Streak where
  seen : List Print := []
  reduced : List Print := []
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

/-- The calls taken by reductions are kept for this many windows of `seen`, one
for each reduction `rereadLimit` counts. -/
def reducedLimit : Nat := rereadLimit * seenLimit

/-- A turn repeats when the model still has the result of every call it made, or
lost it to `rereadLimit` reductions already. A re-read whose content changed is a
new call, so polling a job that is advancing is never a repeat. -/
def repeats (seen reduced : List Print) (calls : List Print) : Bool :=
  calls.all fun call => seen.contains call.key || rereadLimit ≤ reduced.count call.key

/-- A context reduction replaces earlier results with a summary, so the model has
to make those calls again to work with them: they stop counting as seen. The
streak itself stays, so reductions between the turns of a cycling request cannot
hide it, and the calls without a write still count. -/
def Streak.reduce (s : Streak) : Streak :=
  let all := s.reduced ++ s.seen
  { s with seen := [], reduced := all.drop (all.length - reducedLimit) }

/-- `millis` is the wall time the turn's calls ran together. -/
def Streak.record (s : Streak) (limit : Option Nat) (calls : List Print) (committed : Bool)
    (millis : Nat) : Streak :=
  if committed || calls.any (·.writes) then {}
  else
    let repeating := repeats s.seen s.reduced calls
    let waiting := repeating && waitingMillis ≤ millis && s.waited + millis ≤ waitingCapMillis
    let without := if !repeating then 0 else if waiting then s.without else s.without + 1
    let total := s.calls + calls.length
    { seen := addSeen s.seen (calls.map Print.key)
      reduced := s.reduced
      without := without
      waited := if waiting then s.waited + millis else s.waited
      calls := total
      reminded := without == noProgressLimit && without != s.without
      nudged := s.calls / interval limit < total / interval limit }

/-- Only the stop limit ends the request on repeated calls; the reminder and the
nudge never do. The write-within limit is `outOfReads`, beside it. -/
def Streak.stopped (s : Streak) : Bool := stopLimit ≤ s.without

/-- A request with a write-within limit ends after twice that many calls without
a write; without a limit it never ends this way. -/
def Streak.outOfReads (s : Streak) (limit : Option Nat) : Bool :=
  match limit with
  | some n => decide (0 < n && 2 * n ≤ s.calls)
  | none => false

/-- A turn that wrote or committed clears everything, so only an unbroken run of
repeating turns can end the request. -/
theorem record_progress_clears (s : Streak) (limit : Option Nat) (calls : List Print)
    (committed : Bool) (millis : Nat)
    (progress : (committed || calls.any (·.writes)) = true) :
    s.record limit calls committed millis = Streak.start := by
  simp [Streak.record, Streak.start, progress]

theorem a_write_resets (s : Streak) (limit : Option Nat) (calls : List Print) (call : Print)
    (millis : Nat) (member : call ∈ calls) (writes : call.writes = true) :
    s.record limit calls false millis = Streak.start := by
  apply record_progress_clears
  simp only [Bool.false_or]
  exact List.any_eq_true.mpr ⟨call, member, writes⟩

/-- A turn that repeats earlier calls without waiting advances the streak by
exactly one, so no turn can skip a limit. -/
theorem record_repeat_succ (s : Streak) (limit : Option Nat) (calls : List Print)
    (committed : Bool) (millis : Nat)
    (noWrite : (committed || calls.any (·.writes)) = false)
    (repeating : repeats s.seen s.reduced calls = true)
    (notWaiting : (waitingMillis ≤ millis && s.waited + millis ≤ waitingCapMillis) = false) :
    (s.record limit calls committed millis).without = s.without + 1 := by
  simp [Streak.record, noWrite, repeating] at *
  simp_all

/-- A repeating turn that waited a minute or more, while the waiting since the
last progress stays under the cap, leaves the streak where it was, so it can
never bring the stop. -/
theorem a_waiting_turn_under_the_cap_never_advances (s : Streak) (limit : Option Nat)
    (calls : List Print) (millis : Nat)
    (noWrite : calls.any (·.writes) = false)
    (repeating : repeats s.seen s.reduced calls = true)
    (long : waitingMillis ≤ millis) (cap : s.waited + millis ≤ waitingCapMillis) :
    (s.record limit calls false millis).without = s.without := by
  simp [Streak.record, noWrite, repeating, long, cap]

/-- A reduction never ends the request by itself. -/
theorem a_reduction_keeps_the_streak (s : Streak) : s.reduce.stopped = s.stopped := rfl

/-- A reduction does not refund the calls a write-within limit counts. -/
theorem a_reduction_keeps_the_calls_without_a_write (s : Streak) (limit : Option Nat) :
    s.reduce.outOfReads limit = s.outOfReads limit := rfl

theorem started_is_not_stopped : Streak.start.stopped = false := by decide

private def pause (tool : String) : Print := { tool := tool, arguments := "a", result := "1" }

/-- A loop that alternates between two reads and never writes is reminded on the
third repeating turn and stopped on the sixth. -/
theorem an_alternation_without_a_write_is_reminded_then_stopped :
    let turns := [[pause "a"], [pause "b"], [pause "a"], [pause "b"], [pause "a"],
                  [pause "b"], [pause "a"], [pause "b"]]
    let after (n : Nat) := (turns.take n).foldl (fun s calls => s.record none calls false 0) Streak.start
    (after 4).reminded = false ∧ (after 5).reminded = true ∧ (after 7).stopped = false ∧
      (after 8).stopped = true := by
  native_decide

/-- Reading the same two files after each reduction is progress until
`rereadLimit` reductions have taken them; then every turn repeats and the usual
limit ends the request, whatever reductions come between. -/
theorem rereading_after_reductions_is_bounded :
    let round (s : Streak) := [[pause "a"], [pause "b"]].foldl
      (fun s calls => s.record none calls false 0) s
    let rounds (n : Nat) := (List.range n).foldl (fun s _ => (round s).reduce) Streak.start
    (round (rounds 3)).without = 0 ∧ (round (rounds 4)).without = 2 ∧
      (round (rounds 6)).stopped = true := by
  native_decide

/-- The nudge fires when the calls without a write reach the interval. It is
not an input to `stopped`, so it cannot stop a request. -/
theorem the_nudge_fires_at_the_interval :
    (({ calls := nudgeEvery - 1 } : Streak).record none [pause "a"] false 0).nudged = true := by
  native_decide

/-- Without a write-within limit the end never triggers. -/
theorem unset_never_ends_the_request (s : Streak) : s.outOfReads none = false := by
  simp [Streak.outOfReads]

/-- A write clears the calls counted toward the write-within limit. -/
theorem a_write_clears_out_of_reads (s : Streak) (limit : Option Nat) (calls : List Print)
    (call : Print) (millis : Nat) (member : call ∈ calls) (writes : call.writes = true) :
    (s.record limit calls false millis).outOfReads limit = false := by
  rw [a_write_resets s limit calls call millis member writes]
  cases limit with
  | none => simp [Streak.outOfReads]
  | some n => simp [Streak.outOfReads, Streak.start]; omega

/-- The nudge at the limit fires a turn before the end at twice the limit. -/
theorem the_reminder_comes_before_the_end (s : Streak) (n : Nat) (calls : List Print)
    (committed : Bool) (millis : Nat) (pos : 0 < n)
    (noWrite : (committed || calls.any (·.writes)) = false)
    (before : s.calls < n) (reached : n ≤ s.calls + calls.length)
    (short : s.calls + calls.length < 2 * n) :
    (s.record (some n) calls committed millis).nudged = true ∧
      (s.record (some n) calls committed millis).outOfReads (some n) = false := by
  have hLow : s.calls / n = 0 := Nat.div_eq_of_lt before
  have hHigh : (s.calls + calls.length) / n = 1 := by
    obtain ⟨q, hq, hq'⟩ : ∃ q, s.calls + calls.length = n + q ∧ q = s.calls + calls.length - n :=
      ⟨s.calls + calls.length - n, by omega, rfl⟩
    rw [hq, hq', Nat.add_comm, Nat.add_div_right _ pos]
    have : s.calls + calls.length - n < n := by omega
    rw [Nat.div_eq_of_lt this]
  simp [Streak.record, Streak.outOfReads, interval, noWrite, hLow, hHigh, pos, short]

theorem seen_stays_bounded (seen keys : List Print) : (addSeen seen keys).length ≤ seenLimit := by
  simp [addSeen]
  omega

end Runtime.TurnProgress

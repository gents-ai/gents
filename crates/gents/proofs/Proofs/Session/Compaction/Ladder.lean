/-! # The reduction ladder

A reduction is the model's summary when it fits, else a rung of a digest built
without a model call. Rungs are ordered from the most detailed to the smallest,
which holds only the fixed text. Sizes are the reduced history's estimates, and
a room is a budget less the fixed layers. -/

namespace Compaction.Ladder

/-- What the reducer chose. -/
inductive Choice where
  | summary
  | rung (index : Nat)
  deriving DecidableEq, Repr

/-- The first rung within `target`, else the first within `hard`, else the
smallest one. -/
def chooseRung (target hard : Nat) (rungs : List Nat) : Nat :=
  if rungs.any (· ≤ target) then rungs.findIdx (· ≤ target)
  else if rungs.any (· ≤ hard) then rungs.findIdx (· ≤ hard)
  else rungs.length - 1

/-- `summary` is `none` when the summary call failed or overflowed. -/
def choose (summary : Option Nat) (target hard : Nat) (rungs : List Nat) : Choice :=
  match summary with
  | some size =>
      if size ≤ hard then .summary else .rung (chooseRung target hard rungs)
  | none => .rung (chooseRung target hard rungs)

def chosenSize (summary : Option Nat) (rungs : List Nat) : Choice → Option Nat
  | .summary => summary
  | .rung index => rungs[index]?

private theorem findIdx_fits (room : Nat) (rungs : List Nat)
    (h : rungs.any (· ≤ room) = true) :
    ∃ size, rungs[rungs.findIdx (· ≤ room)]? = some size ∧ size ≤ room := by
  have hlt : rungs.findIdx (· ≤ room) < rungs.length := by
    rw [List.findIdx_lt_length]
    simpa only [List.any_eq_true] using h
  refine ⟨rungs[rungs.findIdx (· ≤ room)], List.getElem?_eq_getElem hlt, ?_⟩
  simpa using List.findIdx_getElem (w := hlt)

/-- Whenever some rung fits the budget, so does the chosen reduction. -/
theorem choose_fits (summary : Option Nat) (target hard : Nat) (rungs : List Nat)
    (htarget : target ≤ hard) (hrung : rungs.any (· ≤ hard) = true) :
    ∃ size, chosenSize summary rungs (choose summary target hard rungs) = some size ∧
      size ≤ hard := by
  have hchosen : ∃ size, rungs[chooseRung target hard rungs]? = some size ∧ size ≤ hard := by
    unfold chooseRung
    by_cases h : rungs.any (· ≤ target) = true
    · rw [if_pos h]
      obtain ⟨size, hget, hle⟩ := findIdx_fits target rungs h
      exact ⟨size, hget, Nat.le_trans hle htarget⟩
    · rw [if_neg h, if_pos hrung]
      exact findIdx_fits hard rungs hrung
  unfold choose
  cases summary with
  | none => simpa [chosenSize] using hchosen
  | some size =>
      by_cases hsize : size ≤ hard
      · exact ⟨size, by simp [hsize, chosenSize], hsize⟩
      · simpa [hsize, chosenSize] using hchosen

/-- What a reducer without the ladder does: the summary or nothing. -/
def summaryOnly (summary : Option Nat) (hard : Nat) : Option Nat :=
  summary.filter (· ≤ hard)

/-- Without the ladder a failed or oversized summary ends a request whose
history can still be reduced. -/
theorem summaryOnly_gives_up_while_reducible :
    summaryOnly none 100 = none ∧ summaryOnly (some 120) 100 = none ∧
      chosenSize none [500, 80, 10] (choose none 50 100 [500, 80, 10]) = some 10 ∧
      chosenSize (some 120) [500, 80] (choose (some 120) 50 100 [500, 80]) = some 80 := by
  decide

structure Case where
  name : String
  summary : Option Nat
  target : Nat
  hard : Nat
  rungs : List Nat
  deriving Repr

def cases : List Case :=
  [ ⟨"fitting-summary-is-kept", some 90, 50, 100, [500, 80, 10]⟩
  , ⟨"oversized-summary-takes-the-first-rung-within-target", some 120, 50, 100, [500, 80, 40, 10]⟩
  , ⟨"failed-summary-takes-the-first-rung-within-target", none, 50, 100, [500, 80, 40, 10]⟩
  , ⟨"no-rung-within-target-takes-the-first-within-budget", none, 50, 100, [500, 90, 80, 60]⟩
  , ⟨"nothing-within-budget-takes-the-smallest", none, 50, 100, [500, 300, 120]⟩ ]

theorem cases_pinned :
    cases.map (fun c => (c.name, choose c.summary c.target c.hard c.rungs)) =
      [ ("fitting-summary-is-kept", .summary)
      , ("oversized-summary-takes-the-first-rung-within-target", .rung 2)
      , ("failed-summary-takes-the-first-rung-within-target", .rung 2)
      , ("no-rung-within-target-takes-the-first-within-budget", .rung 1)
      , ("nothing-within-budget-takes-the-smallest", .rung 2) ] := by
  decide

end Compaction.Ladder

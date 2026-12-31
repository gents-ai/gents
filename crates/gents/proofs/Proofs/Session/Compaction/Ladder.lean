/-! # The reduction ladder

A reduction is the model's summary when it fits, else a rung of a digest built
without a model call. Rungs are ordered from the most detailed to the smallest,
which holds only the fixed text. Sizes are the reduced history's estimates, and
a room is a budget less the fixed layers: `hard` is the whole budget and `roomy`
leaves headroom under it, so the next turn does not reduce again. -/

namespace Compaction.Ladder

/-- What the reducer chose. -/
inductive Choice where
  | summary
  | rung (index : Nat)
  deriving DecidableEq, Repr

/-- The first rung within `target`, else the first within `room`, else the
smallest one. -/
def chooseRung (target room : Nat) (rungs : List Nat) : Nat :=
  if rungs.any (· ≤ target) then rungs.findIdx (· ≤ target)
  else if rungs.any (· ≤ room) then rungs.findIdx (· ≤ room)
  else rungs.length - 1

/-- A summary or a rung with headroom when either has it, else whatever fits the
budget, the summary first. `summary` is `none` when there is no summary. -/
def choose (summary : Option Nat) (target roomy hard : Nat) (rungs : List Nat) : Choice :=
  if summary.any (· ≤ roomy) then .summary
  else if rungs.any (· ≤ roomy) then .rung (chooseRung target roomy rungs)
  else if summary.any (· ≤ hard) then .summary
  else .rung (chooseRung target hard rungs)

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

private theorem chooseRung_fits (target room : Nat) (rungs : List Nat)
    (htarget : target ≤ room) (h : rungs.any (· ≤ room) = true) :
    ∃ size, rungs[chooseRung target room rungs]? = some size ∧ size ≤ room := by
  unfold chooseRung
  by_cases ht : rungs.any (· ≤ target) = true
  · rw [if_pos ht]
    obtain ⟨size, hget, hle⟩ := findIdx_fits target rungs ht
    exact ⟨size, hget, Nat.le_trans hle htarget⟩
  · rw [if_neg ht, if_pos h]
    exact findIdx_fits room rungs h

private theorem summary_fits (summary : Option Nat) (room : Nat)
    (h : summary.any (· ≤ room) = true) : ∃ size, summary = some size ∧ size ≤ room := by
  cases summary with
  | none => simp at h
  | some size => exact ⟨size, rfl, by simpa using h⟩

/-- Whenever a summary or some rung leaves headroom, so does the chosen
reduction. -/
theorem choose_leaves_headroom (summary : Option Nat) (target roomy hard : Nat)
    (rungs : List Nat) (htarget : target ≤ roomy)
    (h : summary.any (· ≤ roomy) = true ∨ rungs.any (· ≤ roomy) = true) :
    ∃ size, chosenSize summary rungs (choose summary target roomy hard rungs) = some size ∧
      size ≤ roomy := by
  unfold choose
  by_cases hs : summary.any (· ≤ roomy) = true
  · rw [if_pos hs]
    exact summary_fits summary roomy hs
  · have hr := h.resolve_left hs
    rw [if_neg hs, if_pos hr]
    exact chooseRung_fits target roomy rungs htarget hr

/-- Whenever some rung fits the budget, so does the chosen reduction. -/
theorem choose_fits (summary : Option Nat) (target roomy hard : Nat) (rungs : List Nat)
    (htarget : target ≤ roomy) (hroomy : roomy ≤ hard) (hrung : rungs.any (· ≤ hard) = true) :
    ∃ size, chosenSize summary rungs (choose summary target roomy hard rungs) = some size ∧
      size ≤ hard := by
  by_cases h : summary.any (· ≤ roomy) = true ∨ rungs.any (· ≤ roomy) = true
  · obtain ⟨size, hget, hle⟩ :=
      choose_leaves_headroom summary target roomy hard rungs htarget h
    exact ⟨size, hget, Nat.le_trans hle hroomy⟩
  · obtain ⟨hs, hr⟩ := not_or.mp h
    unfold choose
    rw [if_neg hs, if_neg hr]
    by_cases hhard : summary.any (· ≤ hard) = true
    · rw [if_pos hhard]
      exact summary_fits summary hard hhard
    · rw [if_neg hhard]
      exact chooseRung_fits target hard rungs (Nat.le_trans htarget hroomy) hrung

/-- What a reducer without the ladder does: the summary or nothing. -/
def summaryOnly (summary : Option Nat) (hard : Nat) : Option Nat :=
  summary.filter (· ≤ hard)

/-- Without the ladder a failed or oversized summary ends a request whose
history can still be reduced. -/
theorem summaryOnly_gives_up_while_reducible :
    summaryOnly none 100 = none ∧ summaryOnly (some 120) 100 = none ∧
      chosenSize none [500, 80, 10] (choose none 50 80 100 [500, 80, 10]) = some 10 ∧
      chosenSize (some 120) [500, 80] (choose (some 120) 50 80 100 [500, 80]) = some 80 := by
  decide

structure Case where
  name : String
  summary : Option Nat
  target : Nat
  roomy : Nat
  hard : Nat
  rungs : List Nat
  deriving Repr

def cases : List Case :=
  [ ⟨"summary-with-headroom-is-kept", some 70, 50, 80, 100, [500, 60, 10]⟩
  , ⟨"summary-without-headroom-gives-way-to-a-rung-with-it", some 90, 50, 80, 100, [500, 70, 60]⟩
  , ⟨"summary-without-headroom-is-kept-when-no-rung-has-it", some 90, 50, 80, 100, [500, 95, 85]⟩
  , ⟨"oversized-summary-takes-the-first-rung-within-target", some 120, 50, 80, 100, [500, 80, 40, 10]⟩
  , ⟨"failed-summary-takes-the-first-rung-within-target", none, 50, 80, 100, [500, 80, 40, 10]⟩
  , ⟨"no-rung-within-target-takes-the-first-with-headroom", none, 50, 80, 100, [500, 90, 75, 60]⟩
  , ⟨"no-rung-with-headroom-takes-the-first-within-budget", none, 50, 80, 100, [500, 95, 85]⟩
  , ⟨"nothing-within-budget-takes-the-smallest", none, 50, 80, 100, [500, 300, 120]⟩ ]

theorem cases_pinned :
    cases.map (fun c => (c.name, choose c.summary c.target c.roomy c.hard c.rungs)) =
      [ ("summary-with-headroom-is-kept", .summary)
      , ("summary-without-headroom-gives-way-to-a-rung-with-it", .rung 1)
      , ("summary-without-headroom-is-kept-when-no-rung-has-it", .summary)
      , ("oversized-summary-takes-the-first-rung-within-target", .rung 2)
      , ("failed-summary-takes-the-first-rung-within-target", .rung 2)
      , ("no-rung-within-target-takes-the-first-with-headroom", .rung 2)
      , ("no-rung-with-headroom-takes-the-first-within-budget", .rung 1)
      , ("nothing-within-budget-takes-the-smallest", .rung 2) ] := by
  decide

end Compaction.Ladder

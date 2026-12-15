import Mathlib.Data.List.Basic
import Mathlib.Tactic.IntervalCases
import Mathlib.Tactic.Linarith

/-! The decimal digits a number is written with determine it, and hold no colon,
so a decimal ends at the colon that follows it. -/

namespace Decimal

private def digitValue (c : Char) : Nat := c.toNat - 48

def decimalValue : List Char → Nat
  | [] => 0
  | c :: cs => digitValue c * 10 ^ cs.length + decimalValue cs

private theorem digit_value (n : Nat) (h : n < 10) :
    digitValue (Nat.digitChar n) = n := by
  interval_cases n <;> decide

private theorem digit_not_colon (n : Nat) (h : n < 10) :
    Nat.digitChar n ≠ ':' := by
  interval_cases n <;> decide

private theorem digits_value (fuel n : Nat) (ds : List Char) (h : n < fuel) :
    decimalValue (Nat.toDigitsCore 10 fuel n ds) =
      n * 10 ^ ds.length + decimalValue ds := by
  induction fuel generalizing n ds with
  | zero => omega
  | succ fuel ih =>
    rw [Nat.toDigitsCore]
    split_ifs with hz
    · simp only [decimalValue, digit_value _ (Nat.mod_lt _ (by omega))]
      have : n % 10 = n := Nat.mod_eq_of_lt (by omega)
      simp [this]
    · rw [ih (n / 10) (Nat.digitChar (n % 10) :: ds) (by omega)]
      simp only [List.length_cons, decimalValue, digit_value _ (Nat.mod_lt _ (by omega)), pow_succ]
      have hn := Nat.mod_add_div n 10
      have hm := congrArg (fun k => k * 10 ^ ds.length) hn
      nlinarith

private theorem digits_no_colon (fuel n : Nat) (ds : List Char)
    (h : ':' ∉ ds) : ':' ∉ Nat.toDigitsCore 10 fuel n ds := by
  induction fuel generalizing n ds with
  | zero => exact h
  | succ fuel ih =>
    simp only [Nat.toDigitsCore]
    split_ifs
    · simp only [List.mem_cons, not_or]
      exact ⟨(digit_not_colon _ (Nat.mod_lt _ (by omega))).symm, h⟩
    · apply ih
      simp only [List.mem_cons, not_or]
      exact ⟨(digit_not_colon _ (Nat.mod_lt _ (by omega))).symm, h⟩

theorem repr_value (n : Nat) : decimalValue (Nat.toDigits 10 n) = n := by
  simpa [Nat.toDigits, decimalValue] using digits_value (n + 1) n [] (by omega)

theorem repr_no_colon (n : Nat) : ':' ∉ Nat.toDigits 10 n := by
  exact digits_no_colon (n + 1) n [] (by simp)

theorem before_colon (xs ys : List Char) (h : ':' ∉ xs) :
    (xs ++ ':' :: ys).takeWhile (· != ':') = xs := by
  rw [List.takeWhile_append_of_pos]
  · simp
  · intro c hc
    simp only [bne_iff_ne]
    intro heq
    subst c
    exact h hc

theorem toString_nat_injective (a b : Nat) (h : toString a = toString b) : a = b := by
  have := congrArg (fun s : String => decimalValue s.data) h
  change decimalValue (Nat.toDigits 10 a) = decimalValue (Nat.toDigits 10 b) at this
  rwa [repr_value, repr_value] at this

end Decimal

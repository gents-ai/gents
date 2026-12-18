import Proofs.Shared.CompletionRetry.State

namespace CompletionRetry.InvalidToolProgress

/-- Request-execution-local accounting in the existing owned completion loop.
`recordDurable` is called only after the outcome has been persisted/threaded.
It does not terminalize a request: exhaustion asks the existing stream error
path and execution lease owner to do so. Assumes serialized dispatch; a stream
containing several calls must check eligibility before each dispatch. The
consecutive-invalid budget limits streaks of invalid, denied, and unknown tool
calls while resetting on valid tool progress (`success`, `ordinaryFailure`, or
`backgroundCompletion`). The allowance is
`InferenceExecution.max_invalid_tool_calls`; this is its value when unset. -/
def defaultLimit : Nat := 8

/-- The limit an execution runs with, from its configured field: unset takes
`default`, a positive value is used as is, and a non-positive one is refused
(`none`), so validation rejects it before any execution starts. Zero is refused
rather than read as "no guard": an allowance of zero is exhausted before the
first call (`zero_allowance_exhausted`), and a repeated-failure limit of zero
admits no bounded state (`RepeatedToolFailure.zero_failure_limit_unbounded`). -/
def configuredLimit (default : Nat) : Option Int → Option Nat
  | none => some default
  | some n => if 0 < n then some n.toNat else none

theorem configuredLimit_positive (default : Nat) (configured : Option Int) (n : Nat)
    (hd : 0 < default) (h : configuredLimit default configured = some n) : 0 < n := by
  cases configured with
  | none => simp [configuredLimit] at h; omega
  | some c =>
      simp only [configuredLimit] at h
      split at h
      · simp at h; omega
      · simp at h

theorem configuredLimit_refuses_zero (default : Nat) :
    configuredLimit default (some 0) = none := rfl

inductive Outcome
  | invalidArguments | policyDenied | unknownTool
  | success | ordinaryFailure | skipped | backgroundCompletion
  deriving DecidableEq, Repr

def invalid : Outcome → Bool
  | .invalidArguments | .policyDenied | .unknownTool => true
  | _ => false

def validProgress : Outcome → Bool
  | .success | .ordinaryFailure | .backgroundCompletion => true
  | _ => false

/-- `limit` is the execution's resolved allowance, fixed for the execution. -/
structure State where
  invalidUsed : Nat := 0
  limit : Nat := defaultLimit
  deriving DecidableEq, Repr

def canDispatch (s : State) : Bool := s.invalidUsed < s.limit

def recordDurable (s : State) (outcome : Outcome) : State :=
  if canDispatch s then
    if invalid outcome then { s with invalidUsed := s.invalidUsed + 1 }
    else if validProgress outcome then { s with invalidUsed := 0 }
    else s
  else s

def exhausted (s : State) : Bool := !canDispatch s

def run (s : State) : List Outcome → State
  | [] => s
  | outcome :: tail => run (recordDurable s outcome) tail

theorem bounded_step (s : State) (o : Outcome) (h : s.invalidUsed ≤ s.limit) :
    (recordDurable s o).invalidUsed ≤ s.limit := by
  unfold recordDurable canDispatch
  split
  · split
    · simp_all; omega
    · split <;> simp_all
  · exact h

theorem limit_fixed (s : State) (o : Outcome) : (recordDurable s o).limit = s.limit := by
  unfold recordDurable
  split
  · split
    · rfl
    · split <;> rfl
  · rfl

theorem bounded_trace (s : State) (outcomes : List Outcome) (h : s.invalidUsed ≤ s.limit) :
    (run s outcomes).invalidUsed ≤ s.limit := by
  induction outcomes generalizing s with
  | nil => exact h
  | cons o tail ih =>
      have := ih _ (by rw [limit_fixed]; exact bounded_step s o h)
      rwa [limit_fixed] at this

theorem valid_resets_streak (s : State) (o : Outcome)
    (h : canDispatch s = true) (hv : validProgress o = true) :
    (recordDurable s o).invalidUsed = 0 := by
  have hni : invalid o = false := by cases o <;> simp_all [validProgress, invalid]
  simp [recordDurable, h, hni, hv]

theorem skipped_stutters (s : State) :
    recordDurable s .skipped = s := by
  unfold recordDurable
  split <;> simp [invalid, validProgress]

theorem terminal_absorbing (s : State) (o : Outcome) (h : exhausted s = true) :
    recordDurable s o = s := by simp_all [exhausted, recordDurable]

theorem invalid_spends_one (s : State) (o : Outcome)
    (h : canDispatch s = true) (hi : invalid o = true) :
    (recordDurable s o).invalidUsed = s.invalidUsed + 1 := by
  simp [recordDurable, h, hi]

theorem invalid_rank_decreases (s : State) (o : Outcome)
    (h : canDispatch s = true) (hi : invalid o = true) :
    s.limit - (recordDurable s o).invalidUsed < s.limit - s.invalidUsed := by
  rw [invalid_spends_one s o h hi]
  simp [canDispatch] at h
  omega

theorem last_invalid_stops (s : State) (o : Outcome) (h : invalid o = true)
    (hl : s.invalidUsed + 1 = s.limit) :
    exhausted (recordDurable s o) = true := by
  have hc : canDispatch s = true := by simp [canDispatch]; omega
  simp [exhausted, canDispatch, invalid_spends_one s o hc h, limit_fixed]
  omega

theorem zero_allowance_exhausted : exhausted { limit := 0 } = true := rfl

theorem eighth_invalid_stops (o : Outcome) (h : invalid o = true) :
    exhausted (recordDurable { invalidUsed := 7 } o) = true :=
  last_invalid_stops _ o h rfl

theorem consecutive_invalids_exhaust (n : Nat) (o : Outcome) (hi : invalid o = true) :
    exhausted (run { invalidUsed := 0, limit := n } (List.replicate n o)) = true := by
  have aux : ∀ k m, k + m = n →
      run { invalidUsed := m, limit := n } (List.replicate k o) =
        { invalidUsed := n, limit := n } := by
    intro k
    induction k with
    | zero =>
        intro m hm
        have : m = n := by omega
        subst this
        rfl
    | succ k ih =>
        intro m hm
        have hc : canDispatch { invalidUsed := m, limit := n } = true := by
          simp [canDispatch]; omega
        simp only [List.replicate_succ, run, recordDurable, hc, hi, ↓reduceIte]
        exact ih (m + 1) (by omega)
  rw [aux n 0 (by omega)]
  simp [exhausted, canDispatch]

theorem eight_invalids_exhaust :
    run {} (List.replicate 8 .invalidArguments) = { invalidUsed := 8 } := by decide

theorem interleaved_valid_never_exhausts :
    exhausted (run {} [.policyDenied, .success, .invalidArguments, .success,
      .unknownTool, .ordinaryFailure, .policyDenied, .backgroundCompletion,
      .invalidArguments, .success, .unknownTool, .success,
      .policyDenied, .success, .invalidArguments]) = false := by decide

end CompletionRetry.InvalidToolProgress

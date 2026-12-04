namespace Proofs.Runtime.RouterRestart

/-!
Router supervision. A router task that fails is restarted alone, after an
exponential backoff; after `maxFailedRestarts` restarts in a row have failed it
is held in the terminal Failed state. The process stays up. A run that lasted
the stable period starts the count again.

The decision is pure: the Rust owner is `router/supervision.rs`
(`RestartLedger::after_failure`). The supervisor loop and its shutdown wait are
Rust plumbing around this decision. Times are milliseconds.
-/

structure Policy where
  base : Nat
  cap : Nat
  stableMs : Nat
  maxFailedRestarts : Nat

/-- The ceiling of the delay after `attempt` consecutive failures: `base`
doubled per attempt, never above `cap`. -/
def ceiling (p : Policy) (attempt : Nat) : Nat :=
  min p.cap (p.base * 2 ^ (attempt - 1))

/-- The delay after `attempt` failures: the ceiling plus up to a quarter of it,
placed by `jitterPermille` (clamped to `0..=1000`), never above the cap. Jitter
only adds delay, so no restart waits less than its ceiling. -/
def delay (p : Policy) (attempt jitterPermille : Nat) : Nat :=
  let c := ceiling p attempt
  min p.cap (c + (c / 4) * min jitterPermille 1000 / 1000)

inductive Decision where
  | after (ms : Nat)
  | failed
  deriving DecidableEq, Repr

/-- The decision for one failed run. A run that lasted the stable period resets
the count; this failure is counted; a count past the limit is terminal.
Returns the count after this failure with the decision. -/
def afterFailure (p : Policy) (consecutive ranForMs jitterPermille : Nat) :
    Nat × Decision :=
  let counted := (if p.stableMs ≤ ranForMs then 0 else consecutive) + 1
  if p.maxFailedRestarts < counted then (counted, .failed)
  else (counted, .after (delay p counted jitterPermille))

theorem ceiling_le_cap (p : Policy) (attempt : Nat) : ceiling p attempt ≤ p.cap :=
  Nat.min_le_left _ _

theorem failed_iff_exhausted (p : Policy) (consecutive ranForMs jitterPermille : Nat) :
    (afterFailure p consecutive ranForMs jitterPermille).2 = .failed ↔
      p.maxFailedRestarts < (if p.stableMs ≤ ranForMs then 0 else consecutive) + 1 := by
  unfold afterFailure
  by_cases h : p.maxFailedRestarts < (if p.stableMs ≤ ranForMs then 0 else consecutive) + 1
  · simp [h]
  · simp [h]

theorem stable_run_restarts_from_base (p : Policy) (consecutive ranForMs jitterPermille : Nat)
    (h : p.stableMs ≤ ranForMs) :
    (afterFailure p consecutive ranForMs jitterPermille).1 = 1 := by
  unfold afterFailure
  simp only [h, ite_true]
  split <;> rfl

/-- Jitter never shortens a restart: every delay is at least its ceiling. -/
theorem delay_ge_ceiling (p : Policy) (attempt jitterPermille : Nat) :
    ceiling p attempt ≤ delay p attempt jitterPermille := by
  dsimp only [delay]
  exact Nat.le_min.mpr ⟨ceiling_le_cap p attempt, Nat.le_add_right _ _⟩

/-- No restart delay exceeds the cap. -/
theorem delay_le_cap (p : Policy) (attempt jitterPermille : Nat) :
    delay p attempt jitterPermille ≤ p.cap :=
  Nat.min_le_left _ _

end Proofs.Runtime.RouterRestart

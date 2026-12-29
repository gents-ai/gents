/-!
Bounded direct-delivery retry policy for terminal enrollment records
(approved route receipt, denied decision, revoked revision).

Direct P2P pushes of terminal records are best-effort hints on top of durable
replication. Without an attempt bound, exponential backoff, and a durable
terminal-age TTL, an unreachable denied or revoked peer is redialed every
reconcile sweep indefinitely and across restarts.

Decision: each terminal delivery entry skips immediately once delivered, once
its durable terminal timestamp is at least `terminalTtlSeconds` old (surviving
process restarts), or once `maxAttempts` delivery attempts have failed in this
process. Between failed attempts, it waits `retryBackoffSeconds failedAttempts`
before retrying.
-/

namespace Enrollment.TerminalDelivery

/-- Maximum failed direct-delivery attempts before giving up in one process. -/
def maxAttempts : Nat := 10

/-- Initial backoff delay in seconds after the first failed attempt. -/
def baseBackoffSeconds : Nat := 30

/-- Upper bound on backoff delay in seconds between consecutive retries. -/
def maxBackoffSeconds : Nat := 3600

/-- Durable age ceiling in seconds from the terminal record's timestamp
(`applied_at`, `decided_at`, or `issued_at`) after which direct delivery stops,
including immediately after a process restart. -/
def terminalTtlSeconds : Nat := 86400

/-- Backoff delay in seconds after `failedAttempts` consecutive failures.
Zero prior failures means no wait before the first attempt. -/
def retryBackoffSeconds : Nat → Nat
  | 0 => 0
  | n + 1 => min maxBackoffSeconds (baseBackoffSeconds * 2 ^ min n 10)

inductive DeliveryDecision where
  | skipDelivered
  | skipExpired
  | skipExhausted
  | deferBackoff
  | attempt
  deriving DecidableEq, Repr

structure DeliveryInput where
  delivered : Bool
  terminalAgeSeconds : Nat
  failedAttempts : Nat
  elapsedSinceLastAttempt : Nat
  deriving DecidableEq, Repr

/-- Pure owner deciding whether the enrollment reconciler should attempt direct
terminal delivery on this sweep. -/
def deliveryDecision (input : DeliveryInput) : DeliveryDecision :=
  if input.delivered then
    .skipDelivered
  else if terminalTtlSeconds ≤ input.terminalAgeSeconds then
    .skipExpired
  else if maxAttempts ≤ input.failedAttempts then
    .skipExhausted
  else if 0 < input.failedAttempts &&
      input.elapsedSinceLastAttempt < retryBackoffSeconds input.failedAttempts then
    .deferBackoff
  else
    .attempt

theorem retryBackoffSeconds_zero : retryBackoffSeconds 0 = 0 := rfl

theorem retryBackoffSeconds_bounded (attempts : Nat) :
    retryBackoffSeconds attempts ≤ maxBackoffSeconds := by
  cases attempts with
  | zero => simp [retryBackoffSeconds, maxBackoffSeconds]
  | succ n => exact Nat.min_le_left _ _

theorem retryBackoffSeconds_positive_after_failure (n : Nat) :
    0 < retryBackoffSeconds (n + 1) := by
  have hpow : 0 < 2 ^ min n 10 := Nat.pow_pos (by decide)
  simp only [retryBackoffSeconds, maxBackoffSeconds, baseBackoffSeconds]
  exact Nat.lt_min.mpr ⟨by decide, Nat.mul_pos (by decide) hpow⟩

theorem delivered_never_retries (input : DeliveryInput) (h : input.delivered = true) :
    deliveryDecision input = .skipDelivered := by
  simp [deliveryDecision, h]

theorem expired_terminal_never_retries (input : DeliveryInput)
    (hnd : input.delivered = false) (hexp : terminalTtlSeconds ≤ input.terminalAgeSeconds) :
    deliveryDecision input = .skipExpired := by
  simp [deliveryDecision, hnd, hexp]

theorem exhausted_attempts_never_retries (input : DeliveryInput)
    (hnd : input.delivered = false) (hf : input.terminalAgeSeconds < terminalTtlSeconds)
    (hex : maxAttempts ≤ input.failedAttempts) :
    deliveryDecision input = .skipExhausted := by
  simp [deliveryDecision, hnd, Nat.not_le.mpr hf, hex]

theorem within_backoff_defers (input : DeliveryInput)
    (hnd : input.delivered = false) (hf : input.terminalAgeSeconds < terminalTtlSeconds)
    (hlim : input.failedAttempts < maxAttempts) (hpos : 0 < input.failedAttempts)
    (hwait : input.elapsedSinceLastAttempt < retryBackoffSeconds input.failedAttempts) :
    deliveryDecision input = .deferBackoff := by
  simp [deliveryDecision, hnd, Nat.not_le.mpr hf, Nat.not_le.mpr hlim, hpos, hwait]

theorem first_attempt_of_fresh_terminal_attempts (terminalAge elapsed : Nat)
    (hf : terminalAge < terminalTtlSeconds) :
    deliveryDecision ⟨false, terminalAge, 0, elapsed⟩ = .attempt := by
  simp [deliveryDecision, Nat.not_le.mpr hf, maxAttempts]

/-- Total failed attempts accumulated across a sequence of reconcile sweeps
where every attempted direct delivery fails. Each tick provides the seconds
elapsed since the prior attempt. -/
def runFailedTicks (terminalAge : Nat) : Nat → List Nat → Nat
  | attempts, [] => attempts
  | attempts, elapsed :: rest =>
    match deliveryDecision ⟨false, terminalAge, attempts, elapsed⟩ with
    | .attempt => runFailedTicks terminalAge (attempts + 1) rest
    | _ => runFailedTicks terminalAge attempts rest

theorem failed_delivery_attempts_are_bounded (terminalAge : Nat) :
    ∀ (ticks : List Nat) (attempts : Nat), attempts ≤ maxAttempts →
      runFailedTicks terminalAge attempts ticks ≤ maxAttempts := by
  intro ticks
  induction ticks with
  | nil => intro attempts h; exact h
  | cons elapsed rest ih =>
    intro attempts h
    simp only [runFailedTicks]
    cases hdec : deliveryDecision ⟨false, terminalAge, attempts, elapsed⟩ with
    | skipDelivered => exact ih attempts h
    | skipExpired => exact ih attempts h
    | skipExhausted => exact ih attempts h
    | deferBackoff => exact ih attempts h
    | attempt =>
      cases Nat.lt_or_ge attempts maxAttempts with
      | inl hlt => exact ih (attempts + 1) (Nat.succ_le_of_lt hlt)
      | inr hge =>
        unfold deliveryDecision at hdec
        cases Nat.lt_or_ge terminalAge terminalTtlSeconds with
        | inl hf => simp [Nat.not_le.mpr hf, hge] at hdec
        | inr hexp => simp [hexp] at hdec

/-- After restart (`attempts = 0`), a terminal record already past its durable
TTL makes zero delivery attempts across any sequence of ticks. -/
theorem expired_terminal_makes_zero_attempts (terminalAge : Nat)
    (hexp : terminalTtlSeconds ≤ terminalAge) :
    ∀ (ticks : List Nat), runFailedTicks terminalAge 0 ticks = 0 := by
  intro ticks
  induction ticks with
  | nil => rfl
  | cons elapsed rest ih =>
    simp [runFailedTicks, deliveryDecision, hexp, ih]

end Enrollment.TerminalDelivery

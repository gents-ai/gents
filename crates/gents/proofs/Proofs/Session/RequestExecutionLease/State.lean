import Proofs.Session.Request.State

/-!
# Request execution lease state

The generation parameter is deliberately abstract: claims, recovery, and revocation
require a fresh opaque value; output never changes lease expiry or recovery authority.
The owner's explicit cadence-bounded deadline CAS requires a live lease at admission;
native durable commit can occur later (see `ObservedTransaction`).
-/

namespace RequestExecutionLease

inductive Outcome where
  | completed
  | failed
  | interrupted
  | dead
  | superseded
  deriving DecidableEq, Repr

/-- Native transaction commit; an observing replica cannot admit writes or recover work. -/
inductive Boundary where
  | mutationWriteGate
  | validatedTransaction
  | observingReplica
  deriving DecidableEq, Repr

inductive Lease (Generation : Type) where
  | vacant
  | active (generation : Generation) (duration explicitDeadline : Time)
  /-- Explicitly dropped work only; expiry recovery swaps generation atomically from `active`, never committing this state. -/
  | recoverable (generation : Generation) (duration explicitDeadline : Time)
  | terminal (generation : Generation) (outcome : Outcome)
  deriving DecidableEq, Repr

structure World (Generation : Type) where
  request : RequestState
  lease : Lease Generation
  usedGenerations : List Generation
  now : Time
  continuationRequired : Bool
  tokenChargeRequired : Bool
  continuationCount : Nat
  tokenChargeCount : Nat
  deriving DecidableEq, Repr

def initial (Generation : Type) : World Generation :=
  { request := .pending
  , lease := .vacant
  , usedGenerations := []
  , now := 0
  , continuationRequired := false
  , tokenChargeRequired := false
  , continuationCount := 0
  , tokenChargeCount := 0
  }

def Outcome.requestState : Outcome → RequestState
  | .completed => .completed
  | .failed => .failed
  | .interrupted => .interrupted
  | .dead => .dead
  | .superseded => .superseded

def terminalAgreement {Generation : Type} (world : World Generation) : Prop :=
  match world.lease with
  | .terminal _ outcome => world.request = outcome.requestState
  | _ => True

def terminalEffectsBounded {Generation : Type} (world : World Generation) : Prop :=
  world.continuationCount ≤ 1 ∧ world.tokenChargeCount ≤ 1

def fresh {Generation : Type} [DecidableEq Generation]
    (world : World Generation) (generation : Generation) : Prop :=
  generation ∉ world.usedGenerations

instance {Generation : Type} [DecidableEq Generation]
    (world : World Generation) (generation : Generation) :
    Decidable (fresh world generation) := by
  unfold fresh
  infer_instance

def effectiveExpiry {Generation : Type}
    (world : World Generation) : Time :=
  match world.lease with
  | .active _ _ explicitDeadline
  | .recoverable _ _ explicitDeadline => explicitDeadline
  | .vacant | .terminal _ _ => 0

def admitted {Generation : Type} [DecidableEq Generation]
    (world : World Generation) (boundary : Boundary) (generation : Generation) : Prop :=
  boundary = .mutationWriteGate ∧
    match world.lease with
    | .active owner _ deadline => owner = generation ∧ world.now < deadline
    | _ => False

instance {Generation : Type} [DecidableEq Generation]
    (world : World Generation) (boundary : Boundary) (generation : Generation) :
    Decidable (admitted world boundary generation) := by
  unfold admitted
  cases boundary <;> cases hlease : world.lease <;> simp <;> infer_instance

/-- States where the owned completion loop may keep its lease alive; a mailbox handoff completes the producer without holding a lease for the later reply request. -/
def renewableLifecycle : RequestState → Prop
  | .claimed | .processing | .resumingBackend => True
  | _ => False

instance (request : RequestState) : Decidable (renewableLifecycle request) := by
  cases request <;> unfold renewableLifecycle <;> infer_instance

def canFinalize {Generation : Type} (world : World Generation)
    (outcome : Outcome) : Prop :=
  match outcome with
  | .completed => world.request = .processing
  | .failed | .interrupted | .dead | .superseded =>
      world.request = .claimed ∨ world.request = .processing ∨ world.request = .resumingBackend

instance {Generation : Type} (world : World Generation) (outcome : Outcome) :
    Decidable (canFinalize world outcome) := by
  unfold canFinalize
  cases outcome <;> infer_instance

def commitTerminalEffects {Generation : Type}
    (world : World Generation) : World Generation :=
  { world with
    continuationCount := world.continuationCount + (if world.continuationRequired then 1 else 0)
    tokenChargeCount := world.tokenChargeCount + (if world.tokenChargeRequired then 1 else 0) }

def terminalize {Generation : Type}
    (world : World Generation) (generation : Generation)
    (outcome : Outcome) : World Generation :=
  commitTerminalEffects
    { world with
      request := outcome.requestState
      lease := .terminal generation outcome }

/-- EOF is transport observation, not evidence of a completed provider turn. -/
def providerEofIsFailure (sawExplicitFinal : Bool) : Bool := !sawExplicitFinal

/-- A provider retry whose backoff has ended is a `dispatch` producer
decision: it goes ahead only for the owning generation of a processing request
before its deadline (`retry_wake_is_dispatch_authorization`). The backoff
never renews the lease, so a lease that ran out during the backoff stops the
retry at its wake; the owner's periodic lease poll alone leaves the wake a
window after the deadline (`tla/RetryBackoffLease`, `Unfenced`). -/
def retryWakeDispatches (owned processing beforeDeadline : Bool) : Bool :=
  owned && processing && beforeDeadline

/-- Outcome of one lease-renewal poll against the store. -/
inductive RenewalAttemptResult where
  | committed
  | skipped
  | transientError
  | lost
  deriving DecidableEq, Repr

/-- Next scheduling action for the background renewal loop. -/
inductive RenewalLoopAction where
  | waitUntilDue
  | retrySoon
  | revokeOwner
  deriving DecidableEq, Repr

/-- Decides what the background renewal task does after one renewal attempt.
A transient store error (stall, timeout, or lost CAS) never revokes ownership
while the confirmed lease deadline is still ahead of the clock: it retries with
bounded short backoff (`renewalRetryDelayMs`) instead of sleeping a quarter of
the lease (`tla/StoreStallLeaseExpiry`). Once the confirmed deadline has passed
without a fresh commit, or the store observes ownership lost, the owner stops. -/
def renewalAttemptDisposition
    (result : RenewalAttemptResult) (beforeDeadline : Bool) : RenewalLoopAction :=
  match result with
  | .committed => .waitUntilDue
  | .skipped => if beforeDeadline then .waitUntilDue else .revokeOwner
  | .transientError => if beforeDeadline then .retrySoon else .revokeOwner
  | .lost => .revokeOwner

/-- Base retry backoff (in milliseconds) after a transient renewal error. -/
def renewalRetryBaseMs : Time := 100

/-- Maximum retry backoff (in milliseconds) after a transient renewal error. -/
def renewalRetryCapMs : Time := 2000

/-- Bounded exponential retry backoff (in milliseconds) after a transient store
error during lease renewal. Capped both by `renewalRetryCapMs` and by
`max 1 (duration / 16)` so neither production leases nor short test leases burn
their renewal margin in a single sleep, and bounded below `remaining` so retries
always wake before the lease expires whenever at least 2ms remain. -/
def renewalRetryBackoffMs (duration remaining : Time) (attempt : Nat) : Time :=
  let shift := min attempt 6
  let raw := renewalRetryBaseMs * (2 ^ shift)
  let leaseCap := max 1 (duration / 16)
  let ceiling := min renewalRetryCapMs leaseCap
  let bounded := min raw ceiling
  max 1 (min bounded (max 1 (remaining / 2)))

/-- Adds bounded deterministic jitter (`0..3` slots, up to 3/16 of the base
backoff) so concurrent active leases hitting a shared store stall do not retry
in lockstep, while staying strictly under `remaining` whenever `remaining ≥ 2`. -/
def renewalRetryDelayMs (duration remaining : Time) (attempt jitterSlot : Nat) : Time :=
  let base := renewalRetryBackoffMs duration remaining attempt
  let spread := (base * (jitterSlot % 4)) / 16
  let withJitter := base + spread
  if remaining ≤ 1 then 1 else min withJitter (remaining - 1)

end RequestExecutionLease

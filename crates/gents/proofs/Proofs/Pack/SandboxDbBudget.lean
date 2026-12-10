/-! # Host-enforced sandbox GraphQL and subscription limits

When a pack page or plugin executes raw GraphQL or subscribes directly to
DefraDB under its host-bound pack DID, DefraDB enforces which collections the
pack DID may read or write. The host separately enforces resource limits that
DefraDB does not enforce:

- Host-bound pack identity: a request or subscription never runs without a
  host-bound pack DID (the sandbox never selects or passes an identity).
- Request deadline (`resolveDeadline`, `admitResponse`): every one-shot request
  runs with a positive deadline clamped to the host maximum; timed-out work
  never delivers. External obligation: the host caller must cancel in-flight
  execution at `effectiveDeadlineMs` and bound streaming serialization memory.
- Result size cap (`admitResponse`, `admitSubscriptionFrame`): one-shot
  responses and individual subscription frames whose serialized byte length
  exceeds `maxResultBytes` are refused.
- Concurrent subscription count per page (`admitOperation`): a page at or above
  `maxSubscriptionsPerPage` cannot open another subscription until an existing
  one closes.
- Mutation rate limit (`countMutationsInWindow`, `admitOperation`): mutations
  are counted over a sliding window of `mutationWindowMs`; a zero window fails
  closed, and once a page reaches `maxMutationsPerWindow` within the window,
  further mutations are refused while read queries remain unaffected. -/

namespace Pack.SandboxDbBudget

inductive OperationKind where
  | query
  | mutation
  | subscription
  deriving DecidableEq, Repr

inductive AdmissionDecision where
  | admit
  | refuseUnboundPackIdentity
  | refuseSubscriptionLimit
  | refuseMutationRateLimit
  deriving DecidableEq, Repr

inductive ResponseDecision where
  | deliver
  | refuseDeadlineExceeded
  | refuseResultTooLarge
  deriving DecidableEq, Repr

structure Limits where
  defaultDeadlineMs : Nat
  maxDeadlineMs : Nat
  maxResultBytes : Nat
  maxSubscriptionsPerPage : Nat
  maxMutationsPerWindow : Nat
  mutationWindowMs : Nat
  deriving DecidableEq, Repr

/-- Pure finite admission gate combining host-bound pack identity with per-page
subscription and mutation-rate availability. -/
def admitOperationGate
    (operation : OperationKind)
    (packBound : Bool)
    (subscriptionSlotAvailable : Bool)
    (mutationRateAvailable : Bool) : AdmissionDecision :=
  if !packBound then .refuseUnboundPackIdentity
  else
    match operation with
    | .query => .admit
    | .subscription =>
      if subscriptionSlotAvailable then .admit else .refuseSubscriptionLimit
    | .mutation =>
      if mutationRateAvailable then .admit else .refuseMutationRateLimit

/-- Resolves a request's effective deadline in milliseconds. A zero ceiling or
zero requested deadline is refused (`none`); otherwise the effective deadline
is strictly positive and clamped to `maxMs`. -/
def resolveDeadline (defaultMs maxMs : Nat) (requestedMs : Option Nat) : Option Nat :=
  if maxMs == 0 then none
  else
    match requestedMs with
    | none =>
      if defaultMs == 0 then none else some (Nat.min defaultMs maxMs)
    | some requested =>
      if requested == 0 then none else some (Nat.min requested maxMs)

/-- Whether a prior mutation recorded at `timestampMs` still falls inside the
active rate-limit window of length `windowMs` at current time `nowMs`.
Uses truncating subtraction (`nowMs - timestampMs < windowMs`), matching Rust
`now_ms.saturating_sub(timestamp_ms) < window_ms` identically at `u64::MAX`. -/
def inMutationWindow (windowMs nowMs timestampMs : Nat) : Bool :=
  windowMs > 0 && nowMs - timestampMs < windowMs

/-- Number of recorded mutations still active in the sliding window at `nowMs`. -/
def countMutationsInWindow (timestampsMs : List Nat) (windowMs nowMs : Nat) : Nat :=
  (timestampsMs.filter (inMutationWindow windowMs nowMs)).length

/-- Admits a sandbox GraphQL or subscription operation against host-enforced
per-page limits. A zero mutation window fails closed for mutations. -/
def admitOperation
    (limits : Limits)
    (operation : OperationKind)
    (packBound : Bool)
    (activeSubscriptions : Nat)
    (recentMutationsMs : List Nat)
    (nowMs : Nat) : AdmissionDecision :=
  let subscriptionSlotAvailable := activeSubscriptions < limits.maxSubscriptionsPerPage
  let mutationCount := countMutationsInWindow recentMutationsMs limits.mutationWindowMs nowMs
  let mutationRateAvailable :=
    limits.mutationWindowMs > 0 && mutationCount < limits.maxMutationsPerWindow
  admitOperationGate operation packBound subscriptionSlotAvailable mutationRateAvailable

/-- Decides whether a completed one-shot response may be delivered to the
sandbox. Deadline expiry takes precedence over payload size. -/
def admitResponse
    (effectiveDeadlineMs maxResultBytes elapsedMs resultBytes : Nat) : ResponseDecision :=
  if effectiveDeadlineMs == 0 || elapsedMs > effectiveDeadlineMs then
    .refuseDeadlineExceeded
  else if resultBytes > maxResultBytes then
    .refuseResultTooLarge
  else
    .deliver

/-- Decides whether a single frame on an active subscription may be delivered.
Subscriptions are long-lived, so frames are bounded by payload byte size rather
than a one-shot request deadline. -/
def admitSubscriptionFrame (maxResultBytes frameBytes : Nat) : ResponseDecision :=
  if frameBytes > maxResultBytes then .refuseResultTooLarge else .deliver

theorem unbound_pack_never_admitted
    (op : OperationKind) (subAvail mutAvail : Bool) :
    admitOperationGate op false subAvail mutAvail = .refuseUnboundPackIdentity := by
  cases op <;> cases subAvail <;> cases mutAvail <;> rfl

theorem query_never_blocked_by_subscription_or_mutation_limits
    (subAvail mutAvail : Bool) :
    admitOperationGate .query true subAvail mutAvail = .admit := by
  cases subAvail <;> cases mutAvail <;> rfl

theorem subscription_blocked_at_capacity
    (limits : Limits) (active : Nat) (recent : List Nat) (nowMs : Nat)
    (atCap : ¬ (active < limits.maxSubscriptionsPerPage)) :
    admitOperation limits .subscription true active recent nowMs = .refuseSubscriptionLimit := by
  simp [admitOperation, admitOperationGate, atCap]

theorem mutation_blocked_at_rate_limit
    (limits : Limits) (active : Nat) (recent : List Nat) (nowMs : Nat)
    (atCap : ¬ (countMutationsInWindow recent limits.mutationWindowMs nowMs <
      limits.maxMutationsPerWindow)) :
    admitOperation limits .mutation true active recent nowMs = .refuseMutationRateLimit := by
  simp [admitOperation, admitOperationGate, atCap]

theorem zero_mutation_window_refuses_mutations
    (limits : Limits) (active : Nat) (recent : List Nat) (nowMs : Nat)
    (hZero : limits.mutationWindowMs = 0) :
    admitOperation limits .mutation true active recent nowMs = .refuseMutationRateLimit := by
  simp [admitOperation, admitOperationGate, hZero]

theorem resolveDeadline_rejects_zero (defaultMs maxMs : Nat) :
    resolveDeadline defaultMs maxMs (some 0) = none := by
  unfold resolveDeadline
  split <;> simp

theorem resolveDeadline_bounded (defaultMs maxMs : Nat) (requestedMs : Option Nat) (d : Nat)
    (h : resolveDeadline defaultMs maxMs requestedMs = some d) :
    0 < d ∧ d ≤ maxMs := by
  unfold resolveDeadline at h
  split at h
  · cases h
  · rename_i hMax
    have hMaxPos : 0 < maxMs := Nat.pos_of_ne_zero (by simpa using hMax)
    cases requestedMs with
    | none =>
      simp only at h
      split at h
      · cases h
      · rename_i hDef
        have hDefPos : 0 < defaultMs := Nat.pos_of_ne_zero (by simpa using hDef)
        injection h with hd
        rw [← hd]
        exact ⟨Nat.lt_min.mpr ⟨hDefPos, hMaxPos⟩, Nat.min_le_right defaultMs maxMs⟩
    | some req =>
      simp only at h
      split at h
      · cases h
      · rename_i hReq
        have hReqPos : 0 < req := Nat.pos_of_ne_zero (by simpa using hReq)
        injection h with hd
        rw [← hd]
        exact ⟨Nat.lt_min.mpr ⟨hReqPos, hMaxPos⟩, Nat.min_le_right req maxMs⟩

theorem deliver_implies_within_deadline_and_size
    (effectiveDeadlineMs maxResultBytes elapsedMs resultBytes : Nat)
    (h : admitResponse effectiveDeadlineMs maxResultBytes elapsedMs resultBytes = .deliver) :
    0 < effectiveDeadlineMs ∧ elapsedMs ≤ effectiveDeadlineMs ∧ resultBytes ≤ maxResultBytes := by
  unfold admitResponse at h
  split at h
  · cases h
  · rename_i hNotTimeout
    split at h
    · cases h
    · rename_i hNotLarge
      simp only [Bool.or_eq_true, beq_iff_eq, decide_eq_true_eq, not_or] at hNotTimeout
      have hPos : 0 < effectiveDeadlineMs := Nat.pos_of_ne_zero hNotTimeout.1
      have hElapsed : elapsedMs ≤ effectiveDeadlineMs := Nat.le_of_not_lt hNotTimeout.2
      have hSize : resultBytes ≤ maxResultBytes := Nat.le_of_not_lt hNotLarge
      exact ⟨hPos, hElapsed, hSize⟩

theorem timeout_never_delivers
    (effectiveDeadlineMs maxResultBytes elapsedMs resultBytes : Nat)
    (h : elapsedMs > effectiveDeadlineMs) :
    admitResponse effectiveDeadlineMs maxResultBytes elapsedMs resultBytes ≠ .deliver := by
  unfold admitResponse
  have hCond : (effectiveDeadlineMs == 0 || decide (elapsedMs > effectiveDeadlineMs)) = true := by
    simp [h]
  simp [hCond]

theorem oversized_result_never_delivers
    (effectiveDeadlineMs maxResultBytes elapsedMs resultBytes : Nat)
    (h : resultBytes > maxResultBytes) :
    admitResponse effectiveDeadlineMs maxResultBytes elapsedMs resultBytes ≠ .deliver := by
  unfold admitResponse
  split
  · decide
  · simp [h]

theorem subscription_frame_delivers_iff_within_cap (maxResultBytes frameBytes : Nat) :
    admitSubscriptionFrame maxResultBytes frameBytes = .deliver ↔ frameBytes ≤ maxResultBytes := by
  unfold admitSubscriptionFrame
  split <;> rename_i h
  · constructor
    · intro hc; cases hc
    · intro hle; exact absurd hle (Nat.not_le.mpr h)
  · exact ⟨fun _ => Nat.le_of_not_lt h, fun _ => rfl⟩

theorem expired_mutation_not_in_window (windowMs nowMs ts : Nat)
    (expired : ts + windowMs ≤ nowMs) :
    inMutationWindow windowMs nowMs ts = false := by
  have hAge : windowMs ≤ nowMs - ts := Nat.le_sub_of_add_le' expired
  simp [inMutationWindow, Nat.not_lt.mpr hAge]

end Pack.SandboxDbBudget

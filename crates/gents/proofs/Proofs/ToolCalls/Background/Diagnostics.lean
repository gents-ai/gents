import Proofs.ToolCalls.Background.CompletionContinuation

/-!
# Background Completion Diagnostics

The diagnostics projection classifies a background-completion epoch by its
latest wake. This module models the failed-wake branch: the epoch state, the
notifications it strands, the next redrive instant and the failure the
operator is shown. The production owner is `summarize` in
`crates/gents-session/src/background_diagnostics.rs`.
-/

namespace BackgroundCompletion.Diagnostics

/-- Classification of an epoch whose latest wake failed. An exhausted budget
wins over the head check; a wake that is no longer the session head is not
retried; otherwise the epoch is in backoff. -/
inductive FailedEpochState where
  | exhausted
  | retryIneligibleNotLatest
  | retryBackoff
  deriving DecidableEq, Repr

/-- A failed latest wake and the scenario it is observed in. `ageSeconds` is the
time from the first attempt's creation to the diagnostics instant. -/
structure FailedEpoch where
  retryCount : Nat
  maxRetries : Nat
  isLatest : Bool
  notifications : Nat
  failureReason : String
  ageSeconds : Nat

def failedEpochState (epoch : FailedEpoch) : FailedEpochState :=
  if epoch.maxRetries ≤ epoch.retryCount then .exhausted
  else if epoch.isLatest then .retryBackoff
  else .retryIneligibleNotLatest

/-- A failed attempt acknowledges no notification, so every bound notification
is pending. -/
def acknowledgedNotifications (_epoch : FailedEpoch) : Nat := 0

def pendingNotifications (epoch : FailedEpoch) : Nat :=
  epoch.notifications - acknowledgedNotifications epoch

def pendingNotificationKeys (epoch : FailedEpoch) : Nat :=
  pendingNotifications epoch

/-- Notifications are stranded when the epoch can no longer redrive them. -/
def strandedNotifications (epoch : FailedEpoch) : Nat :=
  match failedEpochState epoch with
  | .retryBackoff => 0
  | .exhausted | .retryIneligibleNotLatest => pendingNotifications epoch

def attemptCount (epoch : FailedEpoch) : Nat := epoch.retryCount + 1

/-- The redrive is due only for the head wake with budget left, after the
shared retry backoff. -/
def nextRetryDelaySeconds (epoch : FailedEpoch) : Option Nat :=
  if epoch.isLatest && decide (epoch.retryCount < epoch.maxRetries) then
    some (wakeRetryDelaySeconds epoch.retryCount)
  else none

/-- Nothing acknowledges a failed wake, so its pending age is always reported. -/
def pendingAgeSeconds (epoch : FailedEpoch) : Option Nat := some epoch.ageSeconds

def lastFailure (epoch : FailedEpoch) : Option String :=
  if epoch.failureReason.trim.isEmpty then none else some epoch.failureReason

def backoffEpoch : FailedEpoch :=
  { retryCount := 0, maxRetries := 3, isLatest := true, notifications := 1,
    failureReason := "provider unavailable", ageSeconds := 6 }

def exhaustedEpoch : FailedEpoch :=
  { retryCount := 3, maxRetries := 3, isLatest := true, notifications := 1,
    failureReason := "provider unavailable", ageSeconds := 57 }

def displacedEpoch : FailedEpoch :=
  { retryCount := 0, maxRetries := 3, isLatest := false, notifications := 1,
    failureReason := "provider unavailable", ageSeconds := 6 }

theorem failed_epoch_surfaces_backoff_and_unacknowledged_notification :
    failedEpochState backoffEpoch = .retryBackoff ∧
      pendingNotifications backoffEpoch = 1 ∧
      acknowledgedNotifications backoffEpoch = 0 ∧
      strandedNotifications backoffEpoch = 0 ∧
      attemptCount backoffEpoch = 1 ∧
      pendingAgeSeconds backoffEpoch = some 6 ∧
      nextRetryDelaySeconds backoffEpoch = some 5 := by
  decide

theorem exhausted_epoch_is_stranded :
    failedEpochState exhaustedEpoch = .exhausted ∧
      strandedNotifications exhaustedEpoch = 1 ∧
      nextRetryDelaySeconds exhaustedEpoch = none := by
  decide

theorem failed_wake_displaced_by_later_turn_is_stranded_not_retrying :
    failedEpochState displacedEpoch = .retryIneligibleNotLatest ∧
      strandedNotifications displacedEpoch = 1 ∧
      pendingNotificationKeys displacedEpoch = 1 ∧
      nextRetryDelaySeconds displacedEpoch = none := by
  decide

/-- Full classification of a background-completion epoch across all lifecycle
states of its latest wake. `interrupted` and `superseded` wakes were
intentionally cancelled or replaced and are neither pending nor stranded. -/
inductive EpochDisposition where
  | acknowledged
  | acknowledgedBySuccessor
  | active
  | retryScheduled
  | pending
  | exhausted
  | retryIneligibleNotLatest
  | retryBackoff
  | interrupted
  | superseded
  | terminalUnacknowledged
  deriving DecidableEq, Repr

/-- Pure classification of a background-completion epoch from its
acknowledgement status, chain completion, latest wake lifecycle state, retry
budget, and head status. -/
def classifyEpoch
    (acknowledged completedInChain : Bool)
    (latestState : RequestState)
    (retryCountGtZero budgetExhausted isLatest : Bool) : EpochDisposition :=
  if acknowledged && completedInChain then .acknowledged
  else if acknowledged then .acknowledgedBySuccessor
  else match latestState with
    | .claimed | .processing | .waitingForBackend | .resumingBackend => .active
    | .pending | .workspaceBindingPending =>
        if retryCountGtZero then .retryScheduled else .pending
    | .failed =>
        if budgetExhausted then .exhausted
        else if !isLatest then .retryIneligibleNotLatest
        else .retryBackoff
    | .interrupted => .interrupted
    | .superseded => .superseded
    | .completed | .dead => .terminalUnacknowledged

/-- Whether an epoch with pending notifications is stranded (no live attempt or
retry can deliver them, and the wake was not intentionally cancelled or
superseded). -/
def isStranded : EpochDisposition → Bool
  | .exhausted | .retryIneligibleNotLatest | .terminalUnacknowledged => true
  | _ => false

/-- Settled epochs (acknowledged, interrupted, or superseded) are historical
and may be bounded in status/diagnostics output while top-level counters keep
full totals. Active, pending, retrying, and stranded epochs are never omitted. -/
def isSettled : EpochDisposition → Bool
  | .acknowledged | .acknowledgedBySuccessor | .interrupted | .superseded => true
  | _ => false

/-- Whether an epoch's unacknowledged notifications count toward
`pending_notifications` and `oldest_pending_age_seconds`. Settled epochs
(acknowledged, intentionally interrupted, or superseded) never count as pending
or inflate pending age. -/
def countsAsPending (d : EpochDisposition) : Bool :=
  !isSettled d

theorem settled_never_counts_as_pending (d : EpochDisposition) (h : isSettled d = true) :
    countsAsPending d = false := by
  simp [countsAsPending, h]

theorem interrupted_is_not_stranded (completedInChain retryCountGtZero budgetExhausted isLatest : Bool) :
    let d := classifyEpoch false completedInChain .interrupted retryCountGtZero budgetExhausted isLatest
    d = .interrupted ∧ isStranded d = false ∧ isSettled d = true := by
  simp [classifyEpoch, isStranded, isSettled]

theorem superseded_is_not_stranded (completedInChain retryCountGtZero budgetExhausted isLatest : Bool) :
    let d := classifyEpoch false completedInChain .superseded retryCountGtZero budgetExhausted isLatest
    d = .superseded ∧ isStranded d = false ∧ isSettled d = true := by
  simp [classifyEpoch, isStranded, isSettled]

theorem dead_unacknowledged_is_stranded (completedInChain retryCountGtZero budgetExhausted isLatest : Bool) :
    let d := classifyEpoch false completedInChain .dead retryCountGtZero budgetExhausted isLatest
    d = .terminalUnacknowledged ∧ isStranded d = true ∧ isSettled d = false := by
  simp [classifyEpoch, isStranded, isSettled]

/-- Maximum number of historical settled epochs retained in diagnostics output
so status snapshots stay compact while every live or stranded epoch remains
visible. -/
def retainedSettledLimit : Nat := 16

structure RetainedEpochs where
  keptIds : List Nat
  omittedSettled : Nat
  deriving DecidableEq, Repr

/-- Given `(id, isSettled)` entries in display priority order, retain every
unsettled epoch and at most `limit` settled epochs, reporting how many settled
epochs were omitted. -/
def retainEpochsWithin (limit : Nat) (entries : List (Nat × Bool)) : RetainedEpochs :=
  let rec go (rem : Nat) (acc : List Nat) (omitted : Nat) : List (Nat × Bool) → RetainedEpochs
    | [] => { keptIds := acc.reverse, omittedSettled := omitted }
    | (id, false) :: rest => go rem (id :: acc) omitted rest
    | (id, true) :: rest =>
        match rem with
        | 0 => go 0 acc (omitted + 1) rest
        | rem' + 1 => go rem' (id :: acc) omitted rest
  go limit [] 0 entries

def retainEpochs (entries : List (Nat × Bool)) : RetainedEpochs :=
  retainEpochsWithin retainedSettledLimit entries

private theorem retainEpochs_go_keeps_unsettled
    (rem : Nat) (acc : List Nat) (omitted : Nat) (entries : List (Nat × Bool)) (id : Nat)
    (h : (id, false) ∈ entries) :
    id ∈ (retainEpochsWithin.go rem acc omitted entries).keptIds := by
  induction entries generalizing rem acc omitted with
  | nil => cases h
  | cons hd tl ih =>
      rcases hd with ⟨eid, settled⟩
      rcases List.mem_cons.mp h with heq | htl
      · cases heq
        simp only [retainEpochsWithin.go]
        clear ih
        suffices ∀ r a o l, id ∈ a → id ∈ (retainEpochsWithin.go r a o l).keptIds from
          this rem (id :: acc) omitted tl (List.mem_cons_self ..)
        intro r a o l
        induction l generalizing r a o with
        | nil => intro ha; simp [retainEpochsWithin.go, ha]
        | cons x xs ih2 =>
            intro ha
            rcases x with ⟨xid, xsettled⟩
            cases xsettled with
            | false => exact ih2 r (xid :: a) o (List.mem_cons_of_mem _ ha)
            | true =>
                cases r with
                | zero => exact ih2 0 a (o + 1) ha
                | succ r' => exact ih2 r' (xid :: a) o (List.mem_cons_of_mem _ ha)
      · cases settled with
        | false => exact ih rem (eid :: acc) omitted htl
        | true =>
            cases rem with
            | zero => exact ih 0 acc (omitted + 1) htl
            | succ rem' => exact ih rem' (eid :: acc) omitted htl

theorem retainEpochsWithin_keeps_all_unsettled
    (limit : Nat) (entries : List (Nat × Bool)) (id : Nat)
    (h : (id, false) ∈ entries) :
    id ∈ (retainEpochsWithin limit entries).keptIds :=
  retainEpochs_go_keeps_unsettled limit [] 0 entries id h

private theorem retainEpochs_go_total
    (rem : Nat) (acc : List Nat) (omitted : Nat) (entries : List (Nat × Bool)) :
    (retainEpochsWithin.go rem acc omitted entries).keptIds.length +
      (retainEpochsWithin.go rem acc omitted entries).omittedSettled =
      acc.length + omitted + entries.length := by
  induction entries generalizing rem acc omitted with
  | nil => simp [retainEpochsWithin.go]
  | cons hd tl ih =>
      rcases hd with ⟨eid, settled⟩
      cases settled with
      | false =>
          simp only [retainEpochsWithin.go, List.length_cons]
          rw [ih]; simp; omega
      | true =>
          cases rem with
          | zero =>
              simp only [retainEpochsWithin.go, List.length_cons]
              rw [ih]; omega
          | succ rem' =>
              simp only [retainEpochsWithin.go, List.length_cons]
              rw [ih]; simp; omega

theorem retainEpochsWithin_preserves_total_count
    (limit : Nat) (entries : List (Nat × Bool)) :
    (retainEpochsWithin limit entries).keptIds.length +
      (retainEpochsWithin limit entries).omittedSettled = entries.length := by
  simpa [retainEpochsWithin] using retainEpochs_go_total limit [] 0 entries

/-- Agreement between the full classifier (`classifyEpoch`) and the legacy
failed-epoch classifier (`failedEpochState` / `strandedNotifications`). -/
theorem classifyEpoch_agrees_with_failedEpochState (epoch : FailedEpoch) :
    let d := classifyEpoch false false .failed
      (decide (0 < epoch.retryCount))
      (decide (epoch.maxRetries ≤ epoch.retryCount))
      epoch.isLatest
    (match failedEpochState epoch with
     | .exhausted => d = .exhausted
     | .retryIneligibleNotLatest => d = .retryIneligibleNotLatest
     | .retryBackoff => d = .retryBackoff) ∧
    (0 < epoch.notifications →
      (isStranded d = true ↔ 0 < strandedNotifications epoch)) := by
  dsimp only
  by_cases hexh : epoch.maxRetries ≤ epoch.retryCount
  · simp [failedEpochState, strandedNotifications, pendingNotifications, acknowledgedNotifications,
      hexh, classifyEpoch, isStranded]
  · cases hlat : epoch.isLatest <;>
      simp [failedEpochState, strandedNotifications, pendingNotifications, acknowledgedNotifications,
        hexh, hlat, classifyEpoch, isStranded]

/-- Count of settled entries retained by `retainEpochsWithin.go`. -/
private def countKeptSettled (rem : Nat) : List (Nat × Bool) → Nat
  | [] => 0
  | (_, false) :: rest => countKeptSettled rem rest
  | (_, true) :: rest =>
      match rem with
      | 0 => countKeptSettled 0 rest
      | rem' + 1 => 1 + countKeptSettled rem' rest

private theorem countKeptSettled_le (rem : Nat) (entries : List (Nat × Bool)) :
    countKeptSettled rem entries ≤ rem := by
  induction entries generalizing rem with
  | nil => simp [countKeptSettled]
  | cons hd tl ih =>
      rcases hd with ⟨_, settled⟩
      cases settled with
      | false => simpa [countKeptSettled] using ih rem
      | true =>
          cases rem with
          | zero => simpa [countKeptSettled] using ih 0
          | succ rem' =>
              simp only [countKeptSettled]
              have h := ih rem'
              omega

private theorem retainEpochs_go_settled_partition
    (rem : Nat) (acc : List Nat) (omitted : Nat) (entries : List (Nat × Bool)) :
    countKeptSettled rem entries + (retainEpochsWithin.go rem acc omitted entries).omittedSettled =
      omitted + (entries.filter (·.2)).length := by
  induction entries generalizing rem acc omitted with
  | nil => simp [countKeptSettled, retainEpochsWithin.go]
  | cons hd tl ih =>
      rcases hd with ⟨eid, settled⟩
      cases settled with
      | false =>
          simp only [countKeptSettled, retainEpochsWithin.go, List.filter_cons]
          exact ih rem (eid :: acc) omitted
      | true =>
          cases rem with
          | zero =>
              simp [countKeptSettled, retainEpochsWithin.go]
              rw [ih 0 acc (omitted + 1)]
              omega
          | succ rem' =>
              simp [countKeptSettled, retainEpochsWithin.go]
              have h := ih rem' (eid :: acc) omitted
              omega

/-- Upper bound on settled epochs retained: `retainEpochsWithin` keeps at most
`limit` settled entries (`keptSettled = totalSettled - omittedSettled ≤ limit`). -/
theorem retainEpochsWithin_bounds_settled (limit : Nat) (entries : List (Nat × Bool)) :
    (entries.filter (·.2)).length - (retainEpochsWithin limit entries).omittedSettled ≤ limit := by
  have hpart := retainEpochs_go_settled_partition limit [] 0 entries
  have hle := countKeptSettled_le limit entries
  simp only [retainEpochsWithin, Nat.zero_add] at hpart ⊢
  omega

end BackgroundCompletion.Diagnostics

/-!
## Physical request head

`summarize` in gents-toolcalls classifies a background-completion epoch for
operators. This module models one epoch: a single failed scheduled wake whose
completion notification is still unacknowledged, with no successor request.

The session head is the request document that the session's latest-request
read names. A wake is retry-eligible only while the head is that exact physical
document. A different physical row that shares the wake's logical request id
is not the head, so the wake is not retried.
-/

namespace Background.Diagnostics

/-- How the session head relates to the failed wake's physical row. A
`differentRow` head may carry the same logical request id as the wake. -/
inductive HeadRelation where
  | sameRow
  | differentRow
  | absent
  deriving DecidableEq, Repr

inductive EpochState where
  | exhausted
  | retryIneligibleNotLatest
  | retryBackoff
  deriving DecidableEq, Repr

def retryIsLatest : HeadRelation → Bool
  | .sameRow => true
  | .differentRow => false
  | .absent => false

def epochState (retryCount maxRetries : Nat) (head : HeadRelation) : EpochState :=
  if maxRetries ≤ retryCount then .exhausted
  else if retryIsLatest head then .retryBackoff
  else .retryIneligibleNotLatest

def nextRetryScheduled (retryCount maxRetries : Nat) (head : HeadRelation) : Bool :=
  epochState retryCount maxRetries head == .retryBackoff

/-- The epoch has one unacknowledged notification. It is stranded unless a retry
is still backing off. -/
def strandedNotifications (retryCount maxRetries : Nat) (head : HeadRelation) : Nat :=
  if epochState retryCount maxRetries head == .retryBackoff then 0 else 1

theorem retry_eligibility_requires_the_exact_physical_request_head :
    epochState 0 3 .differentRow = .retryIneligibleNotLatest ∧
      nextRetryScheduled 0 3 .differentRow = false ∧
      strandedNotifications 0 3 .differentRow = 1 := by
  decide

theorem exact_physical_head_keeps_the_retry :
    epochState 0 3 .sameRow = .retryBackoff ∧
      nextRetryScheduled 0 3 .sameRow = true ∧
      strandedNotifications 0 3 .sameRow = 0 := by
  decide

theorem absent_head_is_not_retry_eligible :
    epochState 0 3 .absent = .retryIneligibleNotLatest ∧
      nextRetryScheduled 0 3 .absent = false := by
  decide

theorem exhausted_epoch_is_stranded_whatever_the_head :
    epochState 3 3 .sameRow = .exhausted ∧
      epochState 3 3 .differentRow = .exhausted ∧
      strandedNotifications 3 3 .sameRow = 1 ∧
      strandedNotifications 3 3 .differentRow = 1 := by
  decide

end Background.Diagnostics

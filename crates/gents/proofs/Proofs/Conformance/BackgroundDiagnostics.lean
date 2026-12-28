import Proofs.ToolCalls.Background.Diagnostics
import Proofs.Conformance.Family
import Proofs.Conformance.Functions.Session

namespace Conformance.BackgroundDiagnostics

open Lean BackgroundCompletion.Diagnostics

deriving instance Lean.ToJson for FailedEpochState, FailedEpoch, EpochDisposition, RetainedEpochs

structure DispositionInput where
  acknowledged : Bool
  completedInChain : Bool
  latestState : RequestState
  retryCountGtZero : Bool
  budgetExhausted : Bool
  isLatest : Bool
  deriving Lean.ToJson

structure DispositionOutput where
  disposition : EpochDisposition
  stranded : Bool
  settled : Bool
  deriving Lean.ToJson

@[conformance_family]
def epochDisposition : Family DispositionInput DispositionOutput where
  inputs :=
    [ { acknowledged := true, completedInChain := true, latestState := .completed,
        retryCountGtZero := false, budgetExhausted := false, isLatest := true }
    , { acknowledged := true, completedInChain := false, latestState := .failed,
        retryCountGtZero := false, budgetExhausted := true, isLatest := false }
    , { acknowledged := false, completedInChain := false, latestState := .claimed,
        retryCountGtZero := false, budgetExhausted := false, isLatest := true }
    , { acknowledged := false, completedInChain := false, latestState := .processing,
        retryCountGtZero := false, budgetExhausted := false, isLatest := true }
    , { acknowledged := false, completedInChain := false, latestState := .waitingForBackend,
        retryCountGtZero := false, budgetExhausted := false, isLatest := true }
    , { acknowledged := false, completedInChain := false, latestState := .resumingBackend,
        retryCountGtZero := false, budgetExhausted := false, isLatest := true }
    , { acknowledged := false, completedInChain := false, latestState := .pending,
        retryCountGtZero := false, budgetExhausted := false, isLatest := true }
    , { acknowledged := false, completedInChain := false, latestState := .pending,
        retryCountGtZero := true, budgetExhausted := false, isLatest := true }
    , { acknowledged := false, completedInChain := false, latestState := .workspaceBindingPending,
        retryCountGtZero := false, budgetExhausted := false, isLatest := true }
    , { acknowledged := false, completedInChain := false, latestState := .failed,
        retryCountGtZero := true, budgetExhausted := true, isLatest := true }
    , { acknowledged := false, completedInChain := false, latestState := .failed,
        retryCountGtZero := false, budgetExhausted := false, isLatest := false }
    , { acknowledged := false, completedInChain := false, latestState := .failed,
        retryCountGtZero := false, budgetExhausted := false, isLatest := true }
    , { acknowledged := false, completedInChain := false, latestState := .interrupted,
        retryCountGtZero := false, budgetExhausted := false, isLatest := true }
    , { acknowledged := false, completedInChain := false, latestState := .superseded,
        retryCountGtZero := false, budgetExhausted := false, isLatest := true }
    , { acknowledged := false, completedInChain := false, latestState := .dead,
        retryCountGtZero := false, budgetExhausted := false, isLatest := true }
    , { acknowledged := false, completedInChain := false, latestState := .completed,
        retryCountGtZero := false, budgetExhausted := false, isLatest := true }
    ]
  model := fun i =>
    let d := classifyEpoch i.acknowledged i.completedInChain i.latestState
      i.retryCountGtZero i.budgetExhausted i.isLatest
    { disposition := d, stranded := isStranded d, settled := isSettled d }

structure RetentionEntry where
  id : Nat
  settled : Bool
  deriving Lean.ToJson

structure RetentionInput where
  entries : List RetentionEntry
  deriving Lean.ToJson

@[conformance_family]
def epochRetention : Family RetentionInput RetainedEpochs where
  inputs :=
    [ { entries := [] }
    , { entries := (List.range 16).map fun i => { id := i, settled := true } }
    , { entries := (List.range 20).map fun i => { id := i, settled := true } }
    , { entries :=
          ((List.range 18).map fun i => { id := i, settled := true }) ++
          [ { id := 100, settled := false }, { id := 101, settled := false } ] }
    , { entries :=
          [ { id := 1, settled := false } ] ++
          ((List.range 17).map fun i => { id := i + 10, settled := true }) ++
          [ { id := 2, settled := false } ] }
    ]
  model := fun i => retainEpochs (i.entries.map fun e => (e.id, e.settled))

structure EpochOutput where
  state : FailedEpochState
  attemptCount : Nat
  pendingNotifications : Nat
  acknowledgedNotifications : Nat
  strandedNotifications : Nat
  pendingNotificationKeys : Nat
  pendingAgeSeconds : Option Nat
  oldestPendingAgeSeconds : Option Nat
  lastFailure : Option String
  nextRetryDelaySeconds : Option Nat
  deriving Lean.ToJson

@[conformance_family]
def epoch : Family FailedEpoch EpochOutput where
  inputs :=
    [ { retryCount := 0, maxRetries := 3, isLatest := true, notifications := 1,
        failureReason := "provider unavailable", ageSeconds := 6 }
    , { retryCount := 3, maxRetries := 3, isLatest := true, notifications := 1,
        failureReason := "provider unavailable", ageSeconds := 57 }
    , { retryCount := 0, maxRetries := 3, isLatest := false, notifications := 1,
        failureReason := "provider unavailable", ageSeconds := 6 }
    , { retryCount := 1, maxRetries := 3, isLatest := true, notifications := 1,
        failureReason := "provider unavailable", ageSeconds := 6 }
    , { retryCount := 2, maxRetries := 3, isLatest := true, notifications := 1,
        failureReason := "provider unavailable", ageSeconds := 6 }
    , { retryCount := 0, maxRetries := 3, isLatest := true, notifications := 0,
        failureReason := "provider unavailable", ageSeconds := 6 }
    , { retryCount := 0, maxRetries := 3, isLatest := true, notifications := 1,
        failureReason := "   ", ageSeconds := 6 }
    , { retryCount := 3, maxRetries := 3, isLatest := false, notifications := 1,
        failureReason := "provider unavailable", ageSeconds := 6 }
    ]
  model := fun e =>
    { state := failedEpochState e
      attemptCount := attemptCount e
      pendingNotifications := pendingNotifications e
      acknowledgedNotifications := acknowledgedNotifications e
      strandedNotifications := strandedNotifications e
      pendingNotificationKeys := pendingNotificationKeys e
      pendingAgeSeconds := pendingAgeSeconds e
      oldestPendingAgeSeconds := pendingAgeSeconds e
      lastFailure := lastFailure e
      nextRetryDelaySeconds := nextRetryDelaySeconds e }

end Conformance.BackgroundDiagnostics

namespace Conformance.BackgroundDiagnostics

open Lean Background.Diagnostics

deriving instance Lean.ToJson for HeadRelation, EpochState

-- `failedEpoch`'s wire structs share short names with `epoch`'s; the generated
-- Rust names come from the short name, so they live in their own namespace.
namespace HeadEpoch

structure EpochInput where
  head : HeadRelation
  retryCount : Nat
  maxRetries : Nat
  deriving Lean.ToJson

structure EpochOutput where
  state : EpochState
  nextRetryScheduled : Bool
  strandedNotifications : Nat
  deriving Lean.ToJson

end HeadEpoch

@[conformance_family]
def failedEpoch : Conformance.Family HeadEpoch.EpochInput HeadEpoch.EpochOutput where
  inputs :=
    [ { head := .differentRow, retryCount := 0, maxRetries := 3 }
    , { head := .sameRow, retryCount := 0, maxRetries := 3 }
    , { head := .absent, retryCount := 0, maxRetries := 3 }
    , { head := .differentRow, retryCount := 3, maxRetries := 3 }
    , { head := .sameRow, retryCount := 3, maxRetries := 3 }
    ]
  model := fun i =>
    { state := epochState i.retryCount i.maxRetries i.head
      nextRetryScheduled := nextRetryScheduled i.retryCount i.maxRetries i.head
      strandedNotifications := strandedNotifications i.retryCount i.maxRetries i.head }

end Conformance.BackgroundDiagnostics

import Proofs.ToolCalls.Background.CompletionContinuation
import Proofs.Conformance.Family
import Proofs.Conformance.Functions.Session
import Proofs.Conformance.Contracts.Machines.Catalog

namespace BackgroundCompletion

deriving instance Lean.ToJson for WakeSkipReason, RedriveDecision

attribute [conformance_function]
  completionWakeSkipReason
  claimWakeSkipReason
  redriveCandidateEligible

end BackgroundCompletion

namespace Conformance.WakeRedriveSweep

open Lean BackgroundCompletion

structure Input where
  retryCount : Nat
  maxRetries : Nat
  elapsedSeconds : Nat
  sessionExists : Bool
  sessionOpen : Bool
  isSessionHead : Bool
  hasUnacknowledgedNotifications : Bool
  parentFailed : Bool
  explicitlyResumed : Bool
  usageLimitStanding : Bool
  deriving ToJson

structure Output where
  decision : RedriveDecision
  rowsUnchanged : Bool
  deriving ToJson

@[conformance_family]
def sweep : Family Input Output where
  inputs :=
    [ { retryCount := 4, maxRetries := 6, elapsedSeconds := 0
        sessionExists := true, sessionOpen := true, isSessionHead := true
        hasUnacknowledgedNotifications := true, parentFailed := false, explicitlyResumed := false
        usageLimitStanding := false }
    , { retryCount := 4, maxRetries := 6, elapsedSeconds := 3600
        sessionExists := true, sessionOpen := true, isSessionHead := true
        hasUnacknowledgedNotifications := true, parentFailed := false, explicitlyResumed := false
        usageLimitStanding := false }
    , { retryCount := 4, maxRetries := 6, elapsedSeconds := 3600
        sessionExists := true, sessionOpen := true, isSessionHead := true
        hasUnacknowledgedNotifications := true, parentFailed := false, explicitlyResumed := false
        usageLimitStanding := true }
    , { retryCount := 6, maxRetries := 6, elapsedSeconds := 3600
        sessionExists := true, sessionOpen := true, isSessionHead := true
        hasUnacknowledgedNotifications := true, parentFailed := false, explicitlyResumed := false
        usageLimitStanding := false }
    , { retryCount := 0, maxRetries := 6, elapsedSeconds := 3600
        sessionExists := false, sessionOpen := true, isSessionHead := true
        hasUnacknowledgedNotifications := true, parentFailed := false, explicitlyResumed := false
        usageLimitStanding := false }
    , { retryCount := 0, maxRetries := 6, elapsedSeconds := 3600
        sessionExists := true, sessionOpen := false, isSessionHead := true
        hasUnacknowledgedNotifications := true, parentFailed := false, explicitlyResumed := false
        usageLimitStanding := false }
    , { retryCount := 0, maxRetries := 6, elapsedSeconds := 3600
        sessionExists := true, sessionOpen := true, isSessionHead := false
        hasUnacknowledgedNotifications := true, parentFailed := false, explicitlyResumed := false
        usageLimitStanding := false }
    , { retryCount := 0, maxRetries := 6, elapsedSeconds := 3600
        sessionExists := true, sessionOpen := true, isSessionHead := true
        hasUnacknowledgedNotifications := false, parentFailed := false, explicitlyResumed := false
        usageLimitStanding := false }
    , { retryCount := 0, maxRetries := 6, elapsedSeconds := 3600
        sessionExists := true, sessionOpen := true, isSessionHead := true
        hasUnacknowledgedNotifications := true, parentFailed := true, explicitlyResumed := false
        usageLimitStanding := false }
    , { retryCount := 0, maxRetries := 6, elapsedSeconds := 3600
        sessionExists := true, sessionOpen := true, isSessionHead := true
        hasUnacknowledgedNotifications := true, parentFailed := true, explicitlyResumed := true
        usageLimitStanding := false }
    ]
  model := fun i =>
    let row : WakeSweepRow :=
      { sessionId := 1
        retryCount := i.retryCount
        maxRetries := i.maxRetries
        elapsedSeconds := i.elapsedSeconds
        pendingSibling := false
        sessionExists := i.sessionExists
        sessionOpen := i.sessionOpen
        isSessionHead := i.isSessionHead
        hasUnacknowledgedNotifications := i.hasUnacknowledgedNotifications
        parentFailed := i.parentFailed
        explicitlyResumed := i.explicitlyResumed
        usageLimitStanding := i.usageLimitStanding }
    let decision := redriveSweepDecision row
    { decision, rowsUnchanged := decision != .redriven }

structure BatchRowInput where
  sessionId : Nat
  retryCount : Nat
  maxRetries : Nat
  elapsedSeconds : Nat
  pendingSibling : Bool
  sessionExists : Bool
  sessionOpen : Bool
  isSessionHead : Bool
  hasUnacknowledgedNotifications : Bool
  parentFailed : Bool
  explicitlyResumed : Bool
  usageLimitStanding : Bool
  deriving ToJson

structure BatchInput where
  limit : Nat
  rows : List BatchRowInput
  deriving ToJson

structure BatchOutput where
  selectedSessionIds : List Nat
  hasMoreEligible : Bool
  deriving ToJson

private def toSweepRow (row : BatchRowInput) : WakeSweepRow :=
  { sessionId := row.sessionId
    retryCount := row.retryCount
    maxRetries := row.maxRetries
    elapsedSeconds := row.elapsedSeconds
    pendingSibling := row.pendingSibling
    sessionExists := row.sessionExists
    sessionOpen := row.sessionOpen
    isSessionHead := row.isSessionHead
    hasUnacknowledgedNotifications := row.hasUnacknowledgedNotifications
    parentFailed := row.parentFailed
    explicitlyResumed := row.explicitlyResumed
    usageLimitStanding := row.usageLimitStanding }

private def dueRow (sessionId : Nat) : BatchRowInput :=
  { sessionId, retryCount := 0, maxRetries := 6, elapsedSeconds := 3600
    pendingSibling := false, sessionExists := true, sessionOpen := true
    isSessionHead := true, hasUnacknowledgedNotifications := true
    parentFailed := false, explicitlyResumed := false, usageLimitStanding := false }

@[conformance_family]
def batchSelection : Family BatchInput BatchOutput where
  inputs :=
    [ { limit := 2
        rows :=
          [ { dueRow 1 with sessionExists := false }
          , { dueRow 2 with sessionOpen := false }
          , { dueRow 3 with isSessionHead := false }
          , { dueRow 4 with hasUnacknowledgedNotifications := false }
          , { dueRow 5 with parentFailed := true }
          , { dueRow 6 with retryCount := 6 }
          , { dueRow 7 with usageLimitStanding := true }
          , dueRow 99
          ] }
    , { limit := 2
        rows :=
          [ dueRow 10
          , dueRow 10
          , dueRow 20
          , dueRow 30
          ] }
    , { limit := 2
        rows :=
          [ { dueRow 1 with pendingSibling := true }
          , { dueRow 2 with elapsedSeconds := 0 }
          , { dueRow 3 with parentFailed := true, explicitlyResumed := true }
          ] }
    ]
  model := fun i =>
    let allEligible := dedupBySession []
      ((i.rows.map toSweepRow).filter fun row => redriveSweepDecision row == .redriven)
    let selected := selectRedriveBatch i.limit (i.rows.map toSweepRow)
    { selectedSessionIds := selected.map (·.sessionId)
      hasMoreEligible := allEligible.length > i.limit }

end Conformance.WakeRedriveSweep

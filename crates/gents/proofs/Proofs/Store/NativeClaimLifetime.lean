import Proofs.Store.NativeCompletion

/-!
# Claimed local-store lifetime

A local store claim is attached to the per-node gate resource, independently of
the mutation mutex: access owners retain it while live; admitted native work,
cancellation-safe client shutdown, and detached cleanup retain it until they
return. Read-only transactions, renewals, claimed reads, and schema
registration retain it without the mutation mutex. `nativeOutstanding` counts
Gents-owned native dispatch/future lifetime; timeout/cancellation does not
establish native completion. This model does not claim eventual completion or
OS lock behavior.
-/
namespace NativeClaimLifetime

inductive Lane where
  | mutationTransaction
  | autoCommitWrite
  | readOnlyTransaction
  | periodicRenewal
  | claimedRead
  | claimedSchema
  | clientShutdown
  deriving DecidableEq, Repr

inductive Caller where
  | waiting | returned | timedOut | cancelled
  deriving DecidableEq, Repr

structure State where
  lane : Lane
  caller : Caller
  claimAttached : Bool
  accessOwnerAlive : Bool
  transactionOwnerAlive : Bool
  nativeOutstanding : Nat
  poisoned : Bool
  cleanupPending : Bool
  rollbackReturned : Bool
  mutationGateHeld : Bool
  retryStarted : Bool
  renewalAttemptReturned : Bool
  nextRenewalStarted : Bool
  lifecycleGuardHeld : Bool
  deriving DecidableEq, Repr

def claimHeld (s : State) : Bool :=
  s.claimAttached &&
    (s.accessOwnerAlive || s.transactionOwnerAlive ||
      0 < s.nativeOutstanding || s.cleanupPending || s.mutationGateHeld)

inductive Event where
  | nativeStarted | nativeReturned | callerReturned | callerTimedOut | callerCancelled
  | executeStepElapsed
  | accessReleased | transactionDropped | transactionCommitted | rollbackReturned
  | retryRequested | gateReleaseRequested | lifecycleGuardReleased
  | renewalAttemptReturned | renewalRequested
  deriving DecidableEq, Repr

def isTransaction (lane : Lane) : Bool :=
  match lane with
  | .mutationTransaction | .readOnlyTransaction | .periodicRenewal => true
  | .autoCommitWrite | .claimedRead | .claimedSchema | .clientShutdown => false

def step (s : State) (event : Event) : State :=
  match event with
  | .nativeStarted =>
      if NativeCompletion.nativeAdmissionAllowed s.poisoned &&
          (if isTransaction s.lane then s.transactionOwnerAlive else s.accessOwnerAlive) &&
          (s.lane != .clientShutdown || s.lifecycleGuardHeld) &&
          (s.lane != .mutationTransaction || s.mutationGateHeld) then
        { s with nativeOutstanding := s.nativeOutstanding + 1 }
      else s
  | .nativeReturned =>
      if s.nativeOutstanding == 0 then s
      else { s with nativeOutstanding := s.nativeOutstanding - 1 }
  | .callerReturned => { s with caller := .returned }
  | .executeStepElapsed =>
      if NativeCompletion.executeDeadline (s.lane == .periodicRenewal) == .storageStep then
        { s with caller := .timedOut, poisoned := true }
      else s
  | .callerTimedOut => { s with caller := .timedOut, poisoned := true }
  | .callerCancelled => { s with caller := .cancelled, poisoned := true }
  | .accessReleased => { s with accessOwnerAlive := false }
  | .transactionDropped =>
      if isTransaction s.lane && s.transactionOwnerAlive then
        { s with transactionOwnerAlive := false, cleanupPending := true }
      else s
  | .transactionCommitted =>
      if isTransaction s.lane && s.transactionOwnerAlive && !s.cleanupPending &&
          NativeCompletion.attemptFinalizationAllowed s.poisoned s.nativeOutstanding
            false s.rollbackReturned then
        { s with transactionOwnerAlive := false, cleanupPending := false }
      else s
  | .rollbackReturned =>
      if isTransaction s.lane && s.nativeOutstanding == 0 && s.cleanupPending then
        { s with cleanupPending := false, rollbackReturned := true }
      else s
  | .retryRequested =>
      if NativeCompletion.attemptFinalizationAllowed s.poisoned s.nativeOutstanding
          s.cleanupPending s.rollbackReturned then
        { s with retryStarted := true }
      else s
  | .gateReleaseRequested =>
      if s.nativeOutstanding == 0 && !s.cleanupPending then
        { s with mutationGateHeld := false }
      else s
  | .lifecycleGuardReleased =>
      if s.lane == .clientShutdown && s.nativeOutstanding == 0 &&
          !s.accessOwnerAlive then
        { s with lifecycleGuardHeld := false }
      else s
  | .renewalAttemptReturned =>
      if s.lane == .periodicRenewal && s.nativeOutstanding == 0 then
        { s with renewalAttemptReturned := true }
      else s
  | .renewalRequested =>
      if s.lane == .periodicRenewal && s.renewalAttemptReturned &&
          s.nativeOutstanding == 0 then
        { s with nextRenewalStarted := true }
      else s

def run (s : State) (events : List Event) : State := events.foldl step s

def mutationTransaction : State :=
  ⟨.mutationTransaction, .waiting, true, true, true, 0, false, false, false,
    true, false, false, false, false⟩

def autoCommitWrite : State :=
  ⟨.autoCommitWrite, .waiting, true, true, false, 0, false, false, false,
    true, false, false, false, false⟩

def readOnlyTransaction : State :=
  ⟨.readOnlyTransaction, .waiting, true, true, true, 0, false, false, false,
    false, false, false, false, false⟩

def periodicRenewal : State :=
  ⟨.periodicRenewal, .waiting, true, true, true, 0, false, false, false,
    false, false, false, false, false⟩

def claimedRead : State :=
  ⟨.claimedRead, .waiting, true, true, false, 0, false, false, false,
    false, false, false, false, false⟩

def claimedSchema : State :=
  ⟨.claimedSchema, .waiting, true, true, false, 0, false, false, false,
    false, false, false, false, false⟩

def clientShutdown : State :=
  ⟨.clientShutdown, .waiting, true, true, false, 0, false, false, false,
    false, false, false, false, true⟩

theorem timeout_does_not_release_claim_while_native_live :
    let s := run claimedRead
      [.nativeStarted, .callerTimedOut, .accessReleased, .gateReleaseRequested]
    s.caller = .timedOut ∧ s.nativeOutstanding = 1 ∧ claimHeld s = true := by
  decide

theorem cancellation_does_not_release_claim_while_native_live :
    let s := run autoCommitWrite
      [.nativeStarted, .callerCancelled, .accessReleased, .gateReleaseRequested]
    s.caller = .cancelled ∧ s.nativeOutstanding = 1 ∧ claimHeld s = true := by
  decide

theorem claimed_read_needs_no_mutation_gate :
    let s := run claimedRead [.nativeStarted, .accessReleased]
    s.mutationGateHeld = false ∧ s.nativeOutstanding = 1 ∧ claimHeld s = true := by
  decide

theorem schema_future_retains_claim_until_actual_return :
    let before := run claimedSchema
      [.nativeStarted, .callerTimedOut, .accessReleased, .gateReleaseRequested]
    let after := run before [.nativeReturned, .gateReleaseRequested]
    before.mutationGateHeld = false ∧ before.nativeOutstanding = 1 ∧
      claimHeld before = true ∧ claimHeld after = false := by
  decide

theorem cancelled_shutdown_waiter_does_not_release_claim_before_owner_returns :
    let before := run clientShutdown [.nativeStarted, .callerCancelled]
    let returned := run before [.nativeReturned]
    let after := run returned
      [.accessReleased, .lifecycleGuardReleased, .gateReleaseRequested]
    before.nativeOutstanding = 1 ∧ before.accessOwnerAlive = true ∧
      claimHeld before = true ∧ returned.accessOwnerAlive = true ∧
      claimHeld returned = true ∧ returned.lifecycleGuardHeld = true ∧
      after.lifecycleGuardHeld = false ∧ claimHeld after = false := by
  decide

/-- The store's OS lock in the desktop's lifecycle exclusion. It also covers the
node's storage engine (`StoreHandoff.mayRelease`): regolith keeps the data
directory locked until the engine drops with the node's last handle, and the
exclusion's shutdown owner holds the client, and with it that handle, until it
returns, which the lifecycle guard outlives. So the store stays held while the
guard is, even after the claim itself was released. -/
def exclusionStoreHeld (s : State) : Bool := claimHeld s || s.lifecycleGuardHeld

theorem exclusion_store_is_held_until_its_owner_returns :
    let returned := run clientShutdown [.nativeStarted, .callerCancelled, .nativeReturned,
      .accessReleased]
    let after := step returned .lifecycleGuardReleased
    claimHeld returned = false ∧ exclusionStoreHeld returned = true ∧
      exclusionStoreHeld after = false := by
  decide

theorem shutdown_exclusion_cannot_release_while_owner_or_access_live :
    let started := run clientShutdown [.nativeStarted, .callerCancelled]
    let earlyRelease := step started .lifecycleGuardReleased
    let returned := run earlyRelease [.nativeReturned]
    let accessReleased := step returned .accessReleased
    let after := step accessReleased .lifecycleGuardReleased
    started.lifecycleGuardHeld = true ∧ earlyRelease.lifecycleGuardHeld = true ∧
      returned.lifecycleGuardHeld = true ∧ accessReleased.lifecycleGuardHeld = true ∧
      after.lifecycleGuardHeld = false := by
  decide

theorem transaction_drop_transfers_claim_to_pending_cleanup :
    let s := run readOnlyTransaction
      [.nativeStarted, .callerCancelled, .transactionDropped, .accessReleased]
    s.transactionOwnerAlive = false ∧ s.nativeOutstanding = 1 ∧
      s.cleanupPending = true ∧ claimHeld s = true := by
  decide

theorem rollback_cannot_release_claim_before_native_return :
    let s := run readOnlyTransaction
      [.nativeStarted, .callerTimedOut, .transactionDropped,
        .accessReleased, .rollbackReturned, .gateReleaseRequested]
    s.nativeOutstanding = 1 ∧ s.rollbackReturned = false ∧
      s.mutationGateHeld = false ∧ claimHeld s = true := by
  decide

theorem mutation_transaction_claim_survives_timeout_cleanup :
    let before := run mutationTransaction
      [.nativeStarted, .callerTimedOut, .transactionDropped,
        .accessReleased, .rollbackReturned, .gateReleaseRequested]
    let after := run before
      [.nativeReturned, .rollbackReturned, .gateReleaseRequested]
    claimHeld before = true ∧ before.cleanupPending = true ∧
      before.mutationGateHeld = true ∧ claimHeld after = false := by
  decide

theorem auto_commit_claim_follows_native_completion :
    let before := run autoCommitWrite
      [.nativeStarted, .callerCancelled, .accessReleased, .gateReleaseRequested]
    let after := run before [.nativeReturned, .gateReleaseRequested]
    claimHeld before = true ∧ claimHeld after = false := by
  decide

theorem committed_transaction_leaves_claim_with_live_access :
    let before := run readOnlyTransaction
      [.nativeStarted, .nativeReturned, .transactionCommitted,
        .gateReleaseRequested]
    let after := run before [.accessReleased]
    before.transactionOwnerAlive = false ∧ before.mutationGateHeld = false ∧
      before.accessOwnerAlive = true ∧ claimHeld before = true ∧
      claimHeld after = false := by
  decide

theorem readonly_and_renewal_retain_claim_without_mutex :
    let read := run readOnlyTransaction
      [.nativeStarted, .callerCancelled, .transactionDropped, .accessReleased]
    let renewal := run periodicRenewal
      [.nativeStarted, .callerTimedOut, .renewalAttemptReturned, .renewalRequested]
    read.mutationGateHeld = false ∧ read.nativeOutstanding = 1 ∧
      read.cleanupPending = true ∧ claimHeld read = true ∧
      renewal.mutationGateHeld = false ∧ renewal.nativeOutstanding = 1 ∧
      renewal.renewalAttemptReturned = false ∧ renewal.nextRenewalStarted = false ∧
      claimHeld renewal = true := by
  decide

theorem renewal_advances_only_after_observed_native_return :
    let before := run periodicRenewal
      [.nativeStarted, .callerTimedOut, .renewalAttemptReturned, .renewalRequested]
    let after := run before
      [.nativeReturned, .renewalAttemptReturned, .renewalRequested]
    before.nextRenewalStarted = false ∧ after.nextRenewalStarted = true ∧
      claimHeld after = true := by
  decide

theorem claim_releases_after_access_and_cleanup_end :
    let read := run claimedRead
      [.nativeStarted, .accessReleased, .nativeReturned]
    let txn := run readOnlyTransaction
      [.nativeStarted, .transactionDropped, .accessReleased, .nativeReturned,
        .rollbackReturned, .gateReleaseRequested]
  claimHeld read = false ∧ claimHeld txn = false := by
  decide

theorem drained_poisoned_transaction_cannot_restart_or_commit :
    let s := run mutationTransaction
      [.nativeStarted, .callerTimedOut, .nativeReturned]
    let restarted := step s .nativeStarted
    let committed := step s .transactionCommitted
    s.poisoned = true ∧ s.nativeOutstanding = 0 ∧ s.transactionOwnerAlive = true ∧
      restarted.nativeOutstanding = 0 ∧ committed.transactionOwnerAlive = true ∧
      committed.cleanupPending = false := by
  decide

/-- A proposed per-node local admission and drain owner. It must cover every
Gents-owned local node use, including detached work and transaction cleanup.
This is a contract to implement, not a claim about the current adapter. Native
HTTP transactions, P2P, and callers holding a raw Node are outside this model;
their quiescence is an independent premise for starting node shutdown. -/
structure ShutdownState where
  accepting : Bool := true
  transactionAlive : Bool := false
  otherTransactions : Nat := 0
  transactionNative : Nat := 0
  cleanupPending : Bool := false
  detachedNative : Nat := 0
  rejected : Nat := 0
  waiterCancelled : Bool := false
  shutdownStarted : Bool := false
  shutdownReturned : Bool := false
  deriving DecidableEq, Repr

inductive ShutdownEvent where
  | admitTransaction | admitOtherTransaction | commitOtherTransaction
  | admitDetached | beginClosing | startStatement | returnStatement
  | cancelTransaction | finishCleanup | commitTransaction | returnDetached
  | cancelShutdownWaiter | startShutdown | finishShutdown
  deriving DecidableEq, Repr

def shutdownStep (s : ShutdownState) : ShutdownEvent → ShutdownState
  | .admitTransaction =>
      if s.accepting && !s.transactionAlive then { s with transactionAlive := true }
      else { s with rejected := s.rejected + 1 }
  | .admitOtherTransaction =>
      if s.accepting then { s with otherTransactions := s.otherTransactions + 1 }
      else { s with rejected := s.rejected + 1 }
  | .commitOtherTransaction =>
      if 0 < s.otherTransactions then { s with otherTransactions := s.otherTransactions - 1 }
      else s
  | .admitDetached =>
      if s.accepting then { s with detachedNative := s.detachedNative + 1 }
      else { s with rejected := s.rejected + 1 }
  | .beginClosing => { s with accepting := false }
  | .startStatement =>
      if s.transactionAlive && !s.cleanupPending then
        { s with transactionNative := s.transactionNative + 1 }
      else s
  | .returnStatement =>
      if 0 < s.transactionNative then { s with transactionNative := s.transactionNative - 1 }
      else s
  | .cancelTransaction =>
      if s.transactionAlive then { s with cleanupPending := true } else s
  | .finishCleanup =>
      if s.cleanupPending && s.transactionNative == 0 then
        { s with cleanupPending := false, transactionAlive := false }
      else s
  | .commitTransaction =>
      if s.transactionAlive && !s.cleanupPending && s.transactionNative == 0 then
        { s with transactionAlive := false }
      else s
  | .returnDetached =>
      if 0 < s.detachedNative then { s with detachedNative := s.detachedNative - 1 }
      else s
  | .cancelShutdownWaiter => { s with waiterCancelled := true }
  | .startShutdown =>
      if !s.accepting && !s.transactionAlive && s.otherTransactions == 0 && !s.cleanupPending &&
          s.transactionNative == 0 && s.detachedNative == 0 then
        { s with shutdownStarted := true }
      else s
  | .finishShutdown =>
      if s.shutdownStarted then { s with shutdownReturned := true } else s

def shutdownRun (s : ShutdownState) (events : List ShutdownEvent) : ShutdownState :=
  events.foldl shutdownStep s

theorem closing_refuses_new_local_admission :
    let closed := shutdownStep {} .beginClosing
    let denied := shutdownRun closed [.admitTransaction, .admitDetached]
    denied.rejected = 2 ∧ denied.transactionAlive = false ∧ denied.detachedNative = 0 := by
  decide

theorem open_transaction_blocks_shutdown_even_between_statements :
    let pending := shutdownRun {} [.admitTransaction, .beginClosing, .startShutdown]
    pending.transactionAlive = true ∧ pending.transactionNative = 0 ∧
      pending.shutdownStarted = false := by
  decide

theorem cancelled_transaction_drains_before_shutdown :
    let pending := shutdownRun {}
      [.admitTransaction, .startStatement, .beginClosing, .cancelTransaction,
        .finishCleanup, .startShutdown]
    let drained := shutdownRun pending [.returnStatement, .finishCleanup, .startShutdown]
    pending.cleanupPending = true ∧ pending.shutdownStarted = false ∧
      drained.transactionAlive = false ∧ drained.shutdownStarted = true := by
  decide

theorem every_concurrent_transaction_must_finish_before_shutdown :
    let pending := shutdownRun {}
      [.admitTransaction, .admitOtherTransaction, .beginClosing, .commitTransaction,
        .startShutdown]
    let drained := shutdownRun pending [.commitOtherTransaction, .startShutdown]
    pending.otherTransactions = 1 ∧ pending.shutdownStarted = false ∧
      drained.shutdownStarted = true := by
  decide

theorem detached_read_and_cancelled_shutdown_waiter_do_not_end_shutdown_early :
    let pending := shutdownRun {}
      [.admitDetached, .beginClosing, .cancelShutdownWaiter, .startShutdown]
    let done := shutdownRun pending [.returnDetached, .startShutdown, .finishShutdown]
    pending.waiterCancelled = true ∧ pending.shutdownStarted = false ∧
      done.shutdownReturned = true := by
  decide

end NativeClaimLifetime

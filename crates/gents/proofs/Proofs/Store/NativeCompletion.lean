/-!
# Native storage completion ownership

`nativeReturned` is an observation supplied by the adapter; a caller timeout or
cancellation does not imply it, and the model does not establish that native
work eventually returns (retaining the mutation gate is the safe modeled
outcome). A caller timeout or cancellation poisons the transaction, and an
explicit rollback of a poisoned transaction is deferred: it never returns, even
after every native statement drains. Rollback of a poisoned transaction belongs
to dropping it: the drop abandons the native owner synchronously, without
implying already-acquired contexts have returned, and is itself a request to
release the gate, which is released only once every native operation drains. Observes registry and gate ownership, not
storage internals.
-/
namespace NativeCompletion

inductive ExecuteDeadline where
  | callback | storageStep
  deriving DecidableEq, Repr

/-- An embedded transaction already bounds its entire callback. A slow statement
within that budget has no separate deadline. Periodic lease renewal must still
report a missed storage step to its owner, which drains before renewing again. -/
def executeDeadline (periodicRenewal : Bool) : ExecuteDeadline :=
  if periodicRenewal then .storageStep else .callback

inductive Caller where
  | waiting | returned | timedOut | cancelled
  deriving DecidableEq, Repr

structure State where
  caller : Caller
  nativeOutstanding : Nat
  poisoned : Bool
  cleanupRequired : Bool
  registryAbandoned : Bool
  rollbackReturned : Bool
  gateHeld : Bool
  retryStarted : Bool
  periodicRenewal : Bool
  renewalAttemptReturned : Bool
  nextRenewalStarted : Bool
  deriving DecidableEq, Repr

inductive Event where
  | nativeStarted | nativeReturned | callerReturned | callerTimedOut | callerCancelled
  | executeStepElapsed
  | registryAbandoned | rollbackReturned | retryRequested | gateReleaseRequested
  | renewalAttemptReturned | renewalRequested
  deriving DecidableEq, Repr

def nativeAdmissionAllowed (poisoned : Bool) : Bool := !poisoned

def nativeWorkDrained (nativeOutstanding : Nat) : Bool := nativeOutstanding == 0

def attemptFinalizationAllowed (poisoned : Bool) (nativeOutstanding : Nat)
    (cleanupRequired rollbackReturned : Bool) : Bool :=
  nativeAdmissionAllowed poisoned && nativeWorkDrained nativeOutstanding &&
    (!cleanupRequired || rollbackReturned)

/-- The observation a native adapter must await at a caller timeout: the
caller has stopped waiting for its native statement and the registry is
poisoned. The transaction owner's `pending_native` write-attempt event is a
projection of this state and not the state itself — an attempt that already
recorded a terminal outcome emits no record at all — so a driver that waits
for that event waits for something no owner promises. -/
def callerAbandonmentObserved (s : State) : Bool :=
  s.poisoned && s.caller == .timedOut

def step (s : State) (event : Event) : State :=
  match event with
  | .nativeStarted =>
      if !nativeAdmissionAllowed s.poisoned || (!s.gateHeld && !s.periodicRenewal) then s
      else { s with nativeOutstanding := s.nativeOutstanding + 1 }
  | .nativeReturned =>
      { s with nativeOutstanding := s.nativeOutstanding - 1 }
  | .callerReturned => { s with caller := .returned }
  | .executeStepElapsed =>
      if executeDeadline s.periodicRenewal == .storageStep then
        { s with caller := .timedOut, poisoned := true }
      else s
  | .callerTimedOut => { s with caller := .timedOut, poisoned := true }
  | .callerCancelled => { s with caller := .cancelled, poisoned := true }
  | .registryAbandoned =>
      if s.cleanupRequired then
        { s with registryAbandoned := true, poisoned := true
                 gateHeld := s.gateHeld && !nativeWorkDrained s.nativeOutstanding }
      else s
  | .rollbackReturned =>
      if !s.poisoned && nativeWorkDrained s.nativeOutstanding && s.cleanupRequired then
        { s with rollbackReturned := true }
      else s
  | .retryRequested =>
      if attemptFinalizationAllowed s.poisoned s.nativeOutstanding
          s.cleanupRequired s.rollbackReturned then
        { s with retryStarted := true }
      else s
  | .gateReleaseRequested =>
      if nativeWorkDrained s.nativeOutstanding &&
          (!s.cleanupRequired || s.rollbackReturned || s.registryAbandoned) then
        { s with gateHeld := false }
      else s
  | .renewalAttemptReturned =>
      if s.periodicRenewal && nativeWorkDrained s.nativeOutstanding then
        { s with renewalAttemptReturned := true }
      else s
  | .renewalRequested =>
      if s.periodicRenewal && s.renewalAttemptReturned &&
          nativeWorkDrained s.nativeOutstanding then
        { s with nextRenewalStarted := true }
      else s

def run (s : State) (events : List Event) : State := events.foldl step s

def transaction : State := ⟨.waiting, 0, false, true, false, false, true, false, false, false, false⟩
def autoCommit : State := ⟨.waiting, 0, false, false, false, false, true, false, false, false, false⟩

theorem slow_execute_keeps_the_same_statement :
    let waiting := step transaction .nativeStarted
    let slow := step waiting .executeStepElapsed
    slow = waiting ∧ slow.nativeOutstanding = 1 ∧
      run slow [.nativeReturned, .callerReturned] = step transaction .callerReturned := by
  decide

theorem renewal_step_expires_as_caller_timeout (s : State) (h : s.periodicRenewal = true) :
    step s .executeStepElapsed = step s .callerTimedOut := by
  simp [step, executeDeadline, h]

theorem timeout_is_not_native_completion :
    (step (step transaction .nativeStarted) .callerTimedOut).nativeOutstanding = 1 ∧
      (step (step transaction .nativeStarted) .callerTimedOut).caller = .timedOut := by
  decide

theorem cancelled_operation_poisoned_without_replay :
    let s := run transaction [.nativeStarted, .callerCancelled, .retryRequested]
    s.nativeOutstanding = 1 ∧ s.poisoned = true ∧ s.retryStarted = false := by
  decide

theorem timeout_blocks_cleanup_and_release_while_native_live :
    let s := run transaction
      [.nativeStarted, .callerTimedOut, .rollbackReturned, .gateReleaseRequested]
    s.nativeOutstanding = 1 ∧ s.rollbackReturned = false ∧ s.gateHeld = true := by
  decide

/-- A drained poisoned transaction still refuses its explicit rollback and
keeps the gate; dropping it releases the gate at once. -/
theorem poisoned_transaction_cleanup_follows_drop_after_drain :
    let drained := run transaction
      [.nativeStarted, .callerTimedOut, .nativeReturned, .rollbackReturned,
        .gateReleaseRequested]
    let dropped := step drained .registryAbandoned
    drained.nativeOutstanding = 0 ∧ drained.rollbackReturned = false ∧
      drained.gateHeld = true ∧ dropped.gateHeld = false := by
  decide

theorem registry_abandonment_never_releases_outstanding_work (s : State)
    (h : 0 < s.nativeOutstanding) (gate : s.gateHeld = true) :
    (step s .registryAbandoned).gateHeld = true := by
  cases hc : s.cleanupRequired <;> simp [step, hc, nativeWorkDrained, Nat.ne_of_gt h, gate]

theorem poisoned_transaction_explicit_rollback_is_deferred (s : State)
    (h : s.poisoned = true) :
    (step s .rollbackReturned).rollbackReturned = s.rollbackReturned := by
  simp [step, h]

theorem unpoisoned_transaction_rollback_follows_drain_and_releases :
    let s := run transaction
      [.nativeStarted, .nativeReturned, .rollbackReturned, .gateReleaseRequested]
    s.rollbackReturned = true ∧ s.gateHeld = false := by
  decide

theorem auto_commit_gate_tracks_native_completion :
    let before := run autoCommit [.nativeStarted, .callerTimedOut, .gateReleaseRequested]
    let after := run before [.nativeReturned, .gateReleaseRequested]
    before.gateHeld = true ∧ after.gateHeld = false := by
  decide

theorem abandoned_transaction_never_retries :
    (run transaction
      [.nativeStarted, .callerTimedOut, .nativeReturned, .rollbackReturned,
        .retryRequested]).retryStarted = false := by
  decide

theorem any_outstanding_native_work_blocks_gate_release (s : State)
    (h : 0 < s.nativeOutstanding) (gate : s.gateHeld = true) :
    (step s .gateReleaseRequested).gateHeld = true := by
  simp [step, nativeWorkDrained, Nat.ne_of_gt h, gate]

theorem poisoned_transaction_never_retries (s : State) (h : s.poisoned = true) :
    (step s .retryRequested).retryStarted = s.retryStarted := by
  simp [step, attemptFinalizationAllowed, nativeAdmissionAllowed, h]

theorem concurrent_operations_are_all_drained_before_rollback :
    let s := run transaction
      [.nativeStarted, .nativeStarted, .callerTimedOut, .nativeReturned,
        .rollbackReturned]
    s.nativeOutstanding = 1 ∧ s.rollbackReturned = false ∧ s.gateHeld = true := by
  decide

/-- Execution-lease renewal bypasses the ordinary mutation gate, but its single
`RenewalTask` owner must wait for an abandoned native statement before
returning to the polling loop. -/
theorem periodic_renewal_waits_for_abandoned_native_work :
    let renewal := { transaction with periodicRenewal := true, gateHeld := false }
    let s := run renewal
      [.nativeStarted, .callerTimedOut, .renewalAttemptReturned, .renewalRequested]
    s.nativeOutstanding = 1 ∧ s.renewalAttemptReturned = false ∧
      s.nextRenewalStarted = false := by
  decide

/-- Every caller timeout is observable as abandonment, whatever the rest of
the state is: the adapter has a state to await at this step and needs no
other signal. -/
theorem caller_timeout_is_observable_abandonment (s : State) :
    callerAbandonmentObserved (step s .callerTimedOut) = true := by
  simp [step, callerAbandonmentObserved]

/-- The renewal owner's abandonment is observable strictly before its drain:
at the timeout the registry is poisoned with the native statement still
outstanding, and the observation survives the return that drains it. -/
theorem renewal_abandonment_precedes_drain :
    let renewal := { transaction with periodicRenewal := true, gateHeld := false }
    let timedOut := run renewal [.nativeStarted, .callerTimedOut]
    callerAbandonmentObserved timedOut = true ∧ timedOut.nativeOutstanding = 1 ∧
      callerAbandonmentObserved (step timedOut .nativeReturned) = true := by
  decide

theorem periodic_renewal_resumes_after_native_return :
    let renewal := { transaction with periodicRenewal := true, gateHeld := false }
    let s := run renewal
      [.nativeStarted, .callerTimedOut, .nativeReturned, .renewalAttemptReturned,
        .renewalRequested]
    s.nativeOutstanding = 0 ∧ s.renewalAttemptReturned = true ∧
      s.nextRenewalStarted = true := by
  decide

theorem registry_abandonment_does_not_imply_drain_or_gate_release :
    let s := run transaction
      [.nativeStarted, .nativeStarted, .callerTimedOut, .registryAbandoned,
        .nativeReturned, .gateReleaseRequested, .retryRequested]
    s.registryAbandoned = true ∧ s.nativeOutstanding = 1 ∧
      s.rollbackReturned = false ∧ s.gateHeld = true ∧ s.retryStarted = false := by
  decide

theorem abandoned_registry_releases_gate_only_after_full_drain :
    let s := run transaction
      [.nativeStarted, .nativeStarted, .callerTimedOut, .registryAbandoned,
        .nativeReturned, .gateReleaseRequested, .nativeReturned, .gateReleaseRequested]
    s.registryAbandoned = true ∧ s.nativeOutstanding = 0 ∧
      s.rollbackReturned = false ∧ s.gateHeld = false := by
  decide

/-- What a caller can observe of one owner between two steps. -/
structure Observation where
  caller : Caller
  nativeOutstanding : Nat
  registryAbandoned : Bool
  gateHeld : Bool
  retryStarted : Bool
  deriving DecidableEq, Repr

def observation (s : State) : Observation :=
  { caller := s.caller
    nativeOutstanding := s.nativeOutstanding
    registryAbandoned := s.registryAbandoned
    gateHeld := s.gateHeld
    retryStarted := s.retryStarted }

def observeSteps (s : State) : List (List Event) → List Observation
  | [] => []
  | events :: rest =>
      let next := run s events
      observation next :: observeSteps next rest

/-- Dropping the caller abandons the registered transaction before the gate is
asked to release it, so the drop leaves nothing held. -/
theorem cancellation_after_embedded_begin_abandons_before_releasing_the_gate :
    observeSteps transaction [[.callerCancelled, .registryAbandoned, .gateReleaseRequested]] =
      [⟨.cancelled, 0, true, false, false⟩] ∧
    (run transaction [.callerCancelled, .gateReleaseRequested]).gateHeld = true := by
  decide

theorem abandoned_signed_statement_abandons_registry_but_holds_gate_until_drained :
    observeSteps transaction
      [ [.nativeStarted, .callerTimedOut, .registryAbandoned, .retryRequested,
          .gateReleaseRequested]
      , [.nativeReturned, .gateReleaseRequested] ] =
      [⟨.timedOut, 1, true, true, false⟩, ⟨.timedOut, 0, true, false, false⟩] := by
  decide

end NativeCompletion

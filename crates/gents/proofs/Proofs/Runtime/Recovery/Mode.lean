/-! Post-crash Recovery Mode decision model.

Owns the pure boot-posture state machine (`Normal`, `Recovery`, `NormalTrial`),
unclean-exit threshold transitions, probationary trial promotion/fallback, and
the subsystem fencing policy enforced while in Recovery Mode.
-/

namespace Recovery.Mode

/-- Default consecutive unclean-exit threshold matching `CRASH_LOOP_RESTARTS`. -/
def crashLoopThreshold : Nat := 2

/-- Reason the runtime entered Recovery Mode. -/
inductive RecoveryCause where
  | crashLoop
  | trialFailed
  | manual
  deriving Repr, DecidableEq

/-- Persisted boot posture for the runtime. -/
inductive BootPosture where
  | normal
  | recovery (cause : RecoveryCause)
  | normalTrial
  deriving Repr, DecidableEq

/-- Classification of how the prior runtime process terminated. -/
inductive ExitKind where
  | clean
  | unclean
  deriving Repr, DecidableEq

/-- Rolling crash-streak state persisted alongside the boot sentinel. -/
structure CrashHistory where
  uncleanStreak : Nat
  threshold : Nat
  deriving Repr, DecidableEq

/-- Per-subsystem enablement policy for a given boot posture. -/
structure SubsystemPolicy where
  storeAndAcp : Bool
  startupSweepOnly : Bool
  controlAndReadiness : Bool
  observability : Bool
  requestClaiming : Bool
  automation : Bool
  packsPluginsMcp : Bool
  p2pSync : Bool
  searchIndexerAndEmbed : Bool
  voiceAndMedia : Bool
  deriving Repr, DecidableEq

/-- Pure transition after observing the prior boot's exit kind. -/
def postureAfterExit
    (posture : BootPosture)
    (history : CrashHistory)
    (exit : ExitKind) : BootPosture × CrashHistory :=
  match exit with
  | .clean =>
      let nextHistory := { history with uncleanStreak := 0 }
      match posture with
      | .recovery cause => (.recovery cause, nextHistory)
      | .normal => (.normal, nextHistory)
      | .normalTrial => (.normalTrial, nextHistory)
  | .unclean =>
      let nextStreak := history.uncleanStreak + 1
      let nextHistory := { history with uncleanStreak := nextStreak }
      match posture with
      | .recovery cause => (.recovery cause, nextHistory)
      | .normalTrial => (.recovery .trialFailed, nextHistory)
      | .normal =>
          if 0 < history.threshold && history.threshold ≤ nextStreak then
            (.recovery .crashLoop, nextHistory)
          else
            (.normal, nextHistory)

/-- Boot posture selected when starting the runtime, allowing explicit manual entry. -/
def nextBootPosture
    (persisted : BootPosture)
    (history : CrashHistory)
    (manualRecoveryRequested : Bool) : BootPosture :=
  if manualRecoveryRequested then
    .recovery .manual
  else
    match persisted with
    | .recovery cause => .recovery cause
    | .normalTrial => .normalTrial
    | .normal =>
        if 0 < history.threshold && history.threshold ≤ history.uncleanStreak then
          .recovery .crashLoop
        else
          .normal

/-- Operator promotion moves Recovery into probationary NormalTrial. -/
def promoteFromRecovery (posture : BootPosture) : BootPosture :=
  match posture with
  | .recovery _ => .normalTrial
  | other => other

/-- Probationary NormalTrial graduates to Normal only after the soak passes,
resetting `uncleanStreak` so the next boot does not re-enter `.crashLoop`. -/
def postureAfterSoak
    (posture : BootPosture)
    (history : CrashHistory)
    (soakPassed : Bool) : BootPosture × CrashHistory :=
  match posture, soakPassed with
  | .normalTrial, true => (.normal, { history with uncleanStreak := 0 })
  | other, _ => (other, history)

/-- Subsystem fencing policy for a given boot posture. -/
def subsystemPolicy (posture : BootPosture) (allowP2pInRecovery : Bool) : SubsystemPolicy :=
  match posture with
  | .recovery _ =>
      { storeAndAcp := true
      , startupSweepOnly := true
      , controlAndReadiness := true
      , observability := true
      , requestClaiming := false
      , automation := false
      , packsPluginsMcp := false
      , p2pSync := allowP2pInRecovery
      , searchIndexerAndEmbed := false
      , voiceAndMedia := false
      }
  | .normal | .normalTrial =>
      { storeAndAcp := true
      , startupSweepOnly := true
      , controlAndReadiness := true
      , observability := true
      , requestClaiming := true
      , automation := true
      , packsPluginsMcp := true
      , p2pSync := true
      , searchIndexerAndEmbed := true
      , voiceAndMedia := true
      }

theorem manual_request_always_enters_recovery
    (persisted : BootPosture) (history : CrashHistory) :
    nextBootPosture persisted history true = .recovery .manual := by
  rfl

theorem crash_loop_threshold_enters_recovery
    (history : CrashHistory)
    (h_pos : 0 < history.threshold)
    (h_thresh : history.threshold ≤ history.uncleanStreak + 1) :
    (postureAfterExit .normal history .unclean).1 = .recovery .crashLoop := by
  simp [postureAfterExit, h_pos, h_thresh]

theorem zero_threshold_never_triggers_crash_loop
    (history : CrashHistory) (h_zero : history.threshold = 0) :
    nextBootPosture .normal history false = .normal := by
  simp [nextBootPosture, h_zero]

theorem trial_unclean_exit_immediately_returns_to_recovery
    (history : CrashHistory) :
    (postureAfterExit .normalTrial history .unclean).1 = .recovery .trialFailed := by
  rfl

theorem clean_exit_resets_unclean_streak
    (posture : BootPosture) (history : CrashHistory) :
    (postureAfterExit posture history .clean).2.uncleanStreak = 0 := by
  cases posture <;> rfl

theorem promote_from_recovery_enters_trial (cause : RecoveryCause) :
    promoteFromRecovery (.recovery cause) = .normalTrial := by
  rfl

theorem soak_pass_promotes_trial_to_normal (history : CrashHistory) :
    postureAfterSoak .normalTrial history true =
      (.normal, { history with uncleanStreak := 0 }) := by
  rfl

theorem soak_pass_does_not_reenter_recovery (history : CrashHistory) :
    let (nextPosture, nextHistory) := postureAfterSoak .normalTrial history true
    nextBootPosture nextPosture nextHistory false = .normal := by
  simp [postureAfterSoak, nextBootPosture]
  omega

end Recovery.Mode

import Proofs.Runtime.Recovery.Mode
import Proofs.Conformance.Family
import Lean

namespace Recovery.Mode

deriving instance Lean.ToJson for ExitKind, SubsystemPolicy

end Recovery.Mode

namespace Conformance.RecoveryMode

open Lean
open Recovery.Mode

/-- Flat wire representation of `Recovery.Mode.BootPosture`. -/
inductive PostureKind where
  | normal
  | recoveryCrashLoop
  | recoveryTrialFailed
  | recoveryManual
  | normalTrial
  deriving Repr, DecidableEq, ToJson

def PostureKind.toBootPosture : PostureKind → BootPosture
  | .normal => .normal
  | .recoveryCrashLoop => .recovery .crashLoop
  | .recoveryTrialFailed => .recovery .trialFailed
  | .recoveryManual => .recovery .manual
  | .normalTrial => .normalTrial

def PostureKind.ofBootPosture : BootPosture → PostureKind
  | .normal => .normal
  | .recovery .crashLoop => .recoveryCrashLoop
  | .recovery .trialFailed => .recoveryTrialFailed
  | .recovery .manual => .recoveryManual
  | .normalTrial => .normalTrial

def allPostures : List PostureKind :=
  [.normal, .recoveryCrashLoop, .recoveryTrialFailed, .recoveryManual, .normalTrial]

structure PostureAfterExitInput where
  posture : PostureKind
  uncleanStreak : Nat
  threshold : Nat
  exit : ExitKind
  deriving ToJson

structure PostureStreakOutput where
  posture : PostureKind
  uncleanStreak : Nat
  deriving ToJson

structure NextBootPostureInput where
  persisted : PostureKind
  uncleanStreak : Nat
  threshold : Nat
  manualRecoveryRequested : Bool
  deriving ToJson

structure PromoteFromRecoveryInput where
  posture : PostureKind
  deriving ToJson

structure PostureAfterSoakInput where
  posture : PostureKind
  uncleanStreak : Nat
  threshold : Nat
  soakPassed : Bool
  deriving ToJson

structure SubsystemPolicyInput where
  posture : PostureKind
  allowP2pInRecovery : Bool
  deriving ToJson

@[conformance_family]
def postureAfterExit : Family PostureAfterExitInput PostureStreakOutput where
  inputs :=
    allPostures.flatMap fun posture =>
      [0, 1, 2].flatMap fun streak =>
        [0, 1, 2].flatMap fun threshold =>
          [ExitKind.clean, ExitKind.unclean].map fun exit =>
            ⟨posture, streak, threshold, exit⟩
  model := fun i =>
    let (nextPosture, nextHistory) :=
      Recovery.Mode.postureAfterExit i.posture.toBootPosture ⟨i.uncleanStreak, i.threshold⟩ i.exit
    ⟨PostureKind.ofBootPosture nextPosture, nextHistory.uncleanStreak⟩

@[conformance_family]
def nextBootPosture : Family NextBootPostureInput PostureKind where
  inputs :=
    allPostures.flatMap fun persisted =>
      [0, 1, 2].flatMap fun streak =>
        [0, 1, 2].flatMap fun threshold =>
          [false, true].map fun manual =>
            ⟨persisted, streak, threshold, manual⟩
  model := fun i =>
    PostureKind.ofBootPosture <|
      Recovery.Mode.nextBootPosture
        i.persisted.toBootPosture
        ⟨i.uncleanStreak, i.threshold⟩
        i.manualRecoveryRequested

@[conformance_family]
def promoteFromRecovery : Family PromoteFromRecoveryInput PostureKind where
  inputs := allPostures.map fun posture => ⟨posture⟩
  model := fun i =>
    PostureKind.ofBootPosture (Recovery.Mode.promoteFromRecovery i.posture.toBootPosture)

@[conformance_family]
def postureAfterSoak : Family PostureAfterSoakInput PostureStreakOutput where
  inputs :=
    allPostures.flatMap fun posture =>
      [0, 2].flatMap fun streak =>
        [false, true].map fun soakPassed =>
          ⟨posture, streak, 2, soakPassed⟩
  model := fun i =>
    let (nextPosture, nextHistory) :=
      Recovery.Mode.postureAfterSoak
        i.posture.toBootPosture
        ⟨i.uncleanStreak, i.threshold⟩
        i.soakPassed
    ⟨PostureKind.ofBootPosture nextPosture, nextHistory.uncleanStreak⟩

@[conformance_family]
def subsystemPolicy : Family SubsystemPolicyInput SubsystemPolicy where
  inputs :=
    allPostures.flatMap fun posture =>
      [false, true].map fun allowP2p =>
        ⟨posture, allowP2p⟩
  model := fun i =>
    Recovery.Mode.subsystemPolicy i.posture.toBootPosture i.allowP2pInRecovery

end Conformance.RecoveryMode

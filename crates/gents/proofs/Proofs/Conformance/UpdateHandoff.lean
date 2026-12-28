import Proofs.Runtime.RuntimeReconcile.UpdateHandoff
import Proofs.Conformance.Functions.Runtime
import Proofs.Conformance.Family
import Lean

namespace Conformance.UpdateHandoff

open Lean _root_.RuntimeReconcile.UpdateHandoff

inductive ActionKind where
  | register | acknowledge | retire | release | backup | install | installSameBuild | verify | fail

deriving instance Lean.ToJson for ActionKind

structure HandoffCase where
  phase : Phase
  action : ActionKind
  flag : Bool
  deriving ToJson

structure HandoffVerdict where
  canRestore : Bool
  canRestoreSameBuild : Bool
  next : Option Phase
  deriving ToJson

private def handoffAction : ActionKind → Bool → Action
  | .register, flag => .register flag
  | .acknowledge, _ => .acknowledge
  | .retire, flag => .retire flag
  | .release, flag => .release flag
  | .backup, flag => .backup flag
  | .install, flag => .install flag
  | .installSameBuild, flag => .installSameBuild flag
  | .verify, flag => .verify flag
  | .fail, _ => .fail

private def actionFlags : List (ActionKind × Bool) :=
  [false, true].flatMap (fun flag =>
    [(ActionKind.register, flag), (ActionKind.retire, flag), (ActionKind.release, flag),
     (ActionKind.backup, flag), (ActionKind.install, flag), (ActionKind.installSameBuild, flag),
     (ActionKind.verify, flag)]) ++
  [(ActionKind.acknowledge, false), (ActionKind.fail, false)]

@[conformance_family]
def transitions : Conformance.Family HandoffCase HandoffVerdict where
  inputs := [Phase.staged, .registered, .accepted, .retired, .released, .backedUp,
      .installed, .healthy, .failed].flatMap fun phase =>
    actionFlags.map fun (action, flag) => { phase := phase, action := action, flag := flag }
  model := fun c => {
    canRestore := canRestore c.phase c.flag false,
    canRestoreSameBuild := canRestore c.phase c.flag true,
    next := step c.phase (handoffAction c.action c.flag) }

structure PreflightCase where
  verified : Bool
  keychainCustody : Bool
  keyReadableWithoutInteraction : Bool
  deriving ToJson

structure PreflightVerdict where
  admitted : Option Phase
  registered : Option Phase
  deriving ToJson

@[conformance_family]
def preflight : Conformance.Family PreflightCase PreflightVerdict where
  inputs := [false, true].flatMap fun verified =>
    [false, true].flatMap fun keychain =>
      [false, true].map fun readable => {
        verified := verified, keychainCustody := keychain,
        keyReadableWithoutInteraction := readable }
  model := fun c => {
    admitted := _root_.RuntimeReconcile.UpdateHandoff.preflight
      c.verified c.keychainCustody c.keyReadableWithoutInteraction,
    registered := registerAfterPreflight
      c.verified c.keychainCustody c.keyReadableWithoutInteraction }

deriving instance Lean.ToJson for UpdateRetentionStatus, UpdateEntry

structure FinishedRetentionCase where
  entries : List UpdateEntry
  current : Option Nat
  inUse : Option Nat
  inUseKnown : Bool
  deriving ToJson

@[conformance_family]
def finishedRetention : Conformance.Family FinishedRetentionCase (List Nat) where
  inputs :=
    [ { entries := [], current := none, inUse := none, inUseKnown := true }
    , { entries := [⟨1, .finished⟩, ⟨2, .finished⟩], current := some 1, inUse := none,
        inUseKnown := true }
    , { entries := [⟨1, .finished⟩, ⟨2, .finished⟩, ⟨3, .finished⟩, ⟨4, .finished⟩],
        current := some 1, inUse := none, inUseKnown := true }
    , { entries := [⟨1, .finished⟩, ⟨2, .finished⟩, ⟨3, .finished⟩, ⟨4, .finished⟩],
        current := some 1, inUse := some 4, inUseKnown := true }
    , { entries := [⟨1, .active⟩, ⟨2, .finished⟩, ⟨3, .finished⟩, ⟨4, .finished⟩,
                    ⟨5, .abandonedUnlocked⟩],
        current := some 1, inUse := none, inUseKnown := true }
    , { entries := [⟨1, .finished⟩, ⟨2, .finished⟩, ⟨3, .finished⟩, ⟨4, .abandonedUnlocked⟩],
        current := some 1, inUse := some 4, inUseKnown := true }
    , { entries := [⟨1, .finished⟩, ⟨2, .finished⟩, ⟨3, .finished⟩, ⟨4, .finished⟩],
        current := some 1, inUse := none, inUseKnown := false }
    ]
  model := fun c => retainedUpdates c.entries c.current c.inUse c.inUseKnown

structure InstallSelectionCase where
  phase : Phase
  executableUpdate : Bool
  digestsMatch : Bool
  unchanged : Bool
  deriving ToJson

structure InstallSelectionVerdict where
  sameBuild : Bool
  next : Option Phase
  deriving ToJson

@[conformance_family]
def installSelection : Conformance.Family InstallSelectionCase InstallSelectionVerdict where
  inputs := [Phase.retired, .released, .backedUp, .installed].flatMap fun phase =>
    [false, true].flatMap fun executableUpdate =>
      [false, true].flatMap fun digestsMatch =>
        [false, true].map fun unchanged =>
          { phase, executableUpdate, digestsMatch, unchanged }
  model := fun c =>
    { sameBuild := isSameBuild c.executableUpdate c.digestsMatch
      next := step c.phase (installAction c.executableUpdate c.digestsMatch c.unchanged) }

end Conformance.UpdateHandoff

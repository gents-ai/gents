import Proofs.Clients.AcpAdapter
import Proofs.Clients.AuthoredOutbox
import Proofs.Clients.McpAdapter
import Proofs.Clients.PrintSignal
import Proofs.Clients.RuntimeAccess
import Proofs.Clients.ClientShell.CommandGroup
import Proofs.Clients.ClientShell.ApprovalKeyGuard
import Proofs.Clients.ClientShell.ChatReadiness
import Proofs.Clients.ClientShell.ObservationOrdering
import Proofs.Clients.ClientShell.OptimisticSend
import Proofs.Clients.ClientShell.Settings
import Proofs.Clients.ClientShell.SyncHealth
import Proofs.Clients.ServiceLifecycle
import Proofs.Conformance.Family
import Proofs.Conformance.Functions.Session
import Proofs.Conformance.Functions.Store

namespace ClientChatReadiness

deriving instance Lean.ToJson for Cause, NextAction

end ClientChatReadiness

namespace ClientShell.Settings

attribute [conformance_function] adoptSavedProjection

end ClientShell.Settings

namespace ClientShell.ApprovalKeyGuard

deriving instance Lean.ToJson for PromptRenderMatch, KeyDecision

attribute [conformance_function] decideApprovalKey

end ClientShell.ApprovalKeyGuard

namespace ClientShell.CommandGroup

deriving instance Lean.ToJson for Closing, Stop, LetGo

attribute [conformance_function] letGo admits

end ClientShell.CommandGroup

namespace ClientOptimisticSend

deriving instance Lean.ToJson for Ending

attribute [conformance_function] endedUnclaimed questionSettled

end ClientOptimisticSend

namespace ClientSyncHealth

deriving instance Lean.ToJson for Cause, NextAction

attribute [conformance_function] Cause.nextAction

end ClientSyncHealth

namespace RuntimeConnectionObservation

deriving instance Lean.ToJson for Event, SnapshotOutcome, Origin, Status

attribute [conformance_function] armedEvent armedAfter schedulesSnapshotOnArm snapshotEvent
  selectedRootSnapshot failedSnapshot reconnects selectionReads

end RuntimeConnectionObservation

namespace ClientSnapshotObservation

deriving instance Lean.ToJson for InitConfigStatus, StartupGate, StartupPhase, SettingsAnswer

attribute [conformance_function] startupGate settingsAnswered settingsReadTimedOut

end ClientSnapshotObservation

namespace ObserverResync

deriving instance Lean.ToJson for Change, Delivery, AppEvent, CollectionSettlement, Requeue,
  Settlement, Retry

attribute [conformance_function] deliver asksRetryNow requeue retry

end ObserverResync

namespace SessionRequestReload

attribute [conformance_function] derivesAlone

end SessionRequestReload

namespace ServiceLifecycle

deriving instance Lean.ToJson for Action, CallerObservation, Decision, StartDisposition,
  StatusDefinition, StatusReport

attribute [conformance_function] Action.disrupts Action.contendsWithUpdate Action.requiresCompatibleHome Action.checkLaunch unloadRefused
  CallerObservation.callerRunsOnTarget admission startDisposition discardStoreDiagnostic statusReport

end ServiceLifecycle

attribute [conformance_function] ClientAuthoredOutbox.acknowledge
deriving instance Lean.ToJson for ClientAuthoredOutbox.Reservation
attribute [conformance_function] ClientAuthoredOutbox.reserve
attribute [conformance_function] ClientAuthoredOutbox.requiresRetainedChatBinding
deriving instance Lean.ToJson for ClientAuthoredOutbox.Withdrawal
attribute [conformance_function] ClientAuthoredOutbox.withdraw

namespace ClientRuntimeAccess

deriving instance Lean.ToJson for RequestAdmission, RowOperation

attribute [conformance_function] admitRequest useRecorded rowOperation

end ClientRuntimeAccess

namespace PrintSignal

deriving instance Lean.ToJson for Phase, SignalAction, SendOutcome, PostSendAction,
  TargetObservation, TargetAction

attribute [conformance_function] signalAction postSendAction targetAction

end PrintSignal

namespace McpAdapter

deriving instance Lean.ToJson for Token, Admission, WaitStep, Close, Log, Resume, Turn, Event

attribute [conformance_function] admit waitStep closing change

structure CursorCase where
  sameLog : Bool
  cursor : Nat
  log : Log
  deriving Lean.ToJson

/-- Cursors below, at, inside and past the retained events of an empty, a full
and a trimmed log, each from this log and from another. -/
@[conformance_family]
def cursors : Conformance.Family CursorCase Resume where
  inputs :=
    [false, true].flatMap fun sameLog =>
      [({ oldest := 0, next := 0 } : Log), { oldest := 0, next := 3 }, { oldest := 4, next := 7 }].flatMap
        fun log => (List.range 9).map fun cursor => { sameLog, cursor, log }
  model := fun i => resume i.sameLog i.cursor i.log

structure AppendCase where
  capacity : Nat
  events : Nat
  deriving Lean.ToJson

/-- The retained range after appending to an empty log, below, at and past its
capacity. -/
@[conformance_family]
def appends : Conformance.Family AppendCase Log where
  inputs :=
    [1, 2, 4].flatMap fun capacity => (List.range 7).map fun events => { capacity, events }
  model := fun i =>
    (List.range i.events).foldl (fun log _ => log.append i.capacity) { oldest := 0, next := 0 }

end McpAdapter

namespace AcpAdapter

deriving instance Lean.ToJson for Method, RequestAction, TerminalState, TurnEndReason,
  PromptOutcome, GentsToolStatus, ToolStatus, ToolEmission, DeltaAction, PermissionOutcome,
  ApprovalAnswer

attribute [conformance_function] admitRequest turnOutcome toolStatus toolUpdate resolvePermission startsStream

structure StreamDeltaCase where
  prefixMatches : Bool
  emittedLen : Nat
  observedLen : Nat
  deriving Lean.ToJson

/-- Reachable empty, unchanged, growing, shrinking, and mismatched append-only
streaming observations (`prefixMatches = true` implies `emittedLen ≤ observedLen`). -/
@[conformance_family]
def streamDeltas : Conformance.Family StreamDeltaCase DeltaAction where
  inputs :=
    ([false, true].flatMap fun prefixMatches =>
      [0, 3, 6].flatMap fun emittedLen =>
        [0, 2, 3, 6, 9].map fun observedLen => { prefixMatches, emittedLen, observedLen })
    |>.filter fun c => !c.prefixMatches || c.emittedLen ≤ c.observedLen
  model := fun i => streamDelta i.prefixMatches i.emittedLen i.observedLen

end AcpAdapter

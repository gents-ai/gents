import Proofs.Clients.AuthoredOutbox
import Proofs.Clients.PrintSignal
import Proofs.Clients.RuntimeAccess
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

namespace ClientOptimisticSend

deriving instance Lean.ToJson for Ending

attribute [conformance_function] endedUnclaimed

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

deriving instance Lean.ToJson for RequestAdmission

attribute [conformance_function] admitRequest useRecorded

end ClientRuntimeAccess

namespace PrintSignal

deriving instance Lean.ToJson for Phase, SignalAction, SendOutcome, PostSendAction,
  TargetObservation, TargetAction

attribute [conformance_function] signalAction postSendAction targetAction

end PrintSignal

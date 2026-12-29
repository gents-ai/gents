import Proofs.Session.Request.CrossActorAuthorization
import Proofs.Session.TranscriptInputOrigin
import Proofs.Conformance.Family
import Proofs.Conformance.ScheduleCadence
import Proofs.Session.AgentSession
import Proofs.Session.AttachmentStaging
import Proofs.Session.Client.Types
import Proofs.Session.CommandPolicy.ArtifactAuthority
import Proofs.Session.CommandPolicy.Sandbox
import Proofs.Session.DurableLineage
import Proofs.Session.Enrollment.RequestAdmission
import Proofs.Session.Enrollment.RequestInput
import Proofs.Session.ManagedExec.Ownership
import Proofs.Session.Operations
import Proofs.Session.PromptAssembly.ClaudeCache
import Proofs.Session.Request.BacklogStop
import Proofs.Session.Request.PreclaimBoundary
import Proofs.Session.Request.State
import Proofs.Session.RequestExecutionLease.State
import Proofs.Session.SearchIndex
import Proofs.Session.SourceFieldFill

deriving instance Lean.ToJson for ClientTurnState

deriving instance Lean.ToJson for RequestState

attribute [conformance_function] ClientTurnState.isTerminal

namespace RequestContext

deriving instance Lean.ToJson for TtlObservation, PendingDisposition

attribute [conformance_function] pendingDisposition watcherRefuses

end RequestContext

namespace RequestBacklog

deriving instance Lean.ToJson for RefusedSession, StopStep

attribute [conformance_function] refusedSession stopStep

end RequestBacklog

namespace AgentSession

deriving instance Lean.ToJson for KeyOrder

attribute [conformance_function] newerByKeys

end AgentSession

namespace AttachmentStaging

deriving instance Lean.ToJson for Decision, ReadOutcome

attribute [conformance_function] decide readOutcome

end AttachmentStaging

namespace CommandPolicy

deriving instance Lean.ToJson for ExecutionMode

attribute [conformance_function] ExecutionMode.meet protectsCredentials effectiveModeForRun

end CommandPolicy

namespace Enrollment

deriving instance Lean.ToJson for TriggerSourceObservation

attribute [conformance_function] unrestrictedRunAdmitted automatedTriggerAvailable

end Enrollment

namespace ManagedExec

deriving instance Lean.ToJson for ProcessObservation, StopOutcome, CancelReply

attribute [conformance_function] mayTerminate retainProcessRecord cancelReply stopOutcome

end ManagedExec

namespace DurableLineage

deriving instance Lean.ToJson for CauseLoad, ResultRead, EffectRead, CreationOutcome

attribute [conformance_function] creationVerdict

end DurableLineage

namespace PromptAssembly.ClaudeCache

deriving instance Lean.ToJson for Ttl

attribute [conformance_function] ttl

end PromptAssembly.ClaudeCache

namespace RequestExecutionLease

deriving instance Lean.ToJson for Outcome, RenewalAttemptResult, RenewalLoopAction

attribute [conformance_function] Outcome.requestState providerEofIsFailure retryWakeDispatches
  renewalAttemptDisposition

end RequestExecutionLease

namespace SessionOperations

deriving instance Lean.ToJson for DeliveryChoice, Delivery, Matches, Lookup, ReissueKind,
  ReissueParent, ReissueDecision, WaitRead, WaitDisposition

attribute [conformance_function] resolveDelivery requestLookup waitDisposition reissueDecision interruptSettled

end SessionOperations

namespace TranscriptInputOrigin

deriving instance Lean.ToJson for Kind

attribute [conformance_function] classification

end TranscriptInputOrigin

namespace SessionSearchIndex

deriving instance Lean.ToJson for Backlog, RequestActivity, TriggerKind, TailOwnership,
  IndexDecision, WatermarkCheck, CommitDecision, CutCheck, SessionContents, RebuildDecision,
  SweepCause, SweepOwed, SweepAge, SweepDecision

attribute [conformance_function] decideIndex decideCommit decideRebuild recutImport decideSweep

end SessionSearchIndex

namespace Session.SourceFieldFill

deriving instance Lean.ToJson for TargetSchema, CapturedText, FilterRole, FilterPresence,
  FilterDisposition

attribute [conformance_function] decodeAdmitted queryFilterDisposition

end Session.SourceFieldFill

namespace Request.CrossActorAuthorization.WatcherReport
deriving instance Lean.ToJson for Rejection
attribute [conformance_function] confirmed report
end Request.CrossActorAuthorization.WatcherReport

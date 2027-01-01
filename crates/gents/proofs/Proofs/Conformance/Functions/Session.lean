import Proofs.Session.Request.CrossActorAuthorization
import Proofs.Session.TranscriptInputOrigin
import Proofs.Conformance.Family
import Proofs.Session.AgentSession
import Proofs.Session.AttachmentStaging
import Proofs.Session.Client.Types
import Proofs.Session.CommandPolicy.ArtifactAuthority
import Proofs.Session.CommandPolicy.Sandbox
import Proofs.Session.DurableLineage
import Proofs.Session.Enrollment.RequestInput
import Proofs.Session.HistoryPaging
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

attribute [conformance_function] unrestrictedRunAdmitted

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

attribute [conformance_function] decideIndex decideCommit decideRebuild importOwnsIndex decideSweep

end SessionSearchIndex

namespace SessionHistoryPaging

deriving instance Lean.ToJson for Position

structure StartCase where
  cursor : Option Position
  fromSequence : Option Nat
  deriving Lean.ToJson

/-- No cursor, one between messages and one inside a message, each with a range
starting nowhere, before, at and after it. -/
@[conformance_family]
def starts : Conformance.Family StartCase Position where
  inputs :=
    [none, some ⟨3, 0⟩, some ⟨3, 5⟩].flatMap fun cursor =>
      [none, some 0, some 2, some 3, some 4].map fun fromSequence => { cursor, fromSequence }
  model := fun i => start i.cursor i.fromSequence

structure NextCase where
  read : Position
  length : Nat
  part : Nat
  deriving Lean.ToJson

/-- An empty text and texts shorter than, equal to and longer than one part,
read from the start, inside and past the end. -/
@[conformance_family]
def nexts : Conformance.Family NextCase Position where
  inputs :=
    [0, 4, 9].flatMap fun offset =>
      [0, 3, 4, 5, 8, 9].map fun length => { read := ⟨2, offset⟩, length, part := 4 }
  model := fun i => next i.read i.length i.part

end SessionHistoryPaging

namespace Session.SourceFieldFill

deriving instance Lean.ToJson for TargetSchema, CapturedText, FilterRole, FilterPresence,
  FilterDisposition

attribute [conformance_function] decodeAdmitted queryFilterDisposition

end Session.SourceFieldFill

namespace Request.CrossActorAuthorization.WatcherReport
deriving instance Lean.ToJson for Rejection
attribute [conformance_function] confirmed report
end Request.CrossActorAuthorization.WatcherReport

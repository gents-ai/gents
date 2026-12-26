import Proofs.Automation.Mailbox.Operations
import Proofs.Automation.Mailbox.State
import Proofs.Automation.Mailbox.Notification
import Proofs.Automation.RuntimeReconcile.State
import Proofs.Automation.Triggers.ManualRun
import Proofs.Automation.Triggers.CommandRun
import Proofs.Automation.GoalAutomation.ReadinessGate
import Proofs.Automation.GoalAutomation.Operations
import Proofs.Automation.Triggers.MaterializedLineage
import Proofs.Automation.Triggers.SourceFieldCapture
import Proofs.Automation.EventDelivery.ReadAccess
import Proofs.Automation.Process
import Proofs.Conformance.Family

namespace ProcessState
deriving instance Lean.ToJson for ActionTag
end ProcessState
deriving instance Lean.ToJson for ProcessState

namespace Mailbox
deriving instance Lean.ToJson for Status, Handling, AnswerScope
end Mailbox

namespace Mailbox.Operations
deriving instance Lean.ToJson for ListScope, DismissDecision, ReplyKind, ReplyDecision,
  UpdateDecision, DeleteDecision
end Mailbox.Operations

namespace Triggers.ManualRun
deriving instance Lean.ToJson for Presence, RunDecision, Matches, ScheduleDecision, TitleKind
end Triggers.ManualRun

namespace Triggers.CommandRun
deriving instance Lean.ToJson for Admission, ManualRunState, ManualTaskState, ManualClaimDecision,
  BootRecoveryDecision
end Triggers.CommandRun

namespace Triggers.SourceFieldCapture
deriving instance Lean.ToJson for FieldRole, ValueKind, CaptureOutcome
end Triggers.SourceFieldCapture

namespace RuntimeState
deriving instance Lean.ToJson for ConfigurationAdmission, StaleRefusalAdmission
end RuntimeState

namespace Goals
deriving instance Lean.ToJson for Decision
deriving instance Lean.ToJson for Status
end Goals

namespace GoalAutomation.Operations
deriving instance Lean.ToJson for Actor, Session, Existing, Claim, StartDecision, Target,
  FieldChange, Reason, SetDecision
end GoalAutomation.Operations

deriving instance Lean.ToJson for TriggerKind
deriving instance Lean.ToJson for Enrollment.AgentRequestAdmissionKind

namespace MaterializedLineage
deriving instance Lean.ToJson for ProvenanceRefusal, Fire, Materialized

@[conformance_family]
def materialization : Conformance.Family Fire Materialized where
  inputs := fires
  model := materialize
end MaterializedLineage

attribute [conformance_function]
  ProcessState.next
  Mailbox.Notification.sameAnswerScope
  Mailbox.Status.terminal
  Mailbox.Operations.serves
  Mailbox.Operations.dismissDecision
  Mailbox.Operations.replyDecision
  Mailbox.Operations.updateDecision
  Mailbox.Operations.deleteDecision
  RuntimeState.configurationAdmission
  RuntimeState.workspaceRootUnavailableAdmission
  RuntimeState.unassignedAgentAdmission
  Triggers.ManualRun.runDecision
  Triggers.ManualRun.commandOptionsAllowed
  Triggers.ManualRun.scheduleDecision
  Triggers.ManualRun.sessionTitle
  Triggers.CommandRun.admit
  Triggers.CommandRun.deliveryAllowed
  Triggers.CommandRun.manualClaimDecision
  Triggers.CommandRun.bootRecoveryDecision
  Triggers.SourceFieldCapture.capture
  GoalAutomation.ReadinessGate.publishes
  GoalAutomation.Operations.startDecision
  GoalAutomation.Operations.setDecision

namespace EventDelivery.ReadAccess

deriving instance Lean.ToJson for SourceProbeOutcome, ProbeAction, Step, TraceInput, StepObservation

attribute [conformance_function] classifyProbe probeAction cursorMayAdvance

@[conformance_family]
def readAccessTrace : Conformance.Family TraceInput (List StepObservation) where
  inputs := traceInputs
  model := runTrace

end EventDelivery.ReadAccess

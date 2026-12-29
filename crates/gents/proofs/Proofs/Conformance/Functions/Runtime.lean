import Proofs.Runtime.BackendHealth.Observation
import Proofs.Runtime.Eval
import Proofs.Runtime.RuntimeReconcile.HttpAccess
import Proofs.Runtime.RuntimeReconcile.MetricsScrapeAccess
import Proofs.Runtime.RuntimeReconcile.UpdateHandoff
import Proofs.Runtime.RouterSend
import Proofs.Conformance.Family

namespace Proofs.BackendHealth
deriving instance Lean.ToJson for HealthState, Event, ProbeOutcome
end Proofs.BackendHealth

namespace RuntimeReconcile.HttpAccess
deriving instance Lean.ToJson for Identity
end RuntimeReconcile.HttpAccess

namespace RuntimeReconcile.MetricsScrapeAccess
deriving instance Lean.ToJson for Bind
end RuntimeReconcile.MetricsScrapeAccess

namespace RuntimeReconcile.MetricsScrapeAccess
deriving instance Lean.ToJson for Decision
end RuntimeReconcile.MetricsScrapeAccess

namespace RuntimeReconcile.UpdateHandoff
deriving instance Lean.ToJson for Phase, Registrant, HelperRegistration,
  UpdateRetentionStatus, PrunePayloadAction
end RuntimeReconcile.UpdateHandoff

namespace RouterSend
deriving instance Lean.ToJson for Action
end RouterSend

attribute [conformance_function]
  Eval.embeddedHostBashAdmitted
  RouterSend.action
  Proofs.BackendHealth.HealthState.blocksRouting
  Proofs.BackendHealth.awaitProbeRequest
  Proofs.BackendHealth.probeEvent
  RuntimeReconcile.MetricsScrapeAccess.decide
  RuntimeReconcile.MetricsScrapeAccess.bindAllowed
  RuntimeReconcile.HttpAccess.mcpQueryReadsAs
  RuntimeReconcile.UpdateHandoff.helperRegistration
  RuntimeReconcile.UpdateHandoff.statusTakesLock
  RuntimeReconcile.UpdateHandoff.classifyUpdateStatus
  RuntimeReconcile.UpdateHandoff.pruneEntryDecision
  RuntimeReconcile.UpdateHandoff.installSelectedStep

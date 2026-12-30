import Proofs.Conformance.Contracts.Json.Vocabularies
import Proofs.Conformance.ClaudeAuditStop
import Proofs.Conformance.Contracts.Json.ComposedInvariants
import Proofs.Conformance.Contracts.Json.Workspace
import Proofs.Conformance.GoalOperatorResumeProfiles
import Proofs.Conformance.Identity.Delegation
import Proofs.Conformance.Identity.NodeFileRequests
import Proofs.Conformance.Identity.OwnerStaged
import Proofs.Conformance.InterruptedDiagnostic
import Proofs.Conformance.PathNamespace
import Proofs.Conformance.PluginJobStep
import Proofs.Conformance.RootCandidates.BashSelection
import Proofs.Conformance.RootCandidates.StartupAdmission
import Proofs.Conformance.SessionRecap
import Proofs.Conformance.SessionReplyPreview
import Proofs.Conformance.ToolDispatch
import Proofs.Conformance.ToolTimeouts
import Proofs.Conformance.TriggerDelivery
import Proofs.Conformance.UsageRead
import Proofs.Store.Identity.DelegatedFinality

namespace Conformance.Contracts.Shards.S06

set_option maxHeartbeats 1000000 in
conformance_shard_entries entries

end Conformance.Contracts.Shards.S06

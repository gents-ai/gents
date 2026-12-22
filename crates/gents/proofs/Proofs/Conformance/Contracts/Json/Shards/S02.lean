import Proofs.Conformance.Contracts.Json.Vocabularies
import Proofs.Conformance.BackgroundWaitChange
import Proofs.Conformance.ClientViewForward
import Proofs.Conformance.CommandIsolation
import Proofs.Conformance.CompletionBudget
import Proofs.Conformance.CompletionWrapUp
import Proofs.Conformance.Contracts.Json.AggregateBudget
import Proofs.Conformance.Functions.P2P
import Proofs.Conformance.Identity.AgentBlockSigning
import Proofs.Conformance.Identity.EvalRecords
import Proofs.Conformance.InferenceViews
import Proofs.Conformance.P2pAdministration
import Proofs.Conformance.PluginApproval
import Proofs.Conformance.PluginResources
import Proofs.Conformance.RequestEncoding
import Proofs.Conformance.RequestEnd
import Proofs.Conformance.RootCandidates.CompletionLoop
import Proofs.Conformance.SessionCustody
import Proofs.Conformance.SurfacePublication
import Proofs.Conformance.ToolRoot
import Proofs.Conformance.ToolSurfaceFailure
import Proofs.Conformance.TurnProgress
import Proofs.Conformance.WorkspacePathCapability
import Proofs.Session.Request.RemoteDelivery

namespace Conformance.Contracts.Shards.S02

set_option maxHeartbeats 1000000 in
conformance_shard_entries entries

end Conformance.Contracts.Shards.S02

import Proofs.Tools.Identity.Configuration
import Proofs.Tools.Lsp.Types
import Proofs.Tools.Lsp.ServerStart
import Proofs.Tools.Lsp.Sandbox
import Proofs.Tools.MCPHealth.Coupling
import Proofs.Tools.MCPHealth.Recovery
import Proofs.Tools.ToolPolicy.OperatorPaths
import Proofs.Tools.ToolPolicy.PluginCalls
import Proofs.Tools.ToolPolicy.PluginServiceLifecycle
import Proofs.Tools.ToolPolicy.CallEnvelope
import Proofs.Tools.ToolPolicy.WorkspacePermissions
import Proofs.Tools.ToolPolicy.AdvertisedSurface
import Proofs.Tools.SelfConfig.ToolsSave
import Proofs.Tools.SelfConfig.TriggerDestination
import Proofs.Tools.WorkspaceRootOperations
import Proofs.Tools.SchemaCollections
import Proofs.Tools.SourceInstall
import Proofs.Conformance.Family
import Proofs.Conformance.Functions.Documents
import Proofs.Conformance.Functions.Pack

namespace Lsp
deriving instance Lean.ToJson for LspAction
end Lsp

namespace ToolPolicy
deriving instance Lean.ToJson for FileCap

@[conformance_vocabulary]
def FileCap.wireName : FileCap → String
  | .off => "Off"
  | .readOnly => "ReadOnly"
  | .readWrite => "ReadWrite"
end ToolPolicy

namespace Proofs.MCPHealth
deriving instance Lean.ToJson for HealthState
end Proofs.MCPHealth

namespace ToolExecution
deriving instance Lean.ToJson for Health
end ToolExecution

namespace ToolPolicy.CallEnvelope
deriving instance Lean.ToJson for Path, Source, Cancel, Seen
end ToolPolicy.CallEnvelope

namespace ToolPolicy.WorkspacePermissions
deriving instance Lean.ToJson for CheckSite, GoverningSettings
end ToolPolicy.WorkspacePermissions

attribute [conformance_function]
  Identity.Configuration.ordinaryMutationAllowed
  Identity.Configuration.clientSignedWriteMayRetry
  Lsp.LspAction.mutates
  Lsp.LspAction.mayColdStart
  Lsp.serverSandbox
  ToolPolicy.OperatorPaths.commandGuardAllows
  ToolPolicy.PluginCalls.available
  ToolPolicy.CallEnvelope.derive
  ToolPolicy.PluginCalls.describable
  ToolPolicy.PluginCalls.structuredByDefault
  ToolPolicy.WorkspacePermissions.governingSettings
  ToolPolicy.WorkspacePermissions.approvalGateActive
  ToolPolicy.AdvertisedSurface.dbAdvertisedVerbs
  ToolPolicy.AdvertisedSurface.dbP2pAdvertisesMutate
  ToolPolicy.AdvertisedSurface.lspAdvertisedActions
  ToolPolicy.AdvertisedSurface.agentAdvertisedVerbs
  ToolPolicy.AdvertisedSurface.goalAdvertisedVerbs
  Proofs.MCPHealth.healthProjection
  SchemaCollections.listed

namespace DocumentOperations

deriving instance Lean.ToJson for FieldUpdate, FieldAfter, WriteMode, WriteOutcome,
  OwnerCount, OwnerResolution, ImportOutcome, EndpointScheme, EndpointHost, EndpointStorage,
  Toggle, StoredToggle

attribute [conformance_function] fieldAfter writeOutcome ownerResolution importOutcome
  endpointStorage defaultsPath enabledAfterRegister sendNodeDidAfterRegister

end DocumentOperations

namespace SelfConfig.ToolsSave

deriving instance Lean.ToJson for Reach, SharedOutcome, Outcome, SettingChange

attribute [conformance_function] holdsOperatorGrant ownControlBinds sharedOutcome outcome
  dropRefused

end SelfConfig.ToolsSave

namespace SelfConfig.TriggerDestination

deriving instance Lean.ToJson for CallerSession, Outcome

attribute [conformance_function] resolve

end SelfConfig.TriggerDestination

namespace WorkspaceRootOperations

deriving instance Lean.ToJson for Stored, Toggle, NameUpdate, ReaderSubject, ReaderChange,
  ReaderDecision, CreateRootCoverage, CreateRootAction, Refusal, Recovery

attribute [conformance_function]
  enabledAfter
  writesDisplayName
  readerDecision
  createRootAction
  Refusal.recovery

structure RetargetInput where
  selectingContexts : Nat
  deriving Lean.ToJson

@[conformance_family]
def retargetAllowedCases : Conformance.Family RetargetInput Bool where
  inputs := (List.range 4).map fun n => { selectingContexts := n }
  model := fun i => retargetAllowed i.selectingContexts

end WorkspaceRootOperations

namespace SourceInstall

deriving instance Lean.ToJson for
  WorkspaceRead, ReceiptRead, ArtifactRead, PreviewRead, Step, Fix, Grant, Chain

attribute [conformance_function]
  admission selectStep refusalFix buildGrants installGrants chain publishedAlone

end SourceInstall

attribute [conformance_function] Proofs.MCPHealth.McpCatalog.reusable Proofs.MCPHealth.McpCatalog.publish

deriving instance Lean.ToJson for Proofs.MCPHealth.Recovery.StrikeCause,
  Proofs.MCPHealth.Recovery.Listing, Proofs.MCPHealth.Recovery.Presentation

attribute [conformance_function] Proofs.MCPHealth.Recovery.probeReleasesPark
  Proofs.MCPHealth.Recovery.presentation

namespace ToolPolicy.PluginServiceLifecycle

deriving instance Lean.ToJson for
  RuntimePhase, CachedEntry, PrepareAction, InstalledState, ReconcileAction,
  PublishAction, StateDirDisposition, ControlRecycleAction, StaleRunDirAction

attribute [conformance_function]
  prepareDecision
  reconcileDecision
  publishDecision
  stateDirDisposition
  controlRecycleDecision
  staleRunDirAction

structure DiagnosticRetentionInput where
  newestFirst : List Nat
  deriving Lean.ToJson

@[conformance_family]
def retainedDiagnosticRunDirsCases : Conformance.Family DiagnosticRetentionInput (List Nat) where
  inputs := [
    { newestFirst := [] },
    { newestFirst := [1, 2, 3, 4] },
    { newestFirst := [10, 9, 8, 7, 6, 5] },
  ]
  model := fun i => retainedDiagnosticRunDirs i.newestFirst

end ToolPolicy.PluginServiceLifecycle

namespace ToolPolicy.PluginCalls

deriving instance Lean.ToJson for ParentOutputShape, MergeForwardedPlan

attribute [conformance_function] mergeForwardedParts

structure AdmitForwardedPartInput where
  currentCount : Nat
  currentBytes : Nat
  partBytes : Nat
  deriving Lean.ToJson

@[conformance_family]
def admitForwardedPartCases : Conformance.Family AdmitForwardedPartInput Bool where
  inputs := [
    { currentCount := 0, currentBytes := 0, partBytes := 1024 },
    { currentCount := 7, currentBytes := 0, partBytes := 1024 },
    { currentCount := 8, currentBytes := 0, partBytes := 1024 },
    { currentCount := 0, currentBytes := 0, partBytes := maxForwardedTotalBytes },
    { currentCount := 0, currentBytes := 0, partBytes := maxForwardedTotalBytes + 1 },
    { currentCount := 2, currentBytes := maxForwardedTotalBytes - 10, partBytes := 10 },
    { currentCount := 2, currentBytes := maxForwardedTotalBytes - 10, partBytes := 11 },
  ]
  model := fun i => admitForwardedPart i.currentCount i.currentBytes i.partBytes

end ToolPolicy.PluginCalls

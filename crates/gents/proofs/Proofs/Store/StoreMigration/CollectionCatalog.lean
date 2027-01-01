import Lean

namespace StoreMigration

inductive CollectionDisposition where
  | durable | ephemeralDrop | reindexableDrop | retiredDrop
  deriving DecidableEq, Lean.ToJson

inductive Collection where
  | accountDeviceGroup | isolatedWorkspace | network | node | sourceWorkspace
  | agent | agentContext | agentTarget | backendCredential | callback | callbackBinding
  | callbackModule | certifiedAssignmentState | clientAuthoredSubmission | clientOutboxSequence
  | clientRuntimeAccessRequest | compactionConfig | dataPlanePairingDesired
  | datastoreToolSurface | defaultAgentSelection | enrollmentOperatorNonce
  | enrollmentRenewalIntent | enrollmentRenewalOffer | enrollmentRenewalPolicy | evalDefinition
  | evalRun | evalTrial | evalVerdict | eventSource | eventSourceCursor | fileInventoryProgress
  | fileInventoryReply | fileInventoryRequest | inferenceBackend | inferenceBackendMetadata
  | inferenceExecution | inferenceProfile | inferenceRetryPolicy | inferenceSampling
  | networkAdminPin | networkAuthorizationRevision | networkEnrollmentDecision
  | networkEnrollmentGrant | networkEnrollmentRequest | networkEnrollmentRouteReceipt
  | nodeDirectoryEntry | nodeReadiness | nodeRuntime | oauthCredential | optimizationJob
  | packInstallation | page | peerPairingApplied | peerPairingDesired | peerRegistry
  | pendingChatSubmission | projectionAcpBinding | repositoryPlacement | schedule | skill | task
  | tenant | toolServiceHealthState | toolServiceRegistry | tools | trigger | voiceDictionary
  | voiceProfile | workspacePlacement | workspaceRoot
  | agentMemoryAlias | agentMemoryAliasGuard | agentMemoryAttempt | agentMemoryOutcome
  | agentMemoryProblem | agentSession | callbackInvocation | callbackResult | eventGroupState
  | externalImportCursor | inferenceBackendObservation | packSecret | sourceFile
  | tenantRegistration
  | agentSessionGoalControl | agentSessionInputEdit | agentSessionInterrupt | attachment
  | goalCreationClaim | renderedRequestBlock | sessionAccessGrant | sessionSearchChunk
  | agentRequest | agentToolCall
  | agentMemory | agentMessage | agentOutputSegment | agentRequestBackendWait
  | agentRequestRetryBudget | agentSessionGoalReceipt | agentToolControl | commandTaskRun
  | compactionEntry | fireOutcome | goal | goalObservation | inferenceCall
  | providerContextReduction | pruneEntry | renderedRequest | sourceReceipt | toolFileChange
  | toolFileContent | triggerFire | workspaceBinding | workspaceReceipt
  | agentToolControlClaim | goalStopPolicy | owedDelivery | toolFileInventory
  | question | questionAnswer
  | mailboxItem
  deriving DecidableEq, Lean.ToJson

structure CollectionBinding where
  disposition : CollectionDisposition
  tier : Nat
  resource : Option String

/-- Target SDL bindings. Dropping transient work assumes a drained, stopped home,
including settled deliveries and client journals. Retired types have no target binding. -/
def binding : Collection → CollectionBinding
  | .accountDeviceGroup => ⟨.durable, 0, some "device_groups"⟩
  | .isolatedWorkspace => ⟨.durable, 2, some "workspaces"⟩
  | .network => ⟨.durable, 1, some "enrollment_records"⟩
  | .node => ⟨.durable, 0, some "nodes"⟩
  | .sourceWorkspace => ⟨.durable, 0, some "source_workspaces"⟩
  | .agent => ⟨.durable, 1, some "agents"⟩
  | .agentContext => ⟨.durable, 1, some "configuration"⟩
  | .agentTarget => ⟨.durable, 1, some "configuration"⟩
  | .backendCredential => ⟨.durable, 1, some "secret_configuration"⟩
  | .callback => ⟨.durable, 1, some "configuration"⟩
  | .callbackBinding => ⟨.durable, 1, some "configuration"⟩
  | .callbackModule => ⟨.durable, 1, some "configuration"⟩
  | .certifiedAssignmentState => ⟨.durable, 1, some "configuration"⟩
  | .clientAuthoredSubmission => ⟨.ephemeralDrop, 1, some "journals"⟩
  | .clientOutboxSequence => ⟨.ephemeralDrop, 1, some "journals"⟩
  | .clientRuntimeAccessRequest => ⟨.ephemeralDrop, 1, some "operations"⟩
  | .compactionConfig => ⟨.durable, 1, some "configuration"⟩
  | .dataPlanePairingDesired => ⟨.durable, 1, some "application_pairings"⟩
  | .datastoreToolSurface => ⟨.durable, 1, some "configuration"⟩
  | .defaultAgentSelection => ⟨.durable, 1, some "default_agent_selections"⟩
  | .enrollmentOperatorNonce => ⟨.ephemeralDrop, 1, some "operations"⟩
  | .enrollmentRenewalIntent => ⟨.durable, 1, some "enrollment_records"⟩
  | .enrollmentRenewalOffer => ⟨.durable, 1, some "enrollment_records"⟩
  | .enrollmentRenewalPolicy => ⟨.durable, 1, some "operations"⟩
  | .evalDefinition => ⟨.durable, 1, some "configuration"⟩
  | .evalRun => ⟨.durable, 1, some "operations"⟩
  | .evalTrial => ⟨.durable, 1, some "operations"⟩
  | .evalVerdict => ⟨.durable, 1, some "operations"⟩
  | .eventSource => ⟨.durable, 1, some "configuration"⟩
  | .eventSourceCursor => ⟨.durable, 1, some "configuration"⟩
  | .fileInventoryProgress => ⟨.ephemeralDrop, 1, some "file_images"⟩
  | .fileInventoryReply => ⟨.ephemeralDrop, 1, some "file_images"⟩
  | .fileInventoryRequest => ⟨.durable, 1, some "configuration"⟩
  | .inferenceBackend => ⟨.durable, 1, some "secret_configuration"⟩
  | .inferenceBackendMetadata => ⟨.durable, 1, some "shared_inference_backends"⟩
  | .inferenceExecution => ⟨.durable, 1, some "configuration"⟩
  | .inferenceProfile => ⟨.durable, 1, some "configuration"⟩
  | .inferenceRetryPolicy => ⟨.durable, 1, some "configuration"⟩
  | .inferenceSampling => ⟨.durable, 1, some "configuration"⟩
  | .networkAdminPin => ⟨.durable, 1, some "operations"⟩
  | .networkAuthorizationRevision => ⟨.durable, 1, some "enrollment_records"⟩
  | .networkEnrollmentDecision => ⟨.durable, 1, some "enrollment_records"⟩
  | .networkEnrollmentGrant => ⟨.durable, 1, some "operations"⟩
  | .networkEnrollmentRequest => ⟨.durable, 1, some "enrollment_records"⟩
  | .networkEnrollmentRouteReceipt => ⟨.durable, 1, some "enrollment_records"⟩
  | .nodeDirectoryEntry => ⟨.durable, 1, some "scoped_discovery"⟩
  | .nodeReadiness => ⟨.ephemeralDrop, 1, some "operations"⟩
  | .nodeRuntime => ⟨.ephemeralDrop, 1, some "operations"⟩
  | .oauthCredential => ⟨.durable, 1, some "secret_configuration"⟩
  | .optimizationJob => ⟨.durable, 1, some "operations"⟩
  | .packInstallation => ⟨.durable, 1, some "configuration"⟩
  | .page => ⟨.durable, 1, some "configuration"⟩
  | .peerPairingApplied => ⟨.durable, 1, some "pairing_observations"⟩
  | .peerPairingDesired => ⟨.durable, 1, some "pairing_observations"⟩
  | .peerRegistry => ⟨.durable, 1, some "discovery"⟩
  | .pendingChatSubmission => ⟨.ephemeralDrop, 1, some "journals"⟩
  | .projectionAcpBinding => ⟨.durable, 1, some "configuration"⟩
  | .repositoryPlacement => ⟨.durable, 1, some "configuration"⟩
  | .schedule => ⟨.durable, 1, some "configuration"⟩
  | .skill => ⟨.durable, 1, some "configuration"⟩
  | .task => ⟨.durable, 1, some "configuration"⟩
  | .tenant => ⟨.durable, 1, some "tenants"⟩
  | .toolServiceHealthState => ⟨.ephemeralDrop, 1, some "operations"⟩
  | .toolServiceRegistry => ⟨.durable, 1, some "configuration"⟩
  | .tools => ⟨.durable, 1, some "configuration"⟩
  | .trigger => ⟨.durable, 1, some "configuration"⟩
  | .voiceDictionary => ⟨.durable, 1, some "configuration"⟩
  | .voiceProfile => ⟨.durable, 1, some "configuration"⟩
  | .workspacePlacement => ⟨.durable, 1, some "workspace_children"⟩
  | .workspaceRoot => ⟨.durable, 1, some "workspace_roots"⟩
  | .agentMemoryAlias => ⟨.durable, 2, some "agent_memory"⟩
  | .agentMemoryAliasGuard => ⟨.durable, 2, some "agent_memory"⟩
  | .agentMemoryAttempt => ⟨.durable, 2, some "agent_memory"⟩
  | .agentMemoryOutcome => ⟨.durable, 2, some "agent_memory"⟩
  | .agentMemoryProblem => ⟨.durable, 2, some "agent_memory"⟩
  | .agentSession => ⟨.durable, 2, some "sessions"⟩
  | .callbackInvocation => ⟨.durable, 2, some "agent_children"⟩
  | .callbackResult => ⟨.durable, 2, some "agent_children"⟩
  | .eventGroupState => ⟨.durable, 2, some "agent_children"⟩
  | .externalImportCursor => ⟨.durable, 2, some "agent_children"⟩
  | .inferenceBackendObservation => ⟨.reindexableDrop, 2, some "configuration"⟩
  | .packSecret => ⟨.durable, 2, some "tenant_secret_configuration"⟩
  | .sourceFile => ⟨.durable, 2, some "source_files"⟩
  | .tenantRegistration => ⟨.durable, 2, some "tenant_registrations"⟩
  | .agentSessionGoalControl => ⟨.durable, 3, some "goal_controls"⟩
  | .agentSessionInputEdit => ⟨.durable, 3, some "goal_controls"⟩
  | .agentSessionInterrupt => ⟨.durable, 3, some "session_interrupts"⟩
  | .attachment => ⟨.durable, 3, some "children"⟩
  | .goalCreationClaim => ⟨.ephemeralDrop, 3, some "children"⟩
  | .renderedRequestBlock => ⟨.durable, 3, some "children"⟩
  | .sessionAccessGrant => ⟨.durable, 3, some "session_access_grants"⟩
  | .sessionSearchChunk => ⟨.reindexableDrop, 3, some "children"⟩
  | .agentRequest => ⟨.durable, 4, some "delivered_requests"⟩
  | .agentToolCall => ⟨.durable, 4, some "children"⟩
  | .agentMemory => ⟨.durable, 5, some "agent_memory_facts"⟩
  | .agentMessage => ⟨.durable, 5, some "children"⟩
  | .agentOutputSegment => ⟨.durable, 5, some "children"⟩
  | .agentRequestBackendWait => ⟨.ephemeralDrop, 5, some "children"⟩
  | .agentRequestRetryBudget => ⟨.durable, 5, some "request_retry_budgets"⟩
  | .agentSessionGoalReceipt => ⟨.durable, 5, some "goal_receipts"⟩
  | .agentToolControl => ⟨.durable, 5, some "children"⟩
  | .commandTaskRun => ⟨.durable, 5, some "command_task_runs"⟩
  | .compactionEntry => ⟨.durable, 5, some "children"⟩
  | .fireOutcome => ⟨.durable, 5, some "children"⟩
  | .goal => ⟨.durable, 5, some "children"⟩
  | .goalObservation => ⟨.durable, 5, some "children"⟩
  | .inferenceCall => ⟨.durable, 5, some "children"⟩
  | .providerContextReduction => ⟨.durable, 5, some "children"⟩
  | .pruneEntry => ⟨.durable, 5, some "children"⟩
  | .renderedRequest => ⟨.durable, 5, some "children"⟩
  | .sourceReceipt => ⟨.durable, 5, some "source_receipts"⟩
  | .toolFileChange => ⟨.durable, 5, some "file_images"⟩
  | .toolFileContent => ⟨.durable, 5, some "file_images"⟩
  | .triggerFire => ⟨.durable, 5, some "children"⟩
  | .workspaceBinding => ⟨.durable, 5, some "workspace_children"⟩
  | .workspaceReceipt => ⟨.durable, 5, some "workspace_children"⟩
  | .agentToolControlClaim => ⟨.ephemeralDrop, 6, some "children"⟩
  | .goalStopPolicy => ⟨.durable, 6, some "goal_policies"⟩
  | .owedDelivery => ⟨.durable, 6, some "owed_deliveries"⟩
  | .toolFileInventory => ⟨.reindexableDrop, 6, some "file_images"⟩
  | .question => ⟨.durable, 0, some "questions"⟩
  | .questionAnswer => ⟨.durable, 5, some "question_answers"⟩
  | .mailboxItem => ⟨.retiredDrop, 0, none⟩

def disposition (c : Collection) := (binding c).disposition
def tier (c : Collection) := (binding c).tier

inductive ReplayPhase where
  | phase1Immutable | phase2Mutable
  deriving DecidableEq

structure FkEdge where
  source : Collection
  field : String
  target : Collection
  phase : ReplayPhase
  acpParent : Bool

/-- Fixed collection references in the SDL and typed payloads. A provenance-only
SourceReceipt.workspace can outlive its workspace. Only closed snapshots admit replay. -/
def fkEdges : List FkEdge := [
  ⟨.backendCredential, "node", .node, .phase1Immutable, true⟩,
  ⟨.clientRuntimeAccessRequest, "node_doc_id", .node, .phase1Immutable, false⟩,
  ⟨.enrollmentOperatorNonce, "node_doc_id", .node, .phase2Mutable, false⟩,
  ⟨.enrollmentRenewalPolicy, "node_doc_id", .node, .phase2Mutable, false⟩,
  ⟨.inferenceBackend, "node", .node, .phase1Immutable, true⟩,
  ⟨.inferenceBackendMetadata, "node", .node, .phase1Immutable, true⟩,
  ⟨.networkAdminPin, "node_doc_id", .node, .phase2Mutable, false⟩,
  ⟨.networkEnrollmentGrant, "node_doc_id", .node, .phase2Mutable, false⟩,
  ⟨.nodeReadiness, "node_doc_id", .node, .phase1Immutable, false⟩,
  ⟨.oauthCredential, "node", .node, .phase1Immutable, true⟩,
  ⟨.peerPairingApplied, "node_doc_id", .node, .phase2Mutable, false⟩,
  ⟨.peerPairingDesired, "node_doc_id", .node, .phase2Mutable, false⟩,
  ⟨.tenant, "node", .node, .phase1Immutable, true⟩,
  ⟨.workspaceRoot, "node_doc_id", .node, .phase1Immutable, false⟩,
  ⟨.agentMemoryAlias, "agent", .agent, .phase1Immutable, true⟩,
  ⟨.agentMemoryAliasGuard, "agent", .agent, .phase1Immutable, true⟩,
  ⟨.agentMemoryAttempt, "agent", .agent, .phase1Immutable, true⟩,
  ⟨.agentMemoryOutcome, "agent", .agent, .phase1Immutable, true⟩,
  ⟨.agentMemoryProblem, "agent", .agent, .phase1Immutable, true⟩,
  ⟨.agentSession, "agent", .agent, .phase1Immutable, true⟩,
  ⟨.callbackInvocation, "agent", .agent, .phase1Immutable, true⟩,
  ⟨.callbackResult, "agent", .agent, .phase1Immutable, true⟩,
  ⟨.eventGroupState, "agent", .agent, .phase1Immutable, true⟩,
  ⟨.externalImportCursor, "agent", .agent, .phase1Immutable, true⟩,
  ⟨.inferenceBackendObservation, "metadata_doc_id", .inferenceBackendMetadata, .phase2Mutable, false⟩,
  ⟨.packSecret, "owning_tenant", .tenant, .phase1Immutable, true⟩,
  ⟨.sourceFile, "workspace", .sourceWorkspace, .phase1Immutable, true⟩,
  ⟨.tenantRegistration, "node", .node, .phase1Immutable, true⟩,
  ⟨.tenantRegistration, "tenant_doc_id", .tenant, .phase1Immutable, false⟩,
  ⟨.agentSessionGoalControl, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.agentSessionGoalControl, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.agentSessionInputEdit, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.agentSessionInterrupt, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.agentSessionInterrupt, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.attachment, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.attachment, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.goalCreationClaim, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.goalCreationClaim, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.renderedRequestBlock, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.renderedRequestBlock, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.sessionAccessGrant, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.sessionAccessGrant, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.sessionSearchChunk, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.sessionSearchChunk, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.agentRequest, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.agentRequest, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.agentRequest, "agent_doc_id", .agent, .phase1Immutable, false⟩,
  ⟨.agentRequest, "retry_parent_request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.agentRequest, "superseded_by_request_doc_id", .agentRequest, .phase2Mutable, false⟩,
  ⟨.agentRequest, "caused_by_trigger_doc_id", .trigger, .phase1Immutable, false⟩,
  ⟨.agentRequest, "caused_by_parent_request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.agentRequest, "caused_by_parent_tool_call_doc_id", .agentToolCall, .phase1Immutable, false⟩,
  ⟨.agentToolCall, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.agentToolCall, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.agentToolCall, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.agentToolCall, "spawned_by_tool_call_doc_id", .agentToolCall, .phase1Immutable, false⟩,
  ⟨.agentToolCall, "plugin_parent_tool_call_doc_id", .agentToolCall, .phase1Immutable, false⟩,
  ⟨.agentMemory, "agent", .agent, .phase1Immutable, true⟩,
  ⟨.agentMemory, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.agentMessage, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.agentMessage, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.agentMessage, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.agentOutputSegment, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.agentOutputSegment, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.agentOutputSegment, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.agentRequestBackendWait, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.agentRequestBackendWait, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.agentRequestRetryBudget, "request", .agentRequest, .phase1Immutable, true⟩,
  ⟨.agentRequestRetryBudget, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.agentSessionGoalReceipt, "control", .agentSessionGoalControl, .phase1Immutable, true⟩,
  ⟨.agentSessionGoalReceipt, "command_doc_id", .agentSessionGoalControl, .phase1Immutable, false⟩,
  ⟨.agentToolControl, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.agentToolControl, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.agentToolControl, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.agentToolControl, "tool_call_doc_id", .agentToolCall, .phase1Immutable, false⟩,
  ⟨.commandTaskRun, "node", .node, .phase1Immutable, true⟩,
  ⟨.commandTaskRun, "task_doc_id", .task, .phase1Immutable, false⟩,
  ⟨.compactionEntry, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.compactionEntry, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.fireOutcome, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.goal, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.goal, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.goal, "assignment_root_request_doc_id", .agentRequest, .phase2Mutable, false⟩,
  ⟨.goalObservation, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.goalObservation, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.inferenceCall, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.inferenceCall, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.providerContextReduction, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.providerContextReduction, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.providerContextReduction, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.pruneEntry, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.pruneEntry, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.renderedRequest, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.renderedRequest, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.renderedRequest, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.sourceReceipt, "node", .node, .phase1Immutable, true⟩,
  ⟨.sourceReceipt, "workspace", .sourceWorkspace, .phase1Immutable, false⟩,
  ⟨.toolFileChange, "tool_call_doc_id", .agentToolCall, .phase1Immutable, false⟩,
  ⟨.toolFileChange, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.toolFileContent, "tool_call_doc_id", .agentToolCall, .phase1Immutable, false⟩,
  ⟨.triggerFire, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.workspaceBinding, "workspace_doc_id", .isolatedWorkspace, .phase1Immutable, false⟩,
  ⟨.workspaceBinding, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.workspaceReceipt, "produced_by_request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.agentToolControlClaim, "filed_under", .agentSession, .phase1Immutable, true⟩,
  ⟨.agentToolControlClaim, "intent_doc_id", .agentToolControl, .phase1Immutable, false⟩,
  ⟨.goalStopPolicy, "goal_doc_id", .goal, .phase1Immutable, false⟩,
  ⟨.goalStopPolicy, "agent", .agent, .phase1Immutable, true⟩,
  ⟨.goalStopPolicy, "session_doc_id", .agentSession, .phase1Immutable, false⟩,
  ⟨.owedDelivery, "node", .node, .phase1Immutable, true⟩,
  ⟨.toolFileInventory, "tool_call_doc_id", .agentToolCall, .phase1Immutable, false⟩,
  ⟨.toolFileInventory, "observation_doc_id", .toolFileChange, .phase1Immutable, false⟩,
  ⟨.toolFileInventory, "request_doc_id", .agentRequest, .phase1Immutable, false⟩,
  ⟨.agentRequest, "terminal_output.message_doc_id", .agentMessage, .phase2Mutable, false⟩,
  ⟨.agentMessage, "publication.tool_call_doc_id", .agentToolCall, .phase1Immutable, false⟩,
  ⟨.agentMessage, "publication.origin_message_doc_id", .agentMessage, .phase1Immutable, false⟩,
  ⟨.toolFileChange, "file_changes.tool_call_doc_id", .agentToolCall, .phase1Immutable, false⟩,
  ⟨.agentMessage, "blocks.tool_call_doc_id", .agentToolCall, .phase1Immutable, false⟩,
  ⟨.agentOutputSegment, "source.tool_call_doc_id", .agentToolCall, .phase1Immutable, false⟩,
  ⟨.agentOutputSegment, "writer.tool_call_doc_id", .agentToolCall, .phase1Immutable, false⟩,
  ⟨.agentRequest, "input.question_reply.source_doc_id", .question, .phase1Immutable, false⟩,
  ⟨.questionAnswer, "question", .question, .phase1Immutable, true⟩,
  ⟨.questionAnswer, "question_doc_id", .question, .phase1Immutable, false⟩,
  ⟨.questionAnswer, "reply_request_doc_id", .agentRequest, .phase1Immutable, false⟩]

/-- Trigger sources are selected by the event subscription. Plugin identities
outside this catalog remain provenance. In-catalog watermarks are patched. -/
def triggerWatermark (target : Collection) : FkEdge :=
  ⟨.trigger, "last_fired_source_doc_id", target, .phase2Mutable, false⟩

def CatalogEdge (e : FkEdge) : Prop :=
  e ∈ fkEdges ∨ (e = triggerWatermark e.target ∧ disposition e.target = .durable)

theorem durable_edges_stay_within_durable (e : FkEdge) (h : CatalogEdge e)
    (hd : disposition e.source = .durable) : disposition e.target = .durable := by
  rcases h with h | h
  · have check : fkEdges.all (fun a =>
        decide (disposition a.source = .durable → disposition a.target = .durable)) = true := by
      decide
    exact of_decide_eq_true (List.all_eq_true.mp check e h) hd
  · exact h.2

/-- Only creation order within the joint request/tool stratum breaks these ties. -/
def causalCrossHop (e : FkEdge) : Bool :=
  decide ((e.source = .agentRequest ∧ e.field = "caused_by_parent_tool_call_doc_id" ∧
    e.target = .agentToolCall) ∨
    (e.source = .agentToolCall ∧ e.field = "request_doc_id" ∧ e.target = .agentRequest))

theorem phase1_tier_monotonic (e : FkEdge) (h : CatalogEdge e)
    (hp : e.phase = .phase1Immutable) :
    tier e.target ≤ tier e.source ∧
    (e.target ≠ e.source → causalCrossHop e = false → tier e.target < tier e.source) := by
  rcases h with h | ⟨hm, _⟩
  · have check : fkEdges.all (fun a => decide (a.phase = .phase1Immutable →
        tier a.target ≤ tier a.source ∧
        (a.target ≠ a.source → causalCrossHop a = false → tier a.target < tier a.source))) = true := by
      decide
    exact of_decide_eq_true (List.all_eq_true.mp check e h) hp
  · rw [hm] at hp
    contradiction

theorem mailbox_item_retired_with_zero_dependents :
    disposition .mailboxItem = .retiredDrop ∧
    ∀ e, CatalogEdge e → disposition e.source = .durable → e.target ≠ .mailboxItem := by
  refine ⟨rfl, fun e h hd he => ?_⟩
  have ht := durable_edges_stay_within_durable e h hd
  rw [he] at ht
  contradiction

/-- How staged migration resolves a non-empty scalar field value on `(c, field)`:
- `strictDocId target`: production always writes a live `target` DefraDB `_docID`;
  unresolved or wrong-collection values fail closed.
- `requestOrImportCoord`: normal runtime writes an `AgentRequest._docID`, while
  `external_import` writes a synthetic `import:<session_id>` logical coordinate
  (preserved verbatim); any non-import value must resolve to `AgentRequest`.
- `segmentRequestOrForkOrImport`: normal runtime writes an `AgentRequest._docID`,
  `external_import` writes `import:<session_id>` (preserved verbatim), and session
  fork copies write the origin closing `AgentOutputSegment._docID` (remapped as
  `AgentOutputSegment`).
- `provenanceDocId target`: production writes a `target` DefraDB `_docID` that
  may outlive deletion of its target (e.g. `SourceReceipt._workspaceID`); a live
  target remaps strictly (rejecting wrong collections) and a deleted target
  preserves the historical ID verbatim.
- `logicalId`: non-`_docID` scalar or audited logical request identifier
  (`SourceReceipt.caused_by_request_doc_id`, `SourceReceipt.caused_by_tool_call_doc_id`,
  `AgentMemory.request_doc_id` where writers store `runtime.request_id` UUIDs);
  always preserved verbatim. -/
inductive FieldReferenceKind where
  | strictDocId (target : Collection)
  | requestOrImportCoord
  | segmentRequestOrForkOrImport
  | provenanceDocId (target : Collection)
  | logicalId
  deriving BEq, DecidableEq

/-- Outcome of resolving a non-empty scalar reference field during staged replay. -/
inductive FieldReferenceResolution where
  | remap
  | preserveVerbatim
  | refuseUnresolved
  | refuseWrongCollection
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Synthetic request coordinate written by `external_import` on imported
`InferenceCall` and `AgentOutputSegment` rows (`import:<session_id>`). -/
def isImportCoord (value : String) : Bool :=
  value.startsWith "import:"

/-- Matches a GraphQL scalar field name (including `_<rel>ID` for ACP parents)
against a catalog `FkEdge`. -/
def edgeMatchesGraphqlField (e : FkEdge) (field : String) : Bool :=
  if e.acpParent then
    field == "_" ++ e.field ++ "ID" || field == e.field
  else
    field == e.field

/-- Reference kind for any durable `(collection, graphqlField)` pair. -/
def fieldReferenceKind (c : Collection) (field : String) : FieldReferenceKind :=
  match c, field with
  | .sourceReceipt, "_workspaceID" => .provenanceDocId .sourceWorkspace
  | .sourceReceipt, "workspace" => .provenanceDocId .sourceWorkspace
  | .inferenceCall, "request_doc_id" => .requestOrImportCoord
  | .agentOutputSegment, "request_doc_id" => .segmentRequestOrForkOrImport
  | _, _ =>
    match fkEdges.find? (fun e => e.source == c && edgeMatchesGraphqlField e field) with
    | some e => .strictDocId e.target
    | none => .logicalId

/-- Pure resolution decision for one non-empty scalar field value given whether
it exists in the staged remap table and under which collection. -/
def resolveFieldReference
    (c : Collection)
    (field : String)
    (value : String)
    (mappedCollection : Option Collection) : FieldReferenceResolution :=
  match fieldReferenceKind c field with
  | .logicalId => .preserveVerbatim
  | .strictDocId expected =>
    match mappedCollection with
    | some actual => if actual == expected then .remap else .refuseWrongCollection
    | none => .refuseUnresolved
  | .requestOrImportCoord =>
    if isImportCoord value then .preserveVerbatim
    else match mappedCollection with
      | some .agentRequest => .remap
      | some _ => .refuseWrongCollection
      | none => .refuseUnresolved
  | .segmentRequestOrForkOrImport =>
    if isImportCoord value then .preserveVerbatim
    else match mappedCollection with
      | some .agentRequest => .remap
      | some .agentOutputSegment => .remap
      | some _ => .refuseWrongCollection
      | none => .refuseUnresolved
  | .provenanceDocId expected =>
    match mappedCollection with
    | some actual => if actual == expected then .remap else .refuseWrongCollection
    | none => .preserveVerbatim

theorem audited_logical_and_mixed_field_kinds :
    fieldReferenceKind .sourceReceipt "caused_by_request_doc_id" = .logicalId ∧
    fieldReferenceKind .sourceReceipt "caused_by_tool_call_doc_id" = .logicalId ∧
    fieldReferenceKind .agentMemory "request_doc_id" = .logicalId ∧
    fieldReferenceKind .sourceReceipt "_workspaceID" = .provenanceDocId .sourceWorkspace ∧
    fieldReferenceKind .inferenceCall "request_doc_id" = .requestOrImportCoord ∧
    fieldReferenceKind .agentOutputSegment "request_doc_id" = .segmentRequestOrForkOrImport ∧
    fieldReferenceKind .agentMemory "session_doc_id" = .strictDocId .agentSession ∧
    fieldReferenceKind .agentMessage "request_doc_id" = .strictDocId .agentRequest ∧
    fieldReferenceKind .toolFileChange "tool_call_doc_id" = .strictDocId .agentToolCall ∧
    fieldReferenceKind .toolFileContent "tool_call_doc_id" = .strictDocId .agentToolCall := by
  native_decide

theorem logical_fields_always_preserve (value : String) (mapped : Option Collection) :
    resolveFieldReference .sourceReceipt "caused_by_request_doc_id" value mapped = .preserveVerbatim ∧
    resolveFieldReference .sourceReceipt "caused_by_tool_call_doc_id" value mapped = .preserveVerbatim ∧
    resolveFieldReference .agentMemory "request_doc_id" value mapped = .preserveVerbatim := by
  obtain ⟨h1, h2, h3, _⟩ := audited_logical_and_mixed_field_kinds
  unfold resolveFieldReference
  rw [h1, h2, h3]
  exact ⟨rfl, rfl, rfl⟩

theorem strict_doc_id_never_preserves_missing (c target : Collection) (field value : String)
    (h : fieldReferenceKind c field = .strictDocId target) :
    resolveFieldReference c field value none = .refuseUnresolved := by
  unfold resolveFieldReference
  rw [h]

theorem provenance_workspace_preserves_deleted_and_rejects_wrong_type
    (value : String) (actual : Collection) (hne : actual ≠ .sourceWorkspace) :
    resolveFieldReference .sourceReceipt "_workspaceID" value none = .preserveVerbatim ∧
    resolveFieldReference .sourceReceipt "_workspaceID" value (some .sourceWorkspace) = .remap ∧
    resolveFieldReference .sourceReceipt "_workspaceID" value (some actual) = .refuseWrongCollection := by
  have hKind : fieldReferenceKind .sourceReceipt "_workspaceID" = .provenanceDocId .sourceWorkspace :=
    by native_decide
  have hBeq : (actual == .sourceWorkspace) = false := beq_eq_false_iff_ne.mpr hne
  unfold resolveFieldReference
  rw [hKind]
  exact ⟨rfl, rfl, by simp [hBeq]⟩

structure FieldReferenceCase where
  collection : Collection
  field : String
  value : String
  mappedCollection : Option Collection
  deriving BEq, DecidableEq, Lean.ToJson

def fieldReferenceResolutionCases : List FieldReferenceCase :=
  [ -- Audited logical UUID fields: preserved verbatim
    ⟨.sourceReceipt, "caused_by_request_doc_id", "c651deed-fec4-4439-81e2-1cb498013320", none⟩
  , ⟨.sourceReceipt, "caused_by_request_doc_id", "bae-accidental-id", some .agentRequest⟩
  , ⟨.sourceReceipt, "caused_by_tool_call_doc_id", "tc-uuid-1", none⟩
  , ⟨.agentMemory, "request_doc_id", "c651deed-fec4-4439-81e2-1cb498013320", none⟩
  , ⟨.agentMemory, "request_doc_id", "bae-req", some .agentRequest⟩
    -- Provenance-only SourceReceipt._workspaceID: remaps if live, preserves if deleted, refuses wrong type
  , ⟨.sourceReceipt, "_workspaceID", "bae-ws-live", some .sourceWorkspace⟩
  , ⟨.sourceReceipt, "_workspaceID", "bae-ws-deleted", none⟩
  , ⟨.sourceReceipt, "_workspaceID", "bae-wrong", some .agent⟩
    -- Mixed InferenceCall.request_doc_id (live AgentRequest or external_import coordinate)
  , ⟨.inferenceCall, "request_doc_id", "import:ext:claude:sess-1", none⟩
  , ⟨.inferenceCall, "request_doc_id", "bae-req-1", some .agentRequest⟩
  , ⟨.inferenceCall, "request_doc_id", "bae-req-missing", none⟩
  , ⟨.inferenceCall, "request_doc_id", "bae-wrong", some .agentSession⟩
    -- Mixed AgentOutputSegment.request_doc_id (AgentRequest, forked AgentOutputSegment, or external_import)
  , ⟨.agentOutputSegment, "request_doc_id", "import:ext:claude:sess-1", none⟩
  , ⟨.agentOutputSegment, "request_doc_id", "bae-req-1", some .agentRequest⟩
  , ⟨.agentOutputSegment, "request_doc_id", "bae-seg-origin", some .agentOutputSegment⟩
  , ⟨.agentOutputSegment, "request_doc_id", "bae-seg-missing", none⟩
  , ⟨.agentOutputSegment, "request_doc_id", "bae-wrong", some .agentSession⟩
    -- Strict DefraDB _docID FKs: remap on match, refuse on missing or wrong collection
  , ⟨.agentMessage, "request_doc_id", "bae-req-1", some .agentRequest⟩
  , ⟨.agentMessage, "request_doc_id", "import:ext:claude:sess-1", none⟩
  , ⟨.agentMessage, "request_doc_id", "bae-req-missing", none⟩
  , ⟨.agentMessage, "request_doc_id", "bae-wrong", some .agentToolCall⟩
  , ⟨.agentMemory, "session_doc_id", "bae-sess-1", some .agentSession⟩
  , ⟨.agentMemory, "session_doc_id", "bae-sess-missing", none⟩
  , ⟨.toolFileChange, "tool_call_doc_id", "bae-tc-1", some .agentToolCall⟩
  , ⟨.toolFileChange, "tool_call_doc_id", "bae-tc-missing", none⟩
  , ⟨.toolFileContent, "tool_call_doc_id", "bae-tc-1", some .agentToolCall⟩
  , ⟨.questionAnswer, "question_doc_id", "bae-q-1", some .question⟩
  , ⟨.questionAnswer, "reply_request_doc_id", "bae-req-1", some .agentRequest⟩
  , ⟨.renderedRequest, "request_doc_id", "bae-req-1", some .agentRequest⟩
  , ⟨.workspaceReceipt, "produced_by_request_doc_id", "bae-req-1", some .agentRequest⟩
  , ⟨.sourceReceipt, "_nodeID", "bae-node-1", some .node⟩
  , ⟨.sourceReceipt, "_nodeID", "bae-node-missing", none⟩
    -- Unlisted non-FK scalar fields: preserved verbatim
  , ⟨.agentRequest, "request_id", "c651deed-fec4-4439-81e2-1cb498013320", none⟩ ]

end StoreMigration

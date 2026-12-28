import type { AgentIdentityBinding } from "../generated/AgentIdentityBinding.js";
import type { SkillFileReadRequest } from "../generated/SkillFileReadRequest.js";
import type { SkillFileView } from "../generated/SkillFileView.js";
import type { MailboxItemObservation } from "../generated/MailboxItemObservation.js";
import type { MailboxItemObservationRequest } from "../generated/MailboxItemObservationRequest.js";
import type { RequestAttachment } from "../generated/RequestAttachment.js";
import type { ToolFileChanges } from "../generated/ToolFileChanges.js";
import type { ReviewUndoRequest } from "../generated/ReviewUndoRequest.js";
import type { ReviewUndone } from "../generated/ReviewUndone.js";
import type { SessionReview } from "../generated/SessionReview.js";
import type { ProviderRecoveryRequest } from "../generated/ProviderRecoveryRequest.js";
import type { ProviderRecoveryPlan } from "../generated/ProviderRecoveryPlan.js";
import type { ProviderRecoveryApply } from "../generated/ProviderRecoveryApply.js";
import type { ProviderRecoveryResult } from "../generated/ProviderRecoveryResult.js";
import type { SessionContextDetails } from "../generated/SessionContextDetails.js";
import type { SessionContextDetailsRequest } from "../generated/SessionContextDetailsRequest.js";
import type { SessionLiveDeltaRequest } from "../generated/SessionLiveDeltaRequest.js";
import type { DesktopBackgroundToolRequest } from "../generated/DesktopBackgroundToolRequest.js";
import type { SessionForkBeforeRequest } from "../generated/SessionForkBeforeRequest.js";
import type { SessionForkResult } from "../generated/SessionForkResult.js";
import type { PendingMessageSteerRequest } from "../generated/PendingMessageSteerRequest.js";
import type { PendingQueueEditRequest } from "../generated/PendingQueueEditRequest.js";
import type { PendingQueueEditResult } from "../generated/PendingQueueEditResult.js";
import type { GoalControlRequest } from "../generated/GoalControlRequest.js";
import type { GoalControlResult } from "../generated/GoalControlResult.js";
import type { GoalSubmissionQuery } from "../generated/GoalSubmissionQuery.js";
import type { GoalSubmissionReceipt } from "../generated/GoalSubmissionReceipt.js";
import type { SubmissionWithdrawRequest } from "../generated/SubmissionWithdrawRequest.js";
import type { SubmissionWithdrawal } from "../generated/SubmissionWithdrawal.js";
import type { GoalSubmissionRecovery } from "../generated/GoalSubmissionRecovery.js";
import type { SessionGoalState } from "../generated/SessionGoalState.js";
import type { OauthProvider } from "../transport.js";
import type { DesktopJobControlRequest } from "../generated/DesktopJobControlRequest.js";
import type { JobControlOutcome } from "../generated/JobControlOutcome.js";
import type { JobState } from "../generated/JobState.js";
import type { JobView } from "../generated/JobView.js";
import type { OperatorProcessControlRequest } from "../generated/OperatorProcessControlRequest.js";
import type { ProcessControlOutcome } from "../generated/ProcessControlOutcome.js";
import type { ConfigComponentsApplyRequest } from "../generated/ConfigComponentsApplyRequest.js";
import type { ConfigComponentsPatchRequest } from "../generated/ConfigComponentsPatchRequest.js";
import type { EventSourceSaveRequest } from "../generated/EventSourceSaveRequest.js";
import type { EventSourceDeleteRequest } from "../generated/EventSourceDeleteRequest.js";
import type { BackendHealth } from "../types/backendHealth.js";
import type { ManagedServerStatus } from "../generated/ManagedServerStatus.js";
import type { NodeReachView } from "../generated/NodeReachView.js";
import type { AgentWorkspaceRoot } from "../generated/AgentWorkspaceRoot.js";
import type { JoinHistoryView } from "../generated/JoinHistoryView.js";
import type { JoinMemberView } from "../generated/JoinMemberView.js";
import type { JoinRequestDecideRequest } from "../generated/JoinRequestDecideRequest.js";
import type { JoinRequestDecisionView } from "../generated/JoinRequestDecisionView.js";
import type { JoinRequestView } from "../generated/JoinRequestView.js";
import type { ManagedServerRepairResult } from "../generated/ManagedServerRepairResult.js";
import type { ManagedServerResetResult } from "../generated/ManagedServerResetResult.js";
import type { HomeResetDisposition } from "../generated/HomeResetDisposition.js";
import type { ManagedServerToolCeiling } from "../generated/ManagedServerToolCeiling.js";
import type { ProviderAccountView } from "../generated/ProviderAccountView.js";
import type { AccountUsageView } from "../generated/AccountUsageView.js";
import type { InferenceSetupCatalog } from "../generated/InferenceSetupCatalog.js";
import type { InferenceDiscoveryRequest } from "../generated/InferenceDiscoveryRequest.js";
import type { InferenceDiscoveryResult } from "../generated/InferenceDiscoveryResult.js";
import type { InferenceRecommendationRequest } from "../generated/InferenceRecommendationRequest.js";
import type { InferenceBackendRecommendationRequest } from "../generated/InferenceBackendRecommendationRequest.js";
import type { InferenceModelRecommendation } from "../generated/InferenceModelRecommendation.js";
import type {
  NodeConfigSaveRequest,
  DefaultAgentSetRequest,
  BackendDeleteRequest,
  BackendSaveRequest,
  BackendRotationSetRequest,
  AgentDeleteRequest,
  ContextDeleteRequest,
  AgentSaveRequest,
  ChatSendRequest,
  ChatSendResult,
  CodexLoginResult,
  ClaudeLoginResult,
  GrokLoginResult,
  GoogleLoginResult,
  DesktopClientSnapshot,
  ClientAccessRequestView,
  RuntimeAccessDecisionRequest,
  RuntimeRemoveResponse,
  DesktopInterruptRequestRequest,
  DesktopSessionProvenanceRequest,
  DesktopSessionSnapshot,
  SessionRenameRequest,
  SessionArchiveRequest,
  SessionArchiveReceipt,
  SessionLiveDeltaView,
  SessionRowsView,
  SessionRowsWindow,
  TriggerDeleteRequest,
  TriggerSaveRequest,
  InferenceProbeResult,
  InferenceProfileDeleteRequest,
  InferenceProfileSaveRequest,
  InitSummary,
  InterruptRequestResult,
  MailboxItemView,
  MCPServiceHealthView,
  McpServiceProbeResult,
  RequestTimelineView,
  ScheduleDeleteRequest,
  ScheduleRunRequest,
  ScheduleSaveRequest,
  SkillDeleteRequest,
  SkillSaveRequest,
  SessionProvenanceView,
  TaskDeleteRequest,
  TaskRunRequest,
  TaskRunResult,
  TaskSaveRequest,
  ToolsDeleteRequest,
  ToolsSaveRequest,
  ToolServiceDeleteRequest,
  ToolServiceSaveRequest,
  ToolServiceTestRequest,
  ToolServiceTestResult,
  WorkspaceListingView,
} from "../types.js";
import type {
  DesktopOperationsSnapshot,
  DesktopOperationsSnapshotRequest,
} from "../types/operations.js";
import type {
  FoundPack,
  InstalledPack,
  PackInfo,
  PackEditedChoice,
  PackInstallRequest,
  PackInstallReport,
  PackPluginSlot,
  PackSlotProfile,
  PackWireRequest,
  DynamicWorkflows,
  DynamicWorkflow,
  WorkflowPromoteRequest,
  WorkflowPromoted,
  PackWireEntry,
  PackWireSources,
  DefaultPacks,
  DefaultPackApproval,
  DefaultPacksApproval,
} from "../types/packs.js";
import type {
  AccessModeForgetCommands,
  AccessModeSave,
  AccessModeScope,
  AccessModeState,
  AllowedFolderAccess,
  AllowedFolders,
  PluginApprovalDecision,
  PluginApprovalRequest,
} from "../types/hostAccess.js";
import type {
  UxDataCallRequest,
  UxDataCallResult,
  UxDataSurfacesRequest,
  UxPluginInventory,
  UxPluginSource,
} from "../types/uxPlugins.js";
import type {
  EvalBatchLaunchBridgeRequest,
  EvalBatchLaunchReceipt,
  EvalCancelBridgeRequest,
  EvalCancelReceipt,
  EvalCaseDetailBridgeRequest,
  EvalCaseDetailResponse,
  EvalCatalogBridgeRequest,
  EvalCatalogResponse,
  EvalLaunchBridgeRequest,
  EvalLaunchReceipt,
  EvalRunDetailBridgeRequest,
  EvalRunDetailResponse,
  EvalRunWatchBridgeRequest,
  EvalRunWatchEvent,
  EvalRunsListBridgeRequest,
  EvalRunsListResponse,
  EvalTrialDetailBridgeRequest,
  EvalTrialDetailResponse,
} from "../types/eval.js";

export type ManagedServerAuthorityInput = {
  toolCeiling: ManagedServerToolCeiling;
  toolRoot: string | null;
};

export type DesktopApiAdapter = {
  readAttachment(path: string): Promise<RequestAttachment>;
  requestAttachments(
    nodeDid: string,
    sessionId: string,
    requestId: string,
    messageKey?: string,
    index?: number,
  ): Promise<RequestAttachment[]>;
  fetchSessionGoal: (
    nodeDid: string,
    sessionId: string,
  ) => Promise<SessionGoalState | null>;
  controlGoal: (request: GoalControlRequest) => Promise<GoalControlResult>;
  recoverGoalSubmission: (
    query: GoalSubmissionQuery,
  ) => Promise<GoalSubmissionRecovery>;
  resumeGoalSubmission: (
    request: GoalControlRequest,
    receipt: GoalSubmissionReceipt,
  ) => Promise<GoalControlResult>;
  acknowledgeGoalSubmission: (receipt: GoalSubmissionReceipt) => Promise<void>;
  withdrawSubmission: (
    request: SubmissionWithdrawRequest,
  ) => Promise<SubmissionWithdrawal>;
  fetchDesktopSnapshot: () => Promise<DesktopClientSnapshot>;
  initLocalStandardRuntime: (request: {
    label: string;
    dangerouslyOverwrite: boolean;
    reset: boolean;
  }) => Promise<InitSummary>;
  startDesktopClient: () => Promise<DesktopClientSnapshot>;
  shutdownDesktopClient: () => Promise<DesktopClientSnapshot>;
  managedServerStatus?: () => Promise<ManagedServerStatus>;
  enrollManagedServer?: () => Promise<void>;
  startManagedServer?: (
    nodeName: string,
    authority?: ManagedServerAuthorityInput,
  ) => Promise<ManagedServerStatus>;
  restartManagedServer?: (
    nodeName: string,
    authority: ManagedServerAuthorityInput,
  ) => Promise<ManagedServerStatus>;
  resetManagedServer?: (
    confirmation?: string,
    disposition?: HomeResetDisposition,
    fullReset?: boolean,
  ) => Promise<ManagedServerResetResult>;
  /** Present where no node runs beside this app: previews, or with a
      confirmation retires, the app's identity, node connections and history. */
  resetClient?: (
    confirmation?: string,
    disposition?: HomeResetDisposition,
  ) => Promise<ManagedServerResetResult>;
  repairManagedServer?: () => Promise<ManagedServerRepairResult>;
  quitDesktop?: () => Promise<void>;
  validateManagedServerRoot?: (path: string) => Promise<string>;
  selectAgentWorkspaceRoot?: (
    nodeDid: string,
    agentDid: string,
    path: string,
  ) => Promise<AgentWorkspaceRoot>;
  openManagedServerLoginItems?: () => Promise<void>;
  commitManagedServerAutoStart?: (
    nodeName: string,
  ) => Promise<ManagedServerStatus>;
  stopManagedServer?: (
    disableAutoStart: boolean,
  ) => Promise<ManagedServerStatus>;
  openDbExplorer?: () => Promise<string>;
  /** requests to join the node this desktop runs; the bridge refuses any
   *  other node with `unsupported` */
  listJoinRequests?: (nodeDid: string) => Promise<JoinRequestView[]>;
  decideJoinRequest?: (
    request: JoinRequestDecideRequest,
  ) => Promise<JoinRequestDecisionView>;
  /** who has access to the node this desktop runs, and what was decided; the
   *  bridge answers `unsupported` for any other node */
  listJoinMembers?: (nodeDid: string) => Promise<JoinMemberView[]>;
  readJoinHistory?: (nodeDid: string) => Promise<JoinHistoryView>;
  /** Opens a URL in the person's browser. The bridge strips the packaged
   *  build's own libraries and display backend from the environment the
   *  browser inherits, which the OS opener cannot. */
  openExternalUrl?: (url: string) => Promise<void>;
  setManagedServerAutoStart?: (
    enabled: boolean,
  ) => Promise<ManagedServerStatus>;
  /** where the local node listens for other devices, and the addresses of
   *  this computer it may listen on */
  managedServerReach?: () => Promise<NodeReachView>;
  /** listens on one of those addresses, or `null` for this computer only,
   *  restarting the local node */
  setManagedServerReach?: (
    address: string | null,
  ) => Promise<ManagedServerStatus>;
  setSelectedNode: (nodeDid: string | null) => Promise<void>;

  reconnectNode?: (nodeDid: string | null) => Promise<string | null>;
  removeRuntime: (nodeDid: string) => Promise<RuntimeRemoveResponse>;
  renameRuntime: (nodeDid: string, label: string) => Promise<DesktopClientSnapshot>;
  requestRuntimeAccess: (serverAddress: string) => Promise<ClientAccessRequestView>;
  createRuntimeInvite: (nodeDid: string) => Promise<string>;
  listRuntimeAccess: (nodeDid: string) => Promise<ClientAccessRequestView[]>;
  decideRuntimeAccess: (request: RuntimeAccessDecisionRequest) => Promise<ClientAccessRequestView>;
  /** Take the shared home over on this device with the account key, once the device that ran it is lost. */
  recoverHome?: (nodeDid: string) => Promise<void>;
  /** Whether this device is a backup of a shared home it can take over. */
  homeRecoveryAvailable?: (nodeDid: string) => Promise<boolean>;
  listWorkspace: (subpath?: string | null) => Promise<WorkspaceListingView>;
  fetchRequestTimeline: (
    nodeDid: string,
    requestId: string,
  ) => Promise<RequestTimelineView>;
  fetchSessionContextDetails?: (
    request: SessionContextDetailsRequest,
  ) => Promise<SessionContextDetails | null>;
  fetchSessionSnapshot: (
    sessionId: string,
    nodeDid?: string | null,
    requestId?: string | null,
    timelinePage?: {
      limit?: number;
    },
  ) => Promise<DesktopSessionSnapshot | null>;
  reloadSession: (sessionId: string, nodeDid?: string | null) => Promise<void>;
  /** A stretch of a session's display rows by message number, without the
   *  session's request state. */
  fetchSessionRows: (request: {
    sessionId: string;
    nodeDid?: string | null;
    window: SessionRowsWindow;
    limit?: number;
  }) => Promise<SessionRowsView | null>;
  /** The file versions one native file tool call recorded before and after
   *  its edit; null when the call recorded none or the client is not running. */
  fetchToolFileChanges?: (request: {
    nodeDid: string;
    sessionId: string;
    requestId: string;
    toolCallDocId: string;
  }) => Promise<ToolFileChanges | null>;
  /** The edits a session's agents, and those of the sessions it started,
   *  recorded; null when the client is not running. */
  fetchSessionReview?: (request: {
    nodeDid: string;
    sessionId: string;
  }) => Promise<SessionReview | null>;
  /** Returns one file to the version before the edits under review. */
  undoReviewedFile?: (request: ReviewUndoRequest) => Promise<ReviewUndone>;
  fetchSessionLiveDelta?: (
    request: SessionLiveDeltaRequest,
  ) => Promise<SessionLiveDeltaView | null>;
  sendChatMessage: (request: ChatSendRequest) => Promise<ChatSendResult>;
  steerPendingMessage: (
    request: PendingMessageSteerRequest,
  ) => Promise<PendingQueueEditResult>;
  editPendingQueue: (
    request: PendingQueueEditRequest,
  ) => Promise<PendingQueueEditResult>;
  observeMailboxItem: (
    request: MailboxItemObservationRequest,
  ) => Promise<MailboxItemObservation | null>;
  /** `nodeDid` is the node whose store lists the item. */
  startMailboxRequest: (
    itemId: string,
    nodeDid?: string | null,
  ) => Promise<MailboxItemView>;
  dismissMailboxItem: (
    itemId: string,
    nodeDid?: string | null,
  ) => Promise<void>;
  forkSessionBeforeMessage: (
    request: SessionForkBeforeRequest,
  ) => Promise<SessionForkResult>;
  renameSession: (request: SessionRenameRequest) => Promise<void>;
  setSessionArchived: (
    request: SessionArchiveRequest,
  ) => Promise<SessionArchiveReceipt>;
  retryRequest: (
    requestId: string,
    nodeDid?: string,
  ) => Promise<ChatSendResult>;
  applyConfigComponents: (
    request: ConfigComponentsApplyRequest,
  ) => Promise<DesktopClientSnapshot>;
  patchConfigComponents: (
    request: ConfigComponentsPatchRequest,
  ) => Promise<DesktopClientSnapshot>;
  saveNodeConfig: (
    request: NodeConfigSaveRequest,
  ) => Promise<DesktopClientSnapshot>;
  setDefaultAgent: (
    request: DefaultAgentSetRequest,
  ) => Promise<DesktopClientSnapshot>;
  provisionAgentIdentity: (nodeDid: string) => Promise<AgentIdentityBinding>;
  saveAgentConfig: (
    request: AgentSaveRequest,
  ) => Promise<DesktopClientSnapshot>;
  saveSkillConfig: (
    request: SkillSaveRequest,
  ) => Promise<DesktopClientSnapshot>;
  deleteSkillConfig: (
    request: SkillDeleteRequest,
  ) => Promise<DesktopClientSnapshot>;
  /** what a skill file picked on this computer says; nothing is saved */
  readSkillFile: (request: SkillFileReadRequest) => Promise<SkillFileView>;
  deleteTaskConfig: (
    request: TaskDeleteRequest,
  ) => Promise<DesktopClientSnapshot>;
  deleteScheduleConfig: (
    request: ScheduleDeleteRequest,
  ) => Promise<DesktopClientSnapshot>;
  saveEventSourceConfig: (
    request: EventSourceSaveRequest,
  ) => Promise<DesktopClientSnapshot>;
  deleteEventSourceConfig: (
    request: EventSourceDeleteRequest,
  ) => Promise<DesktopClientSnapshot>;
  deleteTriggerConfig: (
    request: TriggerDeleteRequest,
  ) => Promise<DesktopClientSnapshot>;
  deleteBackendConfig: (
    request: BackendDeleteRequest,
  ) => Promise<DesktopClientSnapshot>;
  deleteInferenceProfileConfig: (
    request: InferenceProfileDeleteRequest,
  ) => Promise<DesktopClientSnapshot>;
  deleteToolsConfig: (
    request: ToolsDeleteRequest,
  ) => Promise<DesktopClientSnapshot>;
  deleteToolServiceConfig: (
    request: ToolServiceDeleteRequest,
  ) => Promise<DesktopClientSnapshot>;
  deleteAgentConfig: (
    request: AgentDeleteRequest,
  ) => Promise<DesktopClientSnapshot>;
  deleteContextConfig: (
    request: ContextDeleteRequest,
  ) => Promise<DesktopClientSnapshot>;
  saveBackendConfig: (
    request: BackendSaveRequest,
  ) => Promise<DesktopClientSnapshot>;
  setBackendRotation: (
    request: BackendRotationSetRequest,
  ) => Promise<DesktopClientSnapshot>;
  probeInferenceEndpoint: (endpoint: string) => Promise<InferenceProbeResult>;
  getInferenceSetupCatalog: () => Promise<InferenceSetupCatalog>;
  discoverInferenceModels: (
    request: InferenceDiscoveryRequest,
  ) => Promise<InferenceDiscoveryResult>;
  getInferenceModelRecommendation: (
    request: InferenceRecommendationRequest,
  ) => Promise<InferenceModelRecommendation>;
  getInferenceBackendRecommendation: (
    request: InferenceBackendRecommendationRequest,
  ) => Promise<InferenceModelRecommendation>;
  codexLogin: (
    nodeDid: string,
    provider?: string | null,
    label?: string | null,
  ) => Promise<CodexLoginResult>;
  cancelCodexLogin: () => Promise<void>;
  grokLogin: (
    nodeDid: string,
    provider?: string | null,
    label?: string | null,
  ) => Promise<GrokLoginResult>;
  cancelGrokLogin: () => Promise<void>;
  googleLogin: (
    nodeDid: string,
    provider?: string | null,
    label?: string | null,
  ) => Promise<GoogleLoginResult>;
  cancelGoogleLogin: () => Promise<void>;
  claudeLogin: (
    nodeDid: string,
    provider?: string | null,
    label?: string | null,
  ) => Promise<ClaudeLoginResult>;
  cancelClaudeLogin: () => Promise<void>;
  watchProviderLoginUrl?: (
    provider: OauthProvider,
    onUrl: (url: string) => void,
  ) => Promise<() => void>;
  fetchProviderRecovery?: (
    request: ProviderRecoveryRequest,
  ) => Promise<ProviderRecoveryPlan | null>;
  applyProviderRecovery?: (
    request: ProviderRecoveryApply,
  ) => Promise<ProviderRecoveryResult>;
  listProviderAccounts?: (nodeDid: string) => Promise<ProviderAccountView[]>;
  disconnectProviderAccount?: (
    nodeDid: string,
    credentialId: string,
  ) => Promise<void>;
  retrySaveProviderAccount?: (
    nodeDid: string,
    provider: string,
  ) => Promise<ProviderAccountView>;
  renameProviderAccount?: (
    nodeDid: string,
    credentialId: string,
    label: string,
  ) => Promise<void>;
  removeProviderAccount?: (
    nodeDid: string,
    credentialId: string,
  ) => Promise<void>;
  /** Revokes the account's grant at Google, then removes it from the node
   * either way; answers why Google refused the revoke. */
  disconnectGoogleAccount?: (
    nodeDid: string,
    credentialId: string,
  ) => Promise<string | null>;
  readProviderUsage?: (
    nodeDid: string,
    refresh: boolean,
    provider?: string | null,
  ) => Promise<AccountUsageView[]>;
  saveInferenceProfileConfig: (
    request: InferenceProfileSaveRequest,
  ) => Promise<DesktopClientSnapshot>;
  saveToolsConfig: (
    request: ToolsSaveRequest,
  ) => Promise<DesktopClientSnapshot>;
  saveToolServiceConfig: (
    request: ToolServiceSaveRequest,
  ) => Promise<DesktopClientSnapshot>;
  testToolService: (
    request: ToolServiceTestRequest,
  ) => Promise<ToolServiceTestResult>;
  saveTaskConfig: (request: TaskSaveRequest) => Promise<DesktopClientSnapshot>;
  saveScheduleConfig: (
    request: ScheduleSaveRequest,
  ) => Promise<DesktopClientSnapshot>;
  runSchedule: (request: ScheduleRunRequest) => Promise<TaskRunResult>;
  saveTriggerConfig: (
    request: TriggerSaveRequest,
  ) => Promise<DesktopClientSnapshot>;
  runTask: (request: TaskRunRequest) => Promise<TaskRunResult>;
  sessionProvenance: (
    request: DesktopSessionProvenanceRequest,
  ) => Promise<SessionProvenanceView>;
  listBackendsWithHealth: () => Promise<BackendHealth[]>;
  listMcpServicesWithHealth: () => Promise<MCPServiceHealthView[]>;
  probeMcpService: (
    nodeDid: string,
    serviceId: string,
  ) => Promise<McpServiceProbeResult>;
  fetchOperationsSnapshot: (
    request: DesktopOperationsSnapshotRequest,
  ) => Promise<DesktopOperationsSnapshot>;
  interruptRequest: (
    request: DesktopInterruptRequestRequest,
  ) => Promise<InterruptRequestResult>;
  backgroundTool: (request: DesktopBackgroundToolRequest) => Promise<boolean>;
  jobControl: (request: DesktopJobControlRequest) => Promise<JobControlOutcome>;

  listJobs: (request: {
    nodeDid: string;
    states?: JobState[] | null;
    plugin?: string | null;
    sessionId?: string | null;
  }) => Promise<JobView[]>;

  getJobView: (
    request: { nodeDid: string } & (
      | { address: string; rowDocId?: never }
      | { rowDocId: string; address?: never }
    ),
  ) => Promise<JobView>;
  processControl: (
    request: OperatorProcessControlRequest,
  ) => Promise<ProcessControlOutcome>;
  listInstalledPacks: (nodeDid?: string) => Promise<{ packs: InstalledPack[] }>;
  listPackPluginSlots: () => Promise<{
    plugins: PackPluginSlot[];
    profiles: PackSlotProfile[];
  }>;
  readPackAccount: () => Promise<{ account: { username: string } }>;
  searchPacks: (
    query: string,
    page: number,
  ) => Promise<{ packs: FoundPack[]; has_more: boolean }>;
  /** a registry pack's page: owner, homepage, plugins and versions */
  packInfo: (pack: string) => Promise<PackInfo>;
  /** installs a pack, or with `preview` reports what installing it would write */
  installPack: (request: PackInstallRequest) => Promise<PackInstallReport>;
  updatePack: (pack: string, edited: PackEditedChoice) => Promise<void>;
  /** `edited` says what becomes of the pack's documents edited since it was
      installed: refused by default, or deleted with the rest (`overwrite`). */
  removePack: (pack: string, edited?: PackEditedChoice) => Promise<void>;
  bindPackPlugin: (plugin: string, profile: string | null) => Promise<void>;
  wirePack: (request: PackWireRequest) => Promise<PackWireEntry>;
  listPackWireSources: () => Promise<PackWireSources>;
  /** the packs the Engineer starts with on the local node, and how each stands */
  listDefaultPacks: () => Promise<DefaultPacks>;
  /** installs the approved packs; the local node restarts around the install */
  approveDefaultPacks: (
    packs: DefaultPackApproval[],
  ) => Promise<DefaultPacksApproval>;
  listDynamicWorkflows: () => Promise<DynamicWorkflows>;
  getDynamicWorkflow: (selector: string) => Promise<DynamicWorkflow>;
  promoteWorkflow: (
    request: WorkflowPromoteRequest,
  ) => Promise<WorkflowPromoted>;
  signInToPackRegistry: (token: string) => Promise<void>;
  signOutOfPackRegistry: () => Promise<void>;
  listAllowedFolders: () => Promise<AllowedFolders>;
  addAllowedFolder: (
    path: string,
    access: AllowedFolderAccess,
  ) => Promise<AllowedFolders>;
  removeAllowedFolder: (path: string) => Promise<AllowedFolders>;
  subscribePluginApprovals: (token: string) => Promise<void>;
  unsubscribePluginApprovals: (token: string) => Promise<void>;
  listPendingPluginApprovals: () => Promise<{
    requests: PluginApprovalRequest[];
  }>;
  decidePluginApproval: (
    id: string,
    decision: PluginApprovalDecision,
  ) => Promise<void>;
  /** A chat folder's access mode on a node this desktop hosts: the folder's
      default, or with `sessionId` the one that chat runs under. */
  readAccessMode: (request: AccessModeScope) => Promise<AccessModeState>;
  /** Both write for one started chat, against what was read for it; the
      folder's default is never written. */
  saveAccessMode: (request: AccessModeSave) => Promise<AccessModeState>;
  forgetRememberedCommands: (
    request: AccessModeForgetCommands,
  ) => Promise<AccessModeState>;
  /** the local home's plugins, then the page documents of `nodeDid` */
  listUxPlugins: (
    nodeDid?: string | null,
  ) => Promise<UxPluginInventory>;
  readUxPluginSource: (
    id: string,
    nodeDid?: string | null,
  ) => Promise<UxPluginSource>;
  callUxData: (request: UxDataCallRequest) => Promise<UxDataCallResult>;
  watchUxData?: (
    request: UxDataCallRequest,
    listener: (event: import("../transport.js").UxDataWatchEvent) => void,
  ) => Promise<() => void>;
  listUxDataSurfaces: (
    request: UxDataSurfacesRequest,
  ) => Promise<{ surfaces: unknown[] }>;
  evalCatalog?: (request: EvalCatalogBridgeRequest) => Promise<EvalCatalogResponse>;
  evalCaseDetail?: (
    request: EvalCaseDetailBridgeRequest,
  ) => Promise<EvalCaseDetailResponse>;
  evalLaunch?: (request: EvalLaunchBridgeRequest) => Promise<EvalLaunchReceipt>;
  evalLaunchBatch?: (
    request: EvalBatchLaunchBridgeRequest,
  ) => Promise<EvalBatchLaunchReceipt>;
  evalCancel?: (request: EvalCancelBridgeRequest) => Promise<EvalCancelReceipt>;
  evalListRuns?: (request: EvalRunsListBridgeRequest) => Promise<EvalRunsListResponse>;
  evalRunDetail?: (
    request: EvalRunDetailBridgeRequest,
  ) => Promise<EvalRunDetailResponse>;
  evalTrialDetail?: (
    request: EvalTrialDetailBridgeRequest,
  ) => Promise<EvalTrialDetailResponse>;
  watchEvalRun?: (
    request: EvalRunWatchBridgeRequest,
    listener: (event: EvalRunWatchEvent) => void,
  ) => Promise<() => void>;
};

export type PackCommand =
  | "listInstalledPacks"
  | "listPackPluginSlots"
  | "readPackAccount"
  | "searchPacks"
  | "packInfo"
  | "installPack"
  | "updatePack"
  | "removePack"
  | "bindPackPlugin"
  | "wirePack"
  | "listPackWireSources"
  | "listDefaultPacks"
  | "approveDefaultPacks"
  | "listDynamicWorkflows"
  | "getDynamicWorkflow"
  | "promoteWorkflow"
  | "signInToPackRegistry"
  | "signOutOfPackRegistry";

export type JoinRequestCommand =
  | "listJoinRequests"
  | "decideJoinRequest"
  | "listJoinMembers"
  | "readJoinHistory"
  | "createRuntimeInvite";

export type HostAccessCommand =
  | "listAllowedFolders"
  | "addAllowedFolder"
  | "removeAllowedFolder"
  | "subscribePluginApprovals"
  | "unsubscribePluginApprovals"
  | "listPendingPluginApprovals"
  | "decidePluginApproval"
  | "readAccessMode"
  | "saveAccessMode"
  | "forgetRememberedCommands";

export type UxPluginCommand =
  | "listUxPlugins"
  | "readUxPluginSource"
  | "callUxData"
  | "listUxDataSurfaces";

export type EvalCommand =
  | "evalCatalog"
  | "evalCaseDetail"
  | "evalLaunch"
  | "evalLaunchBatch"
  | "evalCancel"
  | "evalListRuns"
  | "evalRunDetail"
  | "evalTrialDetail";

export type {
  HomeResetDisposition,
  JoinHistoryView,
  JoinMemberView,
  JoinRequestDecideRequest,
  JoinRequestDecisionView,
  JoinRequestView,
  ManagedServerRepairResult,
  ManagedServerResetResult,
  ManagedServerStatus,
};

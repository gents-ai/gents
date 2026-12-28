import type { AgentWorkspaceRoot } from "@source-inc/gents-desktop-client/generated/AgentWorkspaceRoot";
import type { DesktopApiAdapter } from "@source-inc/gents-desktop-client";
import type { BackendHealth } from "@source-inc/gents-desktop-client";
import type {
  AgentIdentityBinding,
  AgentSaveRequest,
  ChatSendResult,
  DesktopClientSnapshot,
  DesktopOperationsSnapshot,
  DesktopProbeMcpServiceRequest,
  DesktopSessionSnapshot,
  InferenceDiscoveryResult,
  InferenceModelRecommendation,
  InferenceSetupCatalog,
  InitSummary,
  InterruptRequestResult,
  MCPServiceHealthView,
  McpServiceProbeResult,
  SessionProvenanceView,
  TaskRunResult,
  SessionLiveDeltaView,
  SessionRowsView,
} from "@source-inc/gents-desktop-client";
import type { TauriDriverChatRequest } from "../tauri-driver";
import type { LiveBridgeRunner } from "../live-bridge-runner";

type BridgeHttpClient = {
  getJson: <T>(path: string) => Promise<T>;
  postJson: <T = unknown>(
    path: string,
    body: unknown,
    timeoutMs?: number,
  ) => Promise<T>;
};

type BridgeAdapterObservers = {
  onChatRequest?: (request: TauriDriverChatRequest) => void;
  onChatResult?: (result: ChatSendResult) => void;
  onTaskRunResult?: (result: TaskRunResult) => void;
};

export function createRunnerAdapter(runner: LiveBridgeRunner): DesktopApiAdapter {
  return createBridgeHttpAdapter(runner, {
    onChatRequest: (request) => runner.sentRequests.push(request),
    onChatResult: (result) => runner.sendResults.push(result),
    onTaskRunResult: (result) => runner.taskRunResults.push(result),
  });
}

const unsupported = (operation: string) => () =>
  Promise.reject(new Error(`the live bridge runner has no route for ${operation}`));

export function createBridgeHttpAdapter(
  client: BridgeHttpClient,
  observers: BridgeAdapterObservers = {},
): DesktopApiAdapter {
  return {
    readAttachment: async () => {
      throw new Error("Native picker is unavailable in the live browser bridge");
    },
    requestAttachments: unsupported("requestAttachments"),
    provisionAgentIdentity: (nodeDid) =>
      client.postJson<AgentIdentityBinding>("/desktop/agent/identity", {
        node_did: nodeDid,
      }),
    selectAgentWorkspaceRoot: (nodeDid, agentDid, path) =>
      client.postJson<AgentWorkspaceRoot>("/desktop/agent/workspace-root", {
        nodeDid,
        agentDid,
        path,
      }),
    listRuntimeAccess: (nodeDid) =>
      client.postJson("/desktop/runtime/access/list", { nodeDid }),
    decideRuntimeAccess: (request) =>
      client.postJson("/desktop/runtime/access/decide", request),
    recoverHome: unsupported("recoverHome"),
    homeRecoveryAvailable: async () => false,
    removeRuntime: (nodeDid) => client.postJson("/desktop/runtime/remove", { nodeDid }),
    renameRuntime: (nodeDid, label) =>
      client.postJson("/desktop/runtime/rename", { nodeDid, label }),
    listWorkspace: unsupported("listWorkspace"),
    fetchRequestTimeline: unsupported("fetchRequestTimeline"),
    fetchSessionGoal: unsupported("fetchSessionGoal"),
    steerPendingMessage: unsupported("steerPendingMessage"),
    controlGoal: unsupported("controlGoal"),
    recoverGoalSubmission: unsupported("recoverGoalSubmission"),
    resumeGoalSubmission: unsupported("resumeGoalSubmission"),
    acknowledgeGoalSubmission: unsupported("acknowledgeGoalSubmission"),
    withdrawSubmission: unsupported("withdrawSubmission"),
    observeMailboxItem: unsupported("observeMailboxItem"),
    startMailboxRequest: unsupported("startMailboxRequest"),
    dismissMailboxItem: unsupported("dismissMailboxItem"),
    retryRequest: unsupported("retryRequest"),
    forkSessionBeforeMessage: unsupported("forkSessionBeforeMessage"),
    saveSkillConfig: unsupported("saveSkillConfig"),
    deleteSkillConfig: unsupported("deleteSkillConfig"),
    readSkillFile: unsupported("readSkillFile"),
    deleteTaskConfig: unsupported("deleteTaskConfig"),
    deleteBackendConfig: unsupported("deleteBackendConfig"),
    deleteInferenceProfileConfig: unsupported("deleteInferenceProfileConfig"),
    deleteToolServiceConfig: unsupported("deleteToolServiceConfig"),
    deleteAgentConfig: unsupported("deleteAgentConfig"),
    deleteContextConfig: unsupported("deleteContextConfig"),
    probeInferenceEndpoint: unsupported("probeInferenceEndpoint"),
    codexLogin: unsupported("codexLogin"),
    cancelCodexLogin: unsupported("cancelCodexLogin"),
    grokLogin: unsupported("grokLogin"),
    cancelGrokLogin: unsupported("cancelGrokLogin"),
    googleLogin: unsupported("googleLogin"),
    cancelGoogleLogin: unsupported("cancelGoogleLogin"),
    claudeLogin: unsupported("claudeLogin"),
    cancelClaudeLogin: unsupported("cancelClaudeLogin"),
    listInstalledPacks: (nodeDid) =>
      nodeDid
        ? client.postJson("/desktop/packs/installed", { nodeDid })
        : client.getJson("/desktop/packs/installed"),
    listPackPluginSlots: () => client.getJson("/desktop/packs/plugin-slots"),
    readPackAccount: () => client.getJson("/desktop/packs/account"),
    searchPacks: (query, page) =>
      client.postJson("/desktop/packs/search", { query, page }),
    packInfo: (pack) => client.postJson("/desktop/packs/info", { package: pack }),
    installPack: (request) =>
      client.postJson("/desktop/packs/install", request, 300_000),
    updatePack: unsupported("updatePack"),
    removePack: unsupported("removePack"),
    bindPackPlugin: unsupported("bindPackPlugin"),
    wirePack: unsupported("wirePack"),
    listPackWireSources: () => client.getJson("/desktop/packs/wire-sources"),
    listDefaultPacks: () => Promise.resolve({ packs: [] }),
    approveDefaultPacks: unsupported("approveDefaultPacks"),
    listDynamicWorkflows: unsupported("listDynamicWorkflows"),
    getDynamicWorkflow: unsupported("getDynamicWorkflow"),
    promoteWorkflow: unsupported("promoteWorkflow"),
    signInToPackRegistry: unsupported("signInToPackRegistry"),
    signOutOfPackRegistry: unsupported("signOutOfPackRegistry"),
    listAllowedFolders: unsupported("listAllowedFolders"),
    addAllowedFolder: unsupported("addAllowedFolder"),
    removeAllowedFolder: unsupported("removeAllowedFolder"),
    subscribePluginApprovals: unsupported("subscribePluginApprovals"),
    unsubscribePluginApprovals: unsupported("unsubscribePluginApprovals"),
    listPendingPluginApprovals: unsupported("listPendingPluginApprovals"),
    decidePluginApproval: unsupported("decidePluginApproval"),
    readAccessMode: unsupported("readAccessMode"),
    saveAccessMode: unsupported("saveAccessMode"),
    forgetRememberedCommands: unsupported("forgetRememberedCommands"),
    listUxPlugins: () => client.getJson("/desktop/ux/plugins"),
    readUxPluginSource: (id) => client.postJson("/desktop/ux/source", { id }),
    callUxData: (request) =>
      client.postJson("/desktop/ux/data", { ...request, args: request.args ?? {} }),
    listUxDataSurfaces: (request) => client.postJson("/desktop/ux/surfaces", request),

    fetchDesktopSnapshot: async () =>
      client.getJson<DesktopClientSnapshot>("/desktop/client/snapshot"),
    initLocalStandardRuntime: async () =>
      client.postJson<InitSummary>("/desktop/init", {}),
    startDesktopClient: async () =>
      client.postJson<DesktopClientSnapshot>("/desktop/client/start", {}),
    shutdownDesktopClient: async () =>
      client.postJson<DesktopClientSnapshot>("/desktop/client/shutdown", {}),
    setSelectedNode: async (nodeDid) => {
      await client.postJson("/desktop/selected-node", { nodeDid });
    },
    requestRuntimeAccess: async (serverAddress) =>
      client.postJson("/desktop/runtime/access/request", { serverAddress }),
    createRuntimeInvite: unsupported("createRuntimeInvite"),
    fetchSessionSnapshot: async (sessionId, nodeDid, requestId, timelinePage) =>
      client.postJson<DesktopSessionSnapshot | null>("/desktop/session/snapshot", {
        sessionId,
        nodeDid: nodeDid ?? null,
        requestId: requestId ?? null,
        timelineLimit: timelinePage?.limit,
      }),
    reloadSession: async (sessionId, nodeDid) => {
      await client.postJson("/desktop/session/reload", {
        sessionId,
        nodeDid,
      });
    },
    fetchSessionRows: async (request) =>
      client.postJson<SessionRowsView | null>("/desktop/session/rows", request),
    fetchSessionLiveDelta: async (request) =>
      client.postJson<SessionLiveDeltaView>("/desktop/session/live-delta", request),
    sendChatMessage: async (request) => {
      const normalized: TauriDriverChatRequest = {
        ...request,
        nodeDid: request.nodeDid,
        agentDid: request.agentDid ?? null,
        sessionId: request.sessionId ?? null,
        content: request.content,
      };
      observers.onChatRequest?.(normalized);
      const result = await client.postJson<ChatSendResult>(
        "/desktop/chat/send",
        normalized,
      );
      observers.onChatResult?.(result);
      return result;
    },
    editPendingQueue: async (request) =>
      client.postJson("/desktop/queue/edit", request),
    setSessionArchived: async (request) =>
      client.postJson("/desktop/session/archive", request),
    renameSession: async (request) => {
      await client.postJson("/desktop/session/rename", request);
    },
    saveNodeConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/node/save", request),
    setDefaultAgent: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/node/default-agent", request),
    saveAgentConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/agent/save", request),
    saveBackendConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/backend/save", request),
    setBackendRotation: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/backend/rotation", request),
    saveInferenceProfileConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>(
        "/desktop/inference-profile/save",
        request,
      ),
    applyConfigComponents: async (request) =>
      client.postJson<DesktopClientSnapshot>(
        "/desktop/config/components/apply",
        request,
      ),
    patchConfigComponents: async (request) =>
      client.postJson<DesktopClientSnapshot>(
        "/desktop/config/components/patch",
        request,
      ),
    getInferenceSetupCatalog: async () =>
      client.getJson<InferenceSetupCatalog>("/desktop/inference/setup/catalog"),
    discoverInferenceModels: async (request) =>
      client.postJson<InferenceDiscoveryResult>(
        "/desktop/inference/models/discover",
        request,
      ),
    getInferenceModelRecommendation: async (request) =>
      client.postJson<InferenceModelRecommendation>(
        "/desktop/inference/model/recommendation",
        request,
      ),
    getInferenceBackendRecommendation: async (request) =>
      client.postJson<InferenceModelRecommendation>(
        "/desktop/inference/backend/recommendation",
        request,
      ),
    saveToolsConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/tools/save", request),
    saveToolServiceConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/tool-service/save", request),
    testToolService: async (request) =>
      client.postJson("/desktop/tool-service/test", request),
    saveTaskConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/task/save", request),
    saveScheduleConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/schedule/save", request),
    runSchedule: async (request) => {
      const result = await client.postJson<TaskRunResult>(
        "/desktop/schedule/run",
        request,
      );
      observers.onTaskRunResult?.(result);
      return result;
    },
    saveTriggerConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/trigger/save", request),
    saveEventSourceConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/event-source/save", request),
    deleteEventSourceConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/event-source/delete", request),
    deleteTriggerConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/trigger/delete", request),
    deleteScheduleConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/schedule/delete", request),
    deleteToolsConfig: async (request) =>
      client.postJson<DesktopClientSnapshot>("/desktop/tools/delete", request),
    runTask: async (request) => {
      const result = await client.postJson<TaskRunResult>("/desktop/task/run", request);
      observers.onTaskRunResult?.(result);
      return result;
    },
    sessionProvenance: async (request) =>
      client.postJson<SessionProvenanceView>("/desktop/session-provenance", request),
    listBackendsWithHealth: async () =>
      client.getJson<BackendHealth[]>("/desktop/backend-health"),
    listMcpServicesWithHealth: async () =>
      client.getJson<MCPServiceHealthView[]>("/desktop/mcp-health"),
    probeMcpService: async (nodeDid, serviceId) =>
      client.postJson<McpServiceProbeResult>("/desktop/mcp/probe", {
        nodeDid,
        serviceId,
      } satisfies DesktopProbeMcpServiceRequest),
    fetchOperationsSnapshot: async (request) =>
      client.postJson<DesktopOperationsSnapshot>(
        "/desktop/operations/snapshot",
        request,
      ),
    interruptRequest: async (request) =>
      client.postJson<InterruptRequestResult>("/desktop/interrupt/request", request),
    backgroundTool: async (request) =>
      client.postJson<boolean>("/desktop/tool/background", request),
    jobControl: async () => {
      throw new Error("desktop_job_control is not served by the live bridge runner");
    },
    processControl: unsupported("processControl"),
    listJobs: unsupported("listJobs"),
    getJobView: unsupported("getJobView"),
  };
}

export function createFixtureHelpers(runner: {
  postJson: <T>(path: string, body: unknown) => Promise<T>;
}) {
  return {
    /** Write an agent document on the remote node; the write triggers P2P
     *  replication so the same document becomes visible on the desktop node
     *  (write-on-A, read-on-B). Requires the runner's --live flag (GENTS_TAURI_LIVE=1). */
    saveAgentConfigOnRemote: async (request: AgentSaveRequest) =>
      runner.postJson<{ ok: boolean }>(
        "/desktop/test-fixture/remote-save-agent",
        request,
      ),
  };
}

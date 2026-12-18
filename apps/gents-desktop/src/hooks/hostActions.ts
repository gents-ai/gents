import type {
  AllowedFolderAccess,
  DefaultPackApproval,
  DesktopApiAdapter,
  EvalBatchLaunchBridgeRequest,
  EvalCancelBridgeRequest,
  EvalCaseDetailBridgeRequest,
  EvalCatalogBridgeRequest,
  EvalLaunchBridgeRequest,
  EvalRunDetailBridgeRequest,
  EvalRunWatchBridgeRequest,
  EvalRunWatchEvent,
  EvalRunsListBridgeRequest,
  EvalTrialDetailBridgeRequest,
  PackEditedChoice,
  PackInstallRequest,
  PackWireRequest,
  PluginApprovalDecision,
  WorkflowPromoteRequest,
  UxDataCallRequest,
  UxDataSurfacesRequest,
} from "@source-inc/gents-desktop-client";

import { openInBrowser } from "../lib/externalLinks";
import { inNativeShell } from "../lib/nativeShell";

export function createHostActions({ api }: { api: DesktopApiAdapter }) {
  return {
    listInstalledPacks: (nodeDid?: string) => api.listInstalledPacks(nodeDid),
    listPackPluginSlots: () => api.listPackPluginSlots(),
    readPackAccount: () => api.readPackAccount(),
    searchPacks: (query: string, page: number) => api.searchPacks(query, page),
    packInfo: (pack: string) => api.packInfo(pack),
    installPack: (request: PackInstallRequest) => api.installPack(request),
    updatePack: (pack: string, edited: PackEditedChoice) =>
      api.updatePack(pack, edited),
    removePack: (pack: string, edited?: PackEditedChoice) =>
      api.removePack(pack, edited),
    bindPackPlugin: (plugin: string, profile: string | null) =>
      api.bindPackPlugin(plugin, profile),
    wirePack: (request: PackWireRequest) => api.wirePack(request),
    listPackWireSources: () => api.listPackWireSources(),
    listDefaultPacks: () => api.listDefaultPacks(),
    approveDefaultPacks: (packs: DefaultPackApproval[]) =>
      api.approveDefaultPacks(packs),
    listDynamicWorkflows: () => api.listDynamicWorkflows(),
    getDynamicWorkflow: (selector: string) => api.getDynamicWorkflow(selector),
    promoteWorkflow: (request: WorkflowPromoteRequest) => api.promoteWorkflow(request),
    signInToPackRegistry: (token: string) => api.signInToPackRegistry(token),
    signOutOfPackRegistry: () => api.signOutOfPackRegistry(),
    listAllowedFolders: () => api.listAllowedFolders(),
    addAllowedFolder: (path: string, access: AllowedFolderAccess) =>
      api.addAllowedFolder(path, access),
    removeAllowedFolder: (path: string) => api.removeAllowedFolder(path),
    subscribePluginApprovals: (token: string) => api.subscribePluginApprovals(token),
    unsubscribePluginApprovals: (token: string) =>
      api.unsubscribePluginApprovals(token),
    listPendingPluginApprovals: () => api.listPendingPluginApprovals(),
    decidePluginApproval: (id: string, decision: PluginApprovalDecision) =>
      api.decidePluginApproval(id, decision),
    listUxPlugins: (nodeDid?: string | null) => api.listUxPlugins(nodeDid),
    readUxPluginSource: (id: string, nodeDid?: string | null) =>
      api.readUxPluginSource(id, nodeDid),
    callUxData: (request: UxDataCallRequest) => api.callUxData(request),
    watchUxData: (
      request: UxDataCallRequest,
      listener: (
        event: import("@source-inc/gents-desktop-client").UxDataWatchEvent,
      ) => void,
    ) => {
      if (!api.watchUxData)
        return Promise.reject(new Error("Pack updates are unavailable."));
      return api.watchUxData(request, listener);
    },
    listUxDataSurfaces: (request: UxDataSurfacesRequest) =>
      api.listUxDataSurfaces(request),
    evalCatalog: (request: EvalCatalogBridgeRequest) => {
      if (!api.evalCatalog)
        return Promise.reject(new Error("Eval operations are unavailable."));
      return api.evalCatalog(request);
    },
    evalCaseDetail: (request: EvalCaseDetailBridgeRequest) => {
      if (!api.evalCaseDetail)
        return Promise.reject(new Error("Eval operations are unavailable."));
      return api.evalCaseDetail(request);
    },
    evalLaunch: (request: EvalLaunchBridgeRequest) => {
      if (!api.evalLaunch)
        return Promise.reject(new Error("Eval operations are unavailable."));
      return api.evalLaunch(request);
    },
    evalLaunchBatch: (request: EvalBatchLaunchBridgeRequest) => {
      if (!api.evalLaunchBatch)
        return Promise.reject(new Error("Eval operations are unavailable."));
      return api.evalLaunchBatch(request);
    },
    evalCancel: (request: EvalCancelBridgeRequest) => {
      if (!api.evalCancel)
        return Promise.reject(new Error("Eval operations are unavailable."));
      return api.evalCancel(request);
    },
    evalListRuns: (request: EvalRunsListBridgeRequest) => {
      if (!api.evalListRuns)
        return Promise.reject(new Error("Eval operations are unavailable."));
      return api.evalListRuns(request);
    },
    evalRunDetail: (request: EvalRunDetailBridgeRequest) => {
      if (!api.evalRunDetail)
        return Promise.reject(new Error("Eval operations are unavailable."));
      return api.evalRunDetail(request);
    },
    evalTrialDetail: (request: EvalTrialDetailBridgeRequest) => {
      if (!api.evalTrialDetail)
        return Promise.reject(new Error("Eval operations are unavailable."));
      return api.evalTrialDetail(request);
    },
    watchEvalRun: (
      request: EvalRunWatchBridgeRequest,
      listener: (event: EvalRunWatchEvent) => void,
    ) => {
      if (!api.watchEvalRun)
        return Promise.reject(new Error("Eval stream updates are unavailable."));
      return api.watchEvalRun(request, listener);
    },
    async openExternalUrl(url: string) {
      if (inNativeShell() && api.openExternalUrl) {
        try {
          await api.openExternalUrl(url);
          return;
        } catch (error) {
          console.warn("bridge could not open the link", error);
        }
      }
      await openInBrowser(url);
    },
  };
}

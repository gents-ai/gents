import type {
  AllowedFolderAccess,
  DefaultPackApproval,
  DesktopApiAdapter,
  PackEditedChoice,
  PackInstallRequest,
  PackWireRequest,
  PluginApprovalDecision,
  WorkflowPromoteRequest,
  PackPluginCallRequest,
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
    callPackPlugin: (request: PackPluginCallRequest) => api.callPackPlugin(request),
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

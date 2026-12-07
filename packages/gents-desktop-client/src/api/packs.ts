import type {
  DefaultPackApproval,
  PackEditedChoice,
  PackInstallRequest,
  DynamicWorkflow,
  DynamicWorkflows,
  PackWireRequest,
  WorkflowPromoteRequest,
  WorkflowPromoted,
  PackWireEntry,
  PackWireSources,
} from "../types/packs.js";
import type { createDesktopInvoker } from "./invoke.js";
import type { DesktopApiAdapter, PackCommand } from "./types.js";

export function createPackCommands(
  invokeDesktop: ReturnType<typeof createDesktopInvoker>,
): Pick<DesktopApiAdapter, PackCommand> {
  return {
    listInstalledPacks: (nodeDid) =>
      invokeDesktop(
        "desktop_pack_installed",
        nodeDid ? { nodeDid } : undefined,
      ),
    listPackPluginSlots: () => invokeDesktop("desktop_pack_plugin_slots"),
    readPackAccount: () => invokeDesktop("desktop_pack_whoami"),
    searchPacks: (query: string, page: number) =>
      invokeDesktop("desktop_pack_search", { query, page }),
    packInfo: (pack: string) =>
      invokeDesktop("desktop_pack_info", { package: pack }),
    installPack: (request: PackInstallRequest) =>
      invokeDesktop("desktop_pack_install", { request }),
    updatePack: (pack: string, edited: PackEditedChoice) =>
      invokeDesktop("desktop_pack_update", { package: pack, edited }).then(
        () => undefined,
      ),
    removePack: (pack: string, edited: PackEditedChoice = "refuse") =>
      invokeDesktop("desktop_pack_remove", { package: pack, edited }).then(
        () => undefined,
      ),
    bindPackPlugin: (plugin: string, profile: string | null) =>
      invokeDesktop("desktop_pack_plugin_bind", {
        request: { plugin, profile },
      }).then(() => undefined),
    wirePack: (request: PackWireRequest) =>
      invokeDesktop("desktop_pack_wire", { request }).then(
        (report) => report as PackWireEntry,
      ),
    listPackWireSources: () =>
      invokeDesktop("desktop_pack_wire_sources").then(
        (report) => report as PackWireSources,
      ),
    listDefaultPacks: () => invokeDesktop("desktop_default_packs"),
    approveDefaultPacks: (packs: DefaultPackApproval[]) =>
      invokeDesktop("desktop_default_packs_approve", { request: { packs } }),
    listDynamicWorkflows: () =>
      invokeDesktop("desktop_workflows_dynamic").then(
        (report) => report as DynamicWorkflows,
      ),
    getDynamicWorkflow: (selector: string) =>
      invokeDesktop("desktop_workflow_dynamic", { selector }).then(
        (report) => report as DynamicWorkflow,
      ),
    promoteWorkflow: (request: WorkflowPromoteRequest) =>
      invokeDesktop("desktop_workflow_promote", { request }).then(
        (report) => report as WorkflowPromoted,
      ),
    signInToPackRegistry: (token: string) =>
      invokeDesktop("desktop_pack_login", { token }).then(() => undefined),
    signOutOfPackRegistry: () =>
      invokeDesktop("desktop_pack_logout").then(() => undefined),
  };
}

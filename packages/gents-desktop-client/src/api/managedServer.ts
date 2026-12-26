import type { createDesktopInvoker } from "./invoke.js";
import type { DesktopApiAdapter } from "./types.js";

type ManagedServerCommand =
  | "managedServerStatus"
  | "startManagedServer"
  | "enrollManagedServer"
  | "restartManagedServer"
  | "resetManagedServer"
  | "resetClient"
  | "repairManagedServer"
  | "validateManagedServerRoot"
  | "selectAgentWorkspaceRoot"
  | "openManagedServerLoginItems"
  | "commitManagedServerAutoStart"
  | "stopManagedServer"
  | "setManagedServerAutoStart"
  | "managedServerReach"
  | "setManagedServerReach";

export function createManagedServerCommands(
  invokeDesktop: ReturnType<typeof createDesktopInvoker>,
): Pick<DesktopApiAdapter, ManagedServerCommand> {
  return {
    managedServerStatus: () => invokeDesktop("desktop_managed_server_status"),
    enrollManagedServer: () => invokeDesktop("desktop_managed_server_enroll"),
    startManagedServer: (nodeName, authority) =>
      invokeDesktop("desktop_managed_server_start", {
        request: {
          nodeName,
          toolCeiling: authority?.toolCeiling ?? null,
          toolRoot: authority?.toolRoot ?? null,
        },
      }),
    restartManagedServer: (nodeName, authority) =>
      invokeDesktop("desktop_managed_server_restart", {
        request: { nodeName, ...authority },
      }),
    repairManagedServer: () => invokeDesktop("desktop_managed_server_repair"),
    resetManagedServer: (confirmation, disposition, fullReset) =>
      invokeDesktop("desktop_managed_server_reset", {
        request: {
          confirmation: confirmation ?? null,
          disposition: disposition ?? null,
          fullReset: fullReset ?? false,
        },
      }),
    resetClient: (confirmation, disposition) =>
      invokeDesktop("desktop_client_reset", {
        confirmation: confirmation ?? null,
        disposition: disposition ?? null,
      }),
    validateManagedServerRoot: (path) =>
      invokeDesktop("desktop_managed_server_validate_root", {
        request: { path },
      }).then((result) => result.canonicalPath),
    selectAgentWorkspaceRoot: (nodeDid, agentDid, path) =>
      invokeDesktop("desktop_agent_workspace_root_select", {
        request: { nodeDid, agentDid, path },
      }),
    openManagedServerLoginItems: () =>
      invokeDesktop("desktop_managed_server_open_login_items"),
    commitManagedServerAutoStart: (_nodeName) =>
      invokeDesktop("desktop_managed_server_set_auto_start", {
        enabled: true,
      }),
    stopManagedServer: (disableAutoStart) =>
      invokeDesktop("desktop_managed_server_stop", {
        disableAutoStart,
      }),
    setManagedServerAutoStart: (enabled) =>
      invokeDesktop("desktop_managed_server_set_auto_start", {
        enabled,
      }),
    managedServerReach: () => invokeDesktop("desktop_managed_server_reach"),
    setManagedServerReach: (address) =>
      invokeDesktop("desktop_managed_server_set_reach", {
        request: { address },
      }),
  };
}

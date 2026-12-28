import type {
  AccessModeForgetCommands,
  AccessModeSave,
  AccessModeScope,
  AllowedFolderAccess,
  PluginApprovalDecision,
} from "../types/hostAccess.js";
import type { createDesktopInvoker } from "./invoke.js";
import type { DesktopApiAdapter, HostAccessCommand } from "./types.js";

export function createHostAccessCommands(
  invokeDesktop: ReturnType<typeof createDesktopInvoker>,
): Pick<DesktopApiAdapter, HostAccessCommand> {
  return {
    listAllowedFolders: () => invokeDesktop("desktop_allowed_dirs_list"),
    addAllowedFolder: (path: string, access: AllowedFolderAccess) =>
      invokeDesktop("desktop_allowed_dirs_add", { path, access }),
    removeAllowedFolder: (path: string) =>
      invokeDesktop("desktop_allowed_dirs_remove", { path }),
    subscribePluginApprovals: (token: string) =>
      invokeDesktop("desktop_plugin_approval_subscribe", { token }),
    unsubscribePluginApprovals: (token: string) =>
      invokeDesktop("desktop_plugin_approval_unsubscribe", { token }),
    listPendingPluginApprovals: () =>
      invokeDesktop("desktop_plugin_approvals_pending"),
    decidePluginApproval: (id: string, decision: PluginApprovalDecision) =>
      invokeDesktop("desktop_plugin_approval_decide", { id, decision }),
    readAccessMode: (request: AccessModeScope) =>
      invokeDesktop("desktop_workspace_permissions", { request }),
    saveAccessMode: (request: AccessModeSave) =>
      invokeDesktop("desktop_workspace_permissions_save", { request }),
    forgetRememberedCommands: (request: AccessModeForgetCommands) =>
      invokeDesktop("desktop_workspace_permissions_forget_commands", { request }),
  };
}

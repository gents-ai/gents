import type { createDesktopInvoker } from "./invoke.js";
import type { DesktopApiAdapter, JoinRequestCommand } from "./types.js";

export function createJoinRequestCommands(
  invokeDesktop: ReturnType<typeof createDesktopInvoker>,
): Pick<DesktopApiAdapter, JoinRequestCommand> {
  return {
    listJoinRequests: (nodeDid) =>
      invokeDesktop("desktop_join_requests_list", { nodeDid }),
    decideJoinRequest: (request) =>
      invokeDesktop("desktop_join_request_decide", { request }),
    listJoinMembers: (nodeDid) =>
      invokeDesktop("desktop_join_members_list", { nodeDid }),
    readJoinHistory: (nodeDid) =>
      invokeDesktop("desktop_join_history_read", { nodeDid }),
    readSharedHome: (nodeDid) =>
      invokeDesktop("desktop_shared_home_read", { nodeDid }),
    recoverSharedHome: (nodeDid, confirmDataLoss) =>
      invokeDesktop("desktop_shared_home_recover", {
        nodeDid,
        confirmDataLoss,
      }),
    removeSharedHomeDevice: (nodeDid, deviceDid) =>
      invokeDesktop("desktop_shared_home_remove", { nodeDid, deviceDid }),
  };
}

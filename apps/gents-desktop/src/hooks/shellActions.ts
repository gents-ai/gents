import type {
  DesktopApiAdapter,
  DesktopClientSnapshot,
  DesktopOperationsSnapshotRequest,
} from "@source-inc/gents-desktop-client";

import { createChatActions } from "./chatActions";
import { createConfigActions } from "./configActions";
import { createHostActions } from "./hostActions";
import { createMailboxActions } from "./mailboxActions";
import { createPeerActions } from "./peerActions";
import { createSelectionActions } from "./selectionActions";
import { createTaskActions } from "./taskActions";
import { selection } from "./selectionStore";
import type { SendAttachmentStore } from "./sendAttachments";
import type { createSessionReads } from "./sessionReads";
import type { ShellProjection, ShellStores } from "./shellProjection";
import { type ReportFailure } from "./actionFailure";

type ShellActionParams = {
  api: DesktopApiAdapter;
  stores: ShellStores;
  project: () => ShellProjection;
  reads: ReturnType<typeof createSessionReads>;
  client: {
    refreshSnapshot: () => Promise<void>;
    mutateSnapshot: <T>(operation: () => Promise<T>) => Promise<T>;
    ensureDesktopClientStarted: () => Promise<DesktopClientSnapshot>;
  };
  reportFailure: ReportFailure;
  sendAttachments: SendAttachmentStore;
};

export function createShellActions({
  api,
  stores,
  project,
  reads,
  client: { refreshSnapshot, mutateSnapshot, ensureDesktopClientStarted },
  reportFailure,
  sendAttachments,
}: ShellActionParams) {
  const route = createSelectionActions({ stores });
  return {
    ...reads,
    ...route,
    refreshSnapshot,
    readSnapshot: () => api.fetchDesktopSnapshot(),
    listRuntimeAccess: api.listRuntimeAccess,
    decideRuntimeAccess: api.decideRuntimeAccess,
    recoverHome: async (nodeDid: string) => {
      if (!api.recoverHome) throw new Error("This app cannot recover a home.");
      await api.recoverHome(nodeDid);
    },
    homeRecoveryAvailable: async (nodeDid: string) =>
      (await api.homeRecoveryAvailable?.(nodeDid)) ?? false,
    fetchOperationsSnapshot: (request: DesktopOperationsSnapshotRequest) =>
      api.fetchOperationsSnapshot(request),
    canOpenDbExplorer: Boolean(api.openDbExplorer),
    openDbExplorer: async () => {
      await api.openDbExplorer?.();
    },
    ...createMailboxActions({
      api,
      stores,
      refreshSnapshot,
      reportFailure,
      sendAttachments,
    }),
    clearMailboxCause: () => selection.releaseMailboxRoute(stores.selection),
    ...createPeerActions({
      api,
      stores,
      ensureDesktopClientStarted,
      mutateSnapshot,
      refreshSnapshot,
      reportFailure,
      selectNode: route.selectNode,
    }),
    ...createConfigActions({ api, mutateSnapshot, reportFailure }),
    ...createHostActions({ api }),
    ...createTaskActions({
      api,
      store: stores.selection,
      refreshSnapshot,
      reportFailure,
    }),
    ...createChatActions({
      api,
      stores,
      project,
      refreshSession: reads.refreshSession,
      refreshSnapshot,
      reportFailure,
      sendAttachments,
    }),
    captureComposeIntent: () => selection.captureIntent(stores.selection),
    acceptsComposeIntent: (captured: number) =>
      selection.acceptsIntent(stores.selection, captured),
  };
}

export type ShellActions = ReturnType<typeof createShellActions>;

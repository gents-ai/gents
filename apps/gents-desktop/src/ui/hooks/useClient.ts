import { useMemo } from "react";
import { useStore } from "zustand";
import { useShallow } from "zustand/react/shallow";

import { interruptControl } from "../../hooks/turnControl";

import {
  projectRuntimeConnectionStatus,
  runtimeConnectionBlocksAdmission,
  type MailboxItemView,
  type SessionSummary,
} from "@source-inc/gents-desktop-client";

import {
  firstNode,
  nodeKeyOf,
  nodeOrFirst,
  sessionKeyOf,
  type NodeView,
} from "../../hooks/fleetStore";
import { usePinnedSessions } from "@/preferences";
import { useListViews } from "../app/listViews";
import { passes } from "../lib/session-filter";

import { recentFolders, sessionFolder, takesFolder } from "../../hooks/chatFolders";
import { useIncompatibleHome } from "../../hooks/useIncompatibleHome";
import { canPickDirectory } from "../../lib/nativeShell";
import { useApp, useView } from "../app/AppContext";
import { configIsRead, isLocalNode } from "../lib/firstRun";
import { connectionLine } from "../lib/nodeConnection";
import { isWorkingNode, workingNode } from "../lib/nodes";
import {
  defaultScope,
  fleetNodes,
  mailboxInScope,
  newestFirst,
  scopeContextOf,
  sessionsInScope,
  type ScopeContext,
} from "../lib/scope";
import { useFleet } from "./useFleet";
import { clientRunning, syncHealthOf } from "../../hooks/clientStore";

export function useBootstrap() {
  return useStore(useApp().stores.client, (state) => state.snapshot?.bootstrap);
}

/** the DID this app itself uses to reach its nodes */
export function useThisAppDid() {
  return useStore(
    useApp().stores.client,
    (state) => state.snapshot?.client?.clientDid ?? null,
  );
}

export function useHomeDid() {
  return useStore(
    useApp().stores.client,
    (state) => state.snapshot?.bootstrap.initNodeDid ?? null,
  );
}

export function useSelectedNodeDid(): string | null {
  const nodeDid = useApp().stores.selection.use.nodeDid();
  const first = useFleet((state) => firstNode(state)?.nodeDid ?? null);
  return nodeDid ?? first;
}

export function useSelectedNode(): NodeView | null {
  const nodeDid = useApp().stores.selection.use.nodeDid();
  return useFleet((state) => nodeOrFirst(state, nodeDid));
}

/** A remote node's settings are editable once the app has read them from its
    operator endpoint. */
export function useNodeConfigReadOnly(node: NodeView): string | null {
  const homeDid = useHomeDid();
  const read = useStore(useApp().stores.client, (state) =>
    state.snapshot ? configIsRead(state.snapshot, node.nodeDid) : false,
  );
  if (isLocalNode(node, homeDid)) return null;
  const name = node.node.displayName ?? node.label;
  if (runtimeConnectionBlocksAdmission(node.runtimeConnection))
    return `Read-only here: ${connectionLine(name, projectRuntimeConnectionStatus(node.runtimeConnection))}.`;
  if (read) return null;
  return `Read-only here: this app couldn’t read ${name}’s configuration. Ask its owner to check this device’s access.`;
}

export function useSelectedNodeMailboxItem(
  itemId: string | null | undefined,
): MailboxItemView | null {
  const nodeDid = useApp().stores.selection.use.nodeDid();
  return useFleet((state) => {
    const node = nodeOrFirst(state, nodeDid);
    if (!node || !itemId) return null;
    return state.mailboxOf[nodeKeyOf(node)]?.find((m) => m.itemId === itemId) ?? null;
  });
}

export function useWorkingNode(): NodeView | null {
  const homeDid = useHomeDid();
  return useFleet((state) => workingNode(fleetNodes(state), homeDid));
}

export function useNodeCount() {
  return useFleet((state) => state.nodeKeys.length);
}

export function useOnline() {
  return useStore(useApp().stores.client, clientRunning);
}

export function useAccessRequests() {
  return useStore(
    useApp().stores.client,
    (state) => state.snapshot?.client?.accessRequests,
  );
}

export function useSyncHealth() {
  return useStore(useApp().stores.client, syncHealthOf);
}

export function useToolAuthority() {
  return useStore(
    useApp().stores.client,
    useShallow((state) => ({
      root: state.snapshot?.bootstrap.initToolRoot,
      ceiling: state.snapshot?.bootstrap.initToolCeiling,
    })),
  );
}

export function useNodeReach(node: NodeView) {
  const homeDid = useHomeDid();
  const own = useToolAuthority();
  const local = isWorkingNode(node, homeDid);
  const env =
    node.agentEnvironments.find((e) => e.isDefault) ??
    node.agentEnvironments[0] ??
    null;
  return {
    local,
    root: (local ? own.root : env?.workspaceRoot) ?? null,
    ceiling: (local ? own.ceiling : null) ?? null,
    env,
  };
}

export function useInScope<T>(pick: (ctx: ScopeContext) => T): T {
  const selectedNodeDid = useSelectedNodeDid();
  const homeDid = useHomeDid();
  return useFleet(
    useShallow((state) => pick(scopeContextOf(state, selectedNodeDid, homeDid))),
  );
}

export function useMailboxCount() {
  return useInScope((ctx) => mailboxInScope(defaultScope("mailbox"), ctx).length);
}

export function useNavSessions(limit: number) {
  const keys = usePinnedSessions();
  const filter = useListViews((views) => views.recentFilter);
  const scoped = useInScope((ctx) => sessionsInScope(defaultScope("recents"), ctx));
  const recentCandidates = useMemo(
    () => scoped.filter((s) => s.archivedAt === null).sort(newestFirst),
    [scoped],
  );
  return useMemo(() => {
    const pins = new Set(keys);
    const byKey = new Map<string, SessionSummary>();
    const recent: SessionSummary[] = [];
    for (const session of recentCandidates) {
      const key = sessionKeyOf(session);
      if (pins.has(key)) byKey.set(key, session);
      else if (recent.length < limit && passes(session, filter)) recent.push(session);
    }
    const pinned = keys.flatMap((key) => byKey.get(key) ?? []);
    return { pinned, recent, recentCandidates };
  }, [recentCandidates, keys, filter, limit]);
}

export function useSelectedAgentDid() {
  return useView((view) => view.agentReadiness.agentDid);
}

export function useChatFolder() {
  const { stores } = useApp();
  const sessionId = stores.selection.use.sessionId();
  const nodeDid = useSelectedNodeDid();
  const homeDid = useHomeDid();
  const folders = useStore(stores.chat, (state) => state.folders);
  return useFleet((fleet) =>
    sessionFolder(folders, fleet, homeDid, nodeDid, sessionId),
  );
}

/** Whether the composer offers a folder: only the native app picks one, and
    only for this computer's own node. */
export function useFolderOffered() {
  const nodeDid = useSelectedNodeDid();
  const homeDid = useHomeDid();
  const taken = useFleet((fleet) => takesFolder(fleet, homeDid, nodeDid));
  return taken && canPickDirectory();
}

export function useRecentFolders() {
  const { stores } = useApp();
  const folders = useStore(stores.chat, (state) => state.folders);
  return useMemo(() => recentFolders(folders), [folders]);
}

export function useMailboxCause() {
  const { stores } = useApp();
  const route = stores.selection.use.mailboxRoute();
  const agentDid = useSelectedAgentDid();
  const sessionId = stores.selection.use.sessionId();
  return route ? { itemId: route.itemId, agentDid: agentDid ?? "", sessionId } : null;
}

export function useStartup() {
  const { stores, lifecycle } = useApp();
  const managedServerWait = useStore(stores.localServer, (s) => s.wait);
  const state = useStore(
    stores.client,
    useShallow((s) => ({
      phase: s.startupPhase,
      error: s.error,
      repairPeers: s.repairPeers,
      diagnosticsHint:
        s.snapshot?.bootstrap.diagnosticsHint || s.startupDiagnosticsHint,
    })),
  );
  return {
    ...state,
    managedServerWait,
    incompatibleHome: useIncompatibleHome(stores.client, lifecycle.home),
  };
}

export function useSessionLoad() {
  return useStore(useApp().stores.session, (state) => state.load);
}

export function useTurnInFlight() {
  return useView(
    ({ shellProjection: { workflow, turnState } }) =>
      workflow.kind === "awaitingObservation" ||
      interruptControl(workflow.kind, turnState, false, false) !== "hidden",
  );
}

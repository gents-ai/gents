import { useEffect, useMemo, useState } from "react";
import { useStore } from "zustand";
import { useShallow } from "zustand/react/shallow";

import { interruptControl } from "@/hooks/turnControl";

import {
  projectRuntimeConnectionStatus,
  runtimeConnectionBlocksAdmission,
  type SessionSummary,
} from "@source-inc/gents-desktop-client";

import {
  firstNode,
  nodeOrFirst,
  sessionKeyOf,
  type NodeView,
} from "@/hooks/fleetStore";
import { usePinnedSessions } from "@/ui/preferences";
import { useListViews } from "@/ui/app/listViews";
import { passes } from "@/ui/lib/session-filter";

import { recentFolders, sessionFolder, takesFolder } from "@/hooks/chatFolders";
import { useIncompatibleHome } from "@/hooks/useIncompatibleHome";
import { canPickDirectory } from "@/lib/nativeShell";
import { useApp, useView } from "@/ui/app/AppContext";
import { configIsRead, isLocalNode } from "@/ui/lib/firstRun";
import { connectionLine } from "@/ui/lib/nodeConnection";
import { ceilingFromInit } from "@/ui/lib/managedRuntimeAuthority";
import { isWorkingNode, workingNode } from "@/ui/lib/nodes";
import { isWithin } from "@/ui/lib/paths";
import {
  defaultScope,
  fleetNodes,
  newestFirst,
  scopeContextOf,
  sessionsInScope,
  type ScopeContext,
} from "@/ui/lib/scope";
import { useFleet } from "./useFleet";
import { clientRunning, syncHealthOf } from "@/hooks/clientStore";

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

/** The folder this computer's node works in, when `folder` is outside it: the
    node turns down a message that names one. Null for a node without file
    access, which is held to none. */
export function useFolderLimit(folder: string | null): string | null {
  const { stores, actions } = useApp();
  const stored = useToolAuthority();
  /* the running node's own answer, which can differ from what it was set up
     with: it may have been started elsewhere. Read again whenever the node
     goes or comes back, as it may have a new one then. */
  const status = stores.localServer.use.status();
  const homeDid = useHomeDid();
  const connection = useFleet(
    (fleet) =>
      fleetNodes(fleet).find((node) => isLocalNode(node, homeDid))?.runtimeConnection,
  );
  const named = folder !== null;
  useEffect(() => {
    if (named) void actions.refreshLocalServer();
  }, [actions, named, connection]);
  const { root, ceiling } =
    status?.effectiveToolCeiling &&
    (status.state === "running" || status.state === "external")
      ? { root: status.effectiveToolRoot, ceiling: status.effectiveToolCeiling }
      : stored;
  const asked =
    folder &&
    root &&
    ceilingFromInit(ceiling) !== "meta-only" &&
    !isWithin(folder, root)
      ? `${folder}\0${root}`
      : null;
  /* the names say outside, but the node goes by where the folders really are,
     and a link can lead inside. One that can't be followed keeps its name. */
  const [refused, setRefused] = useState<string | null>(null);
  useEffect(() => {
    if (!asked || !folder || !root) return;
    let current = true;
    const follow = (path: string) =>
      actions.validateLocalServerRoot(path).catch(() => path);
    void Promise.all([follow(folder), follow(root)]).then(([to, within]) => {
      if (current) setRefused(isWithin(to, within) ? null : asked);
    });
    return () => {
      current = false;
    };
  }, [actions, asked, folder, root]);
  return asked && refused === asked ? (root ?? null) : null;
}

export function useRecentFolders() {
  const { stores } = useApp();
  const folders = useStore(stores.chat, (state) => state.folders);
  return useMemo(() => recentFolders(folders), [folders]);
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

import { createStore, type StoreApi } from "zustand/vanilla";

import type {
  DesktopClientSnapshot,
  ManagedServerResetResult,
} from "@source-inc/gents-desktop-client";
import type { SavedRuntimeView } from "@source-inc/gents-desktop-client/generated/SavedRuntimeView";

import type { DesktopStartupPhase } from "../lib/loadingStatus";
import { createSelectors, type WithSelectors } from "./createSelectors";

export type NodeOperation = {
  intent: string;
  requestAgain: boolean;
  error: string | null;
};

export type ClientState = {
  nodeOperations: ReadonlyMap<string, NodeOperation>;
  snapshot: DesktopClientSnapshot | null;
  error: string | null;
  startupPhase: DesktopStartupPhase;
  starting: boolean;
  stopping: boolean;
  repairNotes: string[];
  repairPeers: SavedRuntimeView[];
  localNodeLost: boolean;
  startupDiagnosticsHint: string | null;
  home: {
    report: ManagedServerResetResult | null;
    busy: boolean;
    generation: number;
    fullReset: boolean;
  };
};

export type ClientStore = WithSelectors<StoreApi<ClientState>>;

export const clientRunning = (state: Pick<ClientState, "snapshot">) =>
  Boolean(state.snapshot?.client);

export const syncHealthOf = (state: Pick<ClientState, "snapshot">) =>
  state.snapshot?.client?.syncHealth ?? null;

export function createClientStore(
  startupPhase: DesktopStartupPhase = "loading-configuration",
) {
  const store = createSelectors(
    createStore<ClientState>(() => ({
      nodeOperations: new Map(),
      snapshot: null,
      error: null,
      startupPhase,
      starting: false,
      stopping: false,
      repairNotes: [],
      repairPeers: [],
      localNodeLost: false,
      startupDiagnosticsHint: null,
      home: { report: null, busy: false, generation: 0, fullReset: false },
    })),
  );
  store.subscribe(({ snapshot, nodeOperations }, prev) => {
    if (snapshot === prev.snapshot || !nodeOperations.size) return;
    const kept = new Map(nodeOperations);
    for (const [did, op] of nodeOperations) {
      if (op.error === null) continue;
      const matches = (row: { nodeDid: string }) => row.nodeDid === did;
      const before = prev.snapshot?.client;
      const after = snapshot?.client;
      const prior = before?.accessRequests?.find(matches);
      const request = after?.accessRequests?.find(matches);
      if (
        !request ||
        !prior ||
        request.requestId !== prior.requestId ||
        request.clientDid !== prior.clientDid ||
        request.state !== prior.state ||
        before?.deployments.find(matches)?.runtimeConnection !==
          after?.deployments.find(matches)?.runtimeConnection
      )
        kept.delete(did);
    }
    if (kept.size !== nodeOperations.size) store.setState({ nodeOperations: kept });
  });
  return store;
}

export const clientStatus = {
  setError(store: ClientStore, error: string | null) {
    if (store.getState().error !== error) store.setState({ error });
  },
  setStarting(store: ClientStore, starting: boolean) {
    if (store.getState().starting !== starting) store.setState({ starting });
  },
  setDiagnosticsHint(store: ClientStore, hint: string | null) {
    store.setState({ startupDiagnosticsHint: hint });
  },
};

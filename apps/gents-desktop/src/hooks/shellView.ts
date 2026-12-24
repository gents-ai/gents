import { createStore, type StoreApi } from "zustand/vanilla";

import type { OptimisticPendingTurn } from "@source-inc/gents-desktop-chat";
import type { SentTurn } from "./sentTurns";

import {
  projectSessionLoadingStatus,
  type SessionLoadState,
  type SessionLoadingStatus,
} from "../lib/loadingStatus";
import { equal, shareUnchanged } from "./fleetStore";
import {
  projectShell,
  projectionInputsOf,
  type ProjectionInputs,
  type ShellProjection,
  type ShellStores,
} from "./shellProjection";

export type ShellView = ShellProjection & {
  loadingStatus: SessionLoadingStatus | null;
  pendingTurn: OptimisticPendingTurn | null;
  /** the messages sent from here, kept after the transcript holds them */
  sentTurns: readonly SentTurn[];
  /** the composer's draft, by session or by the new-session screen's node
      and agent */
  draftKey: string;
};

export type ShellViewStore = StoreApi<ShellView>;

type ViewInputs = ProjectionInputs & {
  load: SessionLoadState;
  optimisticPendingTurn: OptimisticPendingTurn | null;
  sentTurns: readonly SentTurn[];
};

function inputsOf(stores: ShellStores): ViewInputs {
  const session = stores.session.getState();
  return {
    ...projectionInputsOf(stores),
    load: session.load,
    optimisticPendingTurn: stores.chat.getState().optimisticPendingTurn,
    sentTurns: stores.chat.getState().sentTurns,
  };
}

function sameInputs(a: ViewInputs, b: ViewInputs) {
  return (Object.keys(b) as (keyof ViewInputs)[]).every((key) =>
    key === "session" ? equal(a.session, b.session) : a[key] === b[key],
  );
}

function viewOf(inputs: ViewInputs): ShellView {
  const projection = projectShell(inputs);
  const { selection, session, optimisticPendingTurn: turn } = inputs;
  const loadingStatus = projectSessionLoadingStatus({
    selectedSessionId: selection.sessionId,
    selectedNodeDid: selection.nodeDid,
    session,
    sessionLoad: inputs.load,
    operationalState: projection.operationalState,
  });
  const rereadingShown =
    inputs.load.phase === "cached" &&
    inputs.load.sessionId === selection.sessionId &&
    inputs.load.nodeDid === selection.nodeDid &&
    session?.sessionId === selection.sessionId &&
    session.nodeDid === selection.nodeDid;
  return {
    ...projection,
    loadingStatus:
      loadingStatus && rereadingShown
        ? { ...loadingStatus, quiet: true }
        : loadingStatus,
    pendingTurn: !turn?.nodeDid || turn.nodeDid === selection.nodeDid ? turn : null,
    sentTurns: inputs.sentTurns.filter(
      (t) => !t.nodeDid || t.nodeDid === selection.nodeDid,
    ),
    draftKey: selection.sessionId
      ? sessionDraftKey(selection.nodeDid, selection.sessionId)
      : newSessionDraftKey(selection.nodeDid, projection.agentReadiness.agentDid),
  };
}

export const sessionDraftKey = (nodeDid: string | null, sessionId: string) =>
  JSON.stringify(["session", nodeDid, sessionId]);

export const newSessionDraftKey = (nodeDid: string | null, agentDid: string | null) =>
  JSON.stringify(["new", nodeDid, agentDid]);

export function createShellView(stores: ShellStores): ShellViewStore {
  let inputs = inputsOf(stores);
  const view = createStore<ShellView>(() => viewOf(inputs));
  const update = () => {
    const next = inputsOf(stores);
    if (sameInputs(inputs, next)) return;
    inputs = next;
    const prev = view.getState();
    const kept = shareUnchanged(prev, viewOf(next));
    if (kept !== prev) view.setState(kept, true);
  };
  stores.selection.subscribe(update);
  stores.session.subscribe(update);
  stores.fleet.subscribe(update);
  stores.client.subscribe(update);
  stores.chat.subscribe(update);
  return view;
}

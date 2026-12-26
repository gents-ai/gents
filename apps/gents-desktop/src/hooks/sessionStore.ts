import type { SetStateAction } from "react";
import { useStore } from "zustand";
import { useShallow } from "zustand/react/shallow";
import { createStore, type StoreApi } from "zustand/vanilla";

import {
  foldSessionGoalRead,
  sessionGoalReadOf,
  type DesktopSessionSnapshot,
  type HeldSessionGoal,
  type RenderedTimelineItem,
  type RenderedToolCallView,
  type SessionGoalRead,
  type SessionRowsView,
} from "@source-inc/gents-desktop-client";
import { selectionMatches, type SessionLoadState } from "../lib/loadingStatus";
import type { HeldRows } from "../ui/lib/transcriptRows";
import { reconcileInterrupt } from "./turnControl";
import { equal, listedSession, nodeOf, sessionKeyOf } from "./fleetStore";
import type { ShellStores } from "./shellProjection";

export type SessionFacts = {
  rowsRevision: number;
  toolsRevision: number;
  tools: readonly RenderedToolCallView[];
  /* each tool's message number, by its item key */
  toolMessages: ReadonlyMap<string, number>;
  userRequestIds: ReadonlySet<string>;
};

export type SessionState = {
  session: DesktopSessionSnapshot | null;
  facts: SessionFacts;
  load: SessionLoadState;
  /* the fold of the selected session's Goal reads (Lean
     `SessionObservation.fold`); only a read writes it */
  goal: HeldSessionGoal | null;
  /* the selection's newest rows, drawn apart from the session while its
     first read runs (Lean `ClientSessionLoad`, phase `preview`) */
  preview: SessionRowsView | null;
};

export type SessionStore = StoreApi<SessionState> & {
  history: ReturnType<typeof createSessionHistory>;
};

type HistoryStores = Pick<ShellStores, "client" | "fleet" | "session" | "selection">;

export function historyScope(
  stores: HistoryStores,
  nodeDid: string | null,
  sessionId: string | null,
) {
  const selected = stores.selection.getState();
  const { snapshot, stopping } = stores.client.getState();
  const clientDid = snapshot?.client?.clientDid;
  const { session, load, preview } = stores.session.getState();
  const fleet = stores.fleet.getState();
  const node = nodeOf(fleet, nodeDid);
  const summary = listedSession(fleet, nodeDid, sessionId);
  if (
    stopping ||
    !session ||
    preview ||
    !selectionMatches(selected.sessionId, selected.nodeDid, session) ||
    session.nodeDid !== nodeDid ||
    session.sessionId !== sessionId ||
    load.found === false ||
    node?.runtimeConnection === "refused" ||
    summary?.unreadableReason ||
    (summary && summary.nodeDid !== nodeDid)
  )
    return null;
  const listed = summary && sessionKeyOf(summary);
  const access = node?.operatorAccess;
  return {
    selectedNode: selected.nodeDid,
    clientDid,
    access,
    listed,
    shared:
      selected.nodeDid === nodeDid && clientDid && access && listed
        ? JSON.stringify([clientDid, listed])
        : null,
  };
}

/* History belongs to one continuous selection, not a screen or a recent read.
   Watch until withdrawal even while no transcript is mounted. */
export function createSessionHistory(owner: string | null = null) {
  const history = createStore(() => ({
    epoch: 0,
    owner,
    rows: null as HeldRows | null,
  }));
  let release: (() => void) | undefined;
  const clear = () => {
    release?.();
    release = undefined;
    history.setState(({ epoch }) => ({ epoch: epoch + 1, owner, rows: null }));
  };
  const follow = (
    stores: HistoryStores,
    nodeDid: string | null,
    sessionId: string | null,
    scope: string | null,
  ) => {
    const current = () => historyScope(stores, nodeDid, sessionId);
    const initial = current();
    const shared = history === stores.session.history;
    if (!initial || (shared && (!scope || initial.shared !== scope))) return false;
    if (release) return true;
    /* A private read may precede the first listing. Bind the requester at
       publication, not the next render: removal and regrant can precede it. */
    let observed = initial;
    const check = () => {
      const next = current();
      if (
        !next ||
        observed.selectedNode !== next.selectedNode ||
        (observed.clientDid && observed.clientDid !== next.clientDid) ||
        (observed.access !== undefined && observed.access !== next.access) ||
        (observed.listed && observed.listed !== next.listed)
      )
        clear();
      else observed = next;
    };
    const stop = [stores.client, stores.fleet, stores.session, stores.selection].map(
      (store) => store.subscribe(check),
    );
    if (!shared)
      stop.push(
        stores.session.history.subscribe((next, before) => {
          if (next.epoch !== before.epoch) clear();
        }),
      );
    release = () => stop.forEach((unsubscribe) => unsubscribe());
    return true;
  };
  return Object.assign(history, { clear, follow, following: () => !!release });
}

const NO_ITEMS: readonly RenderedTimelineItem[] = [];
const NO_TOOLS: readonly RenderedToolCallView[] = [];
const NO_REQUESTS: ReadonlySet<string> = new Set();
const NO_MESSAGES: ReadonlyMap<string, number> = new Map();
const NO_FACTS: SessionFacts = {
  rowsRevision: 0,
  toolsRevision: 0,
  tools: NO_TOOLS,
  toolMessages: NO_MESSAGES,
  userRequestIds: NO_REQUESTS,
};

export const IDLE_LOAD: SessionLoadState = {
  phase: "idle",
  sessionId: null,
  nodeDid: null,
  found: null,
  error: null,
  reread: false,
};

export function createSessionStore(session: DesktopSessionSnapshot | null = null) {
  const store = createStore<SessionState>(() => ({
    session: null,
    facts: NO_FACTS,
    load: IDLE_LOAD,
    goal: null,
    preview: null,
  }));
  const owned = Object.assign(store, { history: createSessionHistory() });
  if (session) {
    writeSession(owned, session);
    writeSessionGoalRead(owned, sessionGoalReadOf(session));
  }
  return owned;
}

export function heldFor<S extends { sessionId: string; nodeDid?: string | null }>(
  held: S | null,
  sessionId: string | null,
  nodeDid: string | null,
): S | null {
  return held?.sessionId === sessionId &&
    (!nodeDid || !held.nodeDid || held.nodeDid === nodeDid)
    ? held
    : null;
}

export function readSession(store: SessionStore): DesktopSessionSnapshot | null {
  return store.getState().session;
}

export function writeSession(
  store: SessionStore,
  next: SetStateAction<DesktopSessionSnapshot | null>,
) {
  store.setState((state) => {
    const incoming = typeof next === "function" ? next(state.session) : next;
    const session = incoming && reconcileInterrupt(state.session, incoming);
    if (session === state.session) return state;
    /* dropping the session (deselected, or a refused read) drops its Goal */
    const goal = session ? state.goal : null;
    return { ...state, session, facts: factsOf(state, session), goal };
  });
}

export function writeSessionRead(
  store: SessionStore,
  incoming: DesktopSessionSnapshot,
  read: SessionGoalRead,
) {
  store.setState((state) => {
    const session = reconcileInterrupt(state.session, incoming);
    return session === state.session
      ? state
      : {
          ...state,
          session,
          facts: factsOf(state, session),
          goal: foldSessionGoalRead(state.goal, read),
        };
  });
}

export function writeSessionRecent(
  store: SessionStore,
  incoming: DesktopSessionSnapshot,
  goal: HeldSessionGoal | null,
) {
  store.setState((state) => {
    const session = reconcileInterrupt(state.session, incoming);
    return session === state.session
      ? state
      : { ...state, session, facts: factsOf(state, session), goal };
  });
}

export function keepSelectedSession(
  store: SessionStore,
  sessionId: string | null,
  nodeDid: string | null,
) {
  writeSession(store, (held) => heldFor(held, sessionId, nodeDid));
}

/** Folds one Goal read of the selected session into what the store holds. */
export function writeSessionGoalRead(store: SessionStore, read: SessionGoalRead) {
  store.setState((state) => ({ goal: foldSessionGoalRead(state.goal, read) }));
}

/** Rows are drawn only in phase `preview`, so any other load drops them. */
export function writeSessionLoad(store: SessionStore, load: SessionLoadState) {
  const state = store.getState();
  const preview = load.phase === "preview" ? state.preview : null;
  if (equal(state.load, load) && preview === state.preview) return;
  store.setState({ load, preview });
}

export function writeSessionPreview(store: SessionStore, preview: SessionRowsView) {
  store.setState((state) => ({ preview, load: { ...state.load, phase: "preview" } }));
}

/** The selection moved: its drawn rows go, and their load is still read. */
export function dropSessionPreview(store: SessionStore) {
  const { load } = store.getState();
  writeSessionLoad(
    store,
    load.phase === "preview" ? { ...load, phase: "loading" } : load,
  );
}

function sameItems(
  before: readonly RenderedTimelineItem[],
  after: readonly RenderedTimelineItem[],
  counts: (item: RenderedTimelineItem) => boolean,
) {
  let i = 0;
  let j = 0;
  for (;;) {
    while (i < before.length && !counts(before[i]!)) i += 1;
    while (j < after.length && !counts(after[j]!)) j += 1;
    if (i === before.length || j === after.length)
      return i === before.length && j === after.length;
    if (before[i] !== after[j]) return false;
    i += 1;
    j += 1;
  }
}

const isRow = (item: RenderedTimelineItem) => item.kind !== "liveAssistant";
const isToolGroup = (item: RenderedTimelineItem) => item.kind === "toolGroup";

function factsOf(
  state: SessionState,
  next: DesktopSessionSnapshot | null,
): SessionFacts {
  const before = state.session?.timelineItems ?? NO_ITEMS;
  const after = next?.timelineItems ?? NO_ITEMS;
  const facts = state.facts;
  const rowsSame = sameItems(before, after, isRow);
  const toolsSame = rowsSame || sameItems(before, after, isToolGroup);
  if (rowsSame) return facts;
  const userRequestIds = new Set(
    after.flatMap((item) =>
      item.kind === "pendingUserTurn"
        ? [item.requestId]
        : item.kind === "userMessage" || item.kind === "automatedInput"
          ? [
              item.inputRequestId ??
                (item.kind === "userMessage" && item.ownsTurn ? item.requestId : null),
            ].filter((id): id is string => Boolean(id))
          : [],
    ),
  );
  return {
    rowsRevision: facts.rowsRevision + 1,
    toolsRevision: toolsSame ? facts.toolsRevision : facts.toolsRevision + 1,
    tools: toolsSame
      ? facts.tools
      : after.flatMap((item) => (item.kind === "toolGroup" ? item.tools : [])),
    toolMessages: toolsSame
      ? facts.toolMessages
      : new Map(
          after.flatMap((item) =>
            item.kind === "toolGroup" && item.messageSequence != null
              ? item.tools.map((tool) => [tool.itemKey, item.messageSequence!] as const)
              : [],
          ),
        ),
    userRequestIds,
  };
}

export function sessionHoldsRequest(state: SessionState, requestId: string): boolean {
  const session = state.session;
  if (!session) return false;
  return (
    session.latestRequestId === requestId ||
    session.pendingTurn?.requestId === requestId ||
    state.facts.userRequestIds.has(requestId) ||
    session.queuedTurns.some((turn) => turn.requestId === requestId) ||
    (session.pendingQueue ?? []).some((entry) => entry.requestId === requestId) ||
    session.foldedInputs.some((folded) => folded.requestId === requestId)
  );
}

export function holdsRequest(
  state: SessionState,
  sent: {
    sessionId: string;
    requestId: string;
    latestWhenSent: string | null;
    queued?: boolean;
  },
): boolean {
  const session = state.session;
  if (session?.sessionId !== sent.sessionId) return false;
  const latest = session.latestRequestId;
  return (
    sessionHoldsRequest(state, sent.requestId) ||
    (!sent.queued && latest !== null && latest !== sent.latestWhenSent)
  );
}

export type SessionHeader = Pick<
  DesktopSessionSnapshot,
  | "sessionId"
  | "nodeDid"
  | "agentDid"
  | "turnState"
  | "inferenceActivity"
  | "inferenceRefusedModel"
  | "latestRequestId"
  | "pendingTurn"
  | "queuedTurns"
  | "pendingQueue"
  | "foldedInputs"
>;

export function headerOf(session: DesktopSessionSnapshot | null): SessionHeader | null {
  if (!session) return null;
  return {
    sessionId: session.sessionId,
    nodeDid: session.nodeDid,
    agentDid: session.agentDid,
    turnState: session.turnState,
    inferenceActivity: session.inferenceActivity,
    inferenceRefusedModel: session.inferenceRefusedModel,
    latestRequestId: session.latestRequestId,
    pendingTurn: session.pendingTurn,
    queuedTurns: session.queuedTurns,
    pendingQueue: session.pendingQueue,
    foldedInputs: session.foldedInputs,
  };
}

export function useSessionValue<T>(
  store: SessionStore,
  select: (state: SessionState) => T,
): T {
  return useStore(store, select);
}

export function useSessionFields<T extends object | null>(
  store: SessionStore,
  select: (state: SessionState) => T,
): T {
  return useStore(store, useShallow(select));
}

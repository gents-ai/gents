import { createStore, type StoreApi } from "zustand/vanilla";

import {
  reconcileProjectedWorkflow,
  type ChatWorkflowState,
  type OptimisticPendingTurn,
} from "@source-inc/gents-desktop-chat";

import { turnKey, type SentTurn } from "./sentTurns";
import {
  forgetExpiredTurns,
  rememberSentTurn,
  retireObservedTurns,
  workflowOnSelect,
  type SentTurnRecall,
} from "./sentTurnRecall";
import { loadChatFolders, type ChatFolders } from "./chatFolders";
import { createSelectors, type WithSelectors } from "./createSelectors";
import { loadGoalDrafts, type GoalDraft } from "./goalDrafts";
import { loadChatDrafts, type ChatDraft } from "./chatDrafts";

import type { TurnIdentity } from "./turnControl";

export type ChatState = {
  stoppingTurns: readonly TurnIdentity[];
  localWorkflow: ChatWorkflowState;
  sending: boolean;
  submissionError: {
    nodeDid: string;
    sessionId: string | null;
    message: string;

    requestId?: string;
  } | null;
  optimisticPendingTurn: OptimisticPendingTurn | null;

  sentTurns: readonly SentTurn[];
  /** sent turns no read of their session has shown yet (`sentTurnRecall.ts`) */
  sentTurnRecall: SentTurnRecall;
  folders: ChatFolders;
  goalDrafts: GoalDraft[];
  goalDraftError: string | null;
  goalCommandsInFlight: ReadonlySet<string>;
  chatDrafts: ChatDraft[];
  chatDraftError: string | null;

  sendDeadlineTick: number;

  storingSend: string | null;

  transcriptDraws: TranscriptDraws | null;
};

export type TranscriptDraws = {
  nodeDid: string | null;
  sessionId: string;
  requestIds: readonly string[];
};

/* enough for a run of sends queued behind one turn */
const SENT_TURNS_KEPT = 16;

export type ChatStore = WithSelectors<StoreApi<ChatState>>;

export function createChatStore(initial: Partial<ChatState> = {}) {
  return createSelectors(
    createStore<ChatState>(() => ({
      localWorkflow: { kind: "ready" },
      stoppingTurns: [],
      sending: false,
      submissionError: null,
      optimisticPendingTurn: null,
      sentTurns: [],
      sentTurnRecall: [],
      folders: loadChatFolders(),
      ...loadGoalDrafts(),
      goalCommandsInFlight: new Set(),
      ...loadChatDrafts(),
      sendDeadlineTick: 0,
      storingSend: null,
      transcriptDraws: null,
      ...initial,
    })),
  );
}

function withSentTurn(sent: readonly SentTurn[], turn: SentTurn): readonly SentTurn[] {
  return sent.some(
    (held) =>
      held.nodeDid === turn.nodeDid &&
      held.requestId === turn.requestId &&
      held.sessionId === turn.sessionId,
  )
    ? sent
    : [...sent.slice(-(SENT_TURNS_KEPT - 1)), turn];
}

const READY: ChatWorkflowState = { kind: "ready" };

export function releaseOwnedSubmissionWorkflow(
  current: ChatWorkflowState,
  owned: ChatWorkflowState,
): ChatWorkflowState {
  return current === owned ? READY : current;
}

export const chat = {
  beginSubmission(store: ChatStore, owned: ChatWorkflowState) {
    store.setState({ localWorkflow: owned, sending: true });
  },
  endSubmission(store: ChatStore, owned: ChatWorkflowState) {
    store.setState((state) => ({
      localWorkflow: releaseOwnedSubmissionWorkflow(state.localWorkflow, owned),
      sending: false,
    }));
  },
  awaitObservation(
    store: ChatStore,
    request: { nodeDid: string; sessionId: string; requestId: string },
    now: number = Date.now(),
  ) {
    store.setState((state) => ({
      localWorkflow: { kind: "awaitingObservation", ...request },
      sentTurnRecall: rememberSentTurn(state.sentTurnRecall, {
        ...request,
        rememberedAt: now,
      }),
    }));
  },
  /** The selection moved to `sessionId`: a workflow for another session is
      dropped, and the session's own sent turn, if no read has shown it yet, is
      waited for again (Lean `SentTurnRecall.select`). */
  selectSession(
    store: ChatStore,
    nodeDid: string | null,
    sessionId: string,
    now: number = Date.now(),
  ) {
    store.setState((state) => {
      const recall = forgetExpiredTurns(state.sentTurnRecall, now);
      const localWorkflow = workflowOnSelect(
        recall,
        nodeDid,
        sessionId,
        state.localWorkflow,
      );
      return recall === state.sentTurnRecall && localWorkflow === state.localWorkflow
        ? state
        : { sentTurnRecall: recall, localWorkflow };
    });
  },
  /** A read of a session retires the sent turns it shows. */
  retireSentTurns(
    store: ChatStore,
    session: { nodeDid: string | null; sessionId: string },
    shows: (requestId: string) => boolean,
  ) {
    store.setState((state) => {
      const sentTurnRecall = retireObservedTurns(state.sentTurnRecall, session, shows);
      return sentTurnRecall === state.sentTurnRecall ? state : { sentTurnRecall };
    });
  },
  resetWorkflow(store: ChatStore) {
    if (store.getState().localWorkflow !== READY)
      store.setState({ localWorkflow: READY });
  },
  followProjection(store: ChatStore, projected: ChatWorkflowState) {
    store.setState((state) => {
      const next = reconcileProjectedWorkflow(state.localWorkflow, projected);
      return next === state.localWorkflow ? state : { localWorkflow: next };
    });
  },
  /** the turn a person sent, drawn until the transcript holds it; `queued`
      when it waits behind a turn already running */
  showPendingTurn(store: ChatStore, turn: OptimisticPendingTurn, queued = false) {
    store.setState((state) => ({
      optimisticPendingTurn: turn,
      sentTurns: withSentTurn(state.sentTurns, {
        ...(turn.nodeDid ? { nodeDid: turn.nodeDid } : {}),
        ...(turn.queuedBehind
          ? { queuedBehind: turn.queuedBehind, queuedBehindDoc: turn.queuedBehindDoc }
          : {}),
        sessionId: turn.sessionId,
        requestId: turn.requestId,
        queued,
      }),
    }));
  },

  tookSentTurn(store: ChatStore, key: string) {
    store.setState((state) =>
      state.sentTurns.some((turn) => !turn.taken && turnKey(turn.requestId) === key)
        ? {
            sentTurns: state.sentTurns.map((turn) =>
              turnKey(turn.requestId) === key ? { ...turn, taken: true } : turn,
            ),
          }
        : state,
    );
  },

  noteSentTurn(store: ChatStore, turn: SentTurn) {
    store.setState((state) => {
      const sentTurns = withSentTurn(state.sentTurns, turn);
      return sentTurns === state.sentTurns ? state : { sentTurns };
    });
  },
  endPendingTurn(store: ChatStore, requestId: string) {
    if (store.getState().optimisticPendingTurn?.requestId === requestId)
      store.setState({ optimisticPendingTurn: null });
  },
};

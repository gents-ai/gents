import { isTerminalTurnState } from "@source-inc/gents-desktop-client";
import type {
  DesktopApiAdapter,
  DesktopClientUpdatedListenerFactory,
} from "@source-inc/gents-desktop-client";

import { chat, createChatStore, type ChatState } from "./chatStore";
import { createClientLifecycle } from "./clientLifecycle";
import { clientStatus, createClientStore } from "./clientStore";
import { createFleetStore } from "./fleetStore";
import { createSelectionStore } from "./selectionStore";
import { reconcileSelection } from "./selectionReconcile";
import { noticeUnkeptChanges } from "./unkeptChangeNotices";
import { createSessionReads } from "./sessionReads";
import { createSessionStore, holdsRequest, sessionHoldsRequest } from "./sessionStore";
import {
  createSessionShownStore,
  keepsSeen,
  type SessionShownStore,
} from "./sessionShown";
import { createProviderStore, type ProviderStore } from "./providerStore";
import { createProviders } from "./providers";
import { createLocalServer } from "./localServer";
import { createLocalServerStore, type LocalServerStore } from "./localServerStore";
import {
  createProvenance,
  createProvenanceStore,
  type ProvenanceStore,
} from "./provenance";
import { createShellActions } from "./shellActions";
import type { SharingAdapter } from "./sharing";
import { sharingFor } from "./joinRequestSharing";
import { createDraftStore } from "./draftStore";
import type { ShellStores } from "./shellProjection";
import { createShellView, type ShellViewStore } from "./shellView";
import { observeMailboxAnswerRetirement } from "./mailboxAnswerRetirement";
import { observeLandedChatSends } from "./chatDelivery";
import {
  isChatDraftKey,
  loadChatDrafts,
  pruneChatDraftAttachments,
} from "./chatDrafts";
import { isGoalDraftKey, loadGoalDrafts } from "./goalDrafts";
import { indexedDbSendAttachments, type SendAttachmentStore } from "./sendAttachments";
import { keepSendDeadlineClock } from "./sendDeadlineClock";
import { seenMarks } from "../ui/app/sessionViews";
import { mailboxSeen } from "../ui/app/mailboxSeen";
import { seenMarkOf } from "../ui/lib/seen";
import { shownWithSession } from "../ui/lib/attention";
import { watchNotifications } from "../ui/lib/notify/watch";
import { settledAtNodeVia } from "./mailboxItemSettled";
import { listedSession, sessionKeyOf } from "./fleetStore";
import { type ReportFailure } from "./actionFailure";

export type DesktopBridge = {
  api: DesktopApiAdapter;
  listenToUpdates: DesktopClientUpdatedListenerFactory;
  supportsManagedServer?: boolean;
  reportFailure?: ReportFailure;
  sharing?: SharingAdapter;
};

export type DesktopAppParams = Omit<DesktopBridge, "listenToUpdates"> & {
  sendAttachments?: SendAttachmentStore;
};

export function createDesktopApp({
  api,
  supportsManagedServer = false,
  reportFailure,
  sharing: given,
  sendAttachments = indexedDbSendAttachments(),
}: DesktopAppParams) {
  const stores: ShellStores & {
    providers: ProviderStore;
    localServer: LocalServerStore;
    provenance: ProvenanceStore;
  } = {
    selection: createSelectionStore(),
    session: createSessionStore(),
    fleet: createFleetStore(),
    client: createClientStore(
      supportsManagedServer ? "checking-managed-server" : "loading-configuration",
    ),
    chat: createChatStore(),
    providers: createProviderStore(),
    localServer: createLocalServerStore(),
    provenance: createProvenanceStore(),
  };
  void pruneChatDraftAttachments(sendAttachments);
  const view = createShellView(stores);
  const project = () => view.getState();
  followTranscript(stores, view);
  recallSentTurns(stores);
  followSavedDrafts(stores);
  endHeldTurn(stores);
  const trackedRequestId = () => project().trackedRequestId;
  const reportAction: ReportFailure = (...failure) => reportFailure?.(...failure);
  const reads = createSessionReads({
    api,
    store: stores.selection,
    sessionStore: stores.session,
    trackedRequestId,
    setError: (error) => clientStatus.setError(stores.client, error),
  });
  const localServer = createLocalServer({
    api,
    store: stores.localServer,
    client: stores.client,
  });
  const lifecycle = createClientLifecycle({
    api,
    localServer,
    supportsManagedServer,
    stores,
    refreshSession: reads.refreshSession,
  });
  const actions = {
    ...createShellActions({
      api,
      stores,
      project,
      reads,
      client: lifecycle,
      reportFailure: reportAction,
      sendAttachments,
    }),
    ...createProviders({ api, store: stores.providers, client: stores.client }),
    ...localServer,
    ...createProvenance({ api, stores }),
  };
  stores.client.subscribe((state, prev) => {
    if (state.snapshot !== prev.snapshot)
      reads.forgetWithdrawnReads(state.snapshot?.client ?? null);
  });
  observeMailboxAnswerRetirement({ api, stores });
  keepSendDeadlineClock(stores.chat);
  observeLandedChatSends(stores);
  const drafts = createDraftStore();
  reconcileSelection(stores, actions.selectNode, drafts);
  noticeUnkeptChanges(stores.fleet);
  const sessionShown = createSessionShownStore();
  keepSeen(stores, sessionShown);
  watchNotifications({
    ...stores,
    sessionShown,
    settledAtNode: settledAtNodeVia(api, stores.client),
  });
  const sharing =
    given ??
    sharingFor(
      api,
      () => stores.client.getState().snapshot?.bootstrap.initNodeDid ?? null,
    );
  return {
    api,
    stores,
    view,
    drafts,
    project,
    trackedRequestId,
    lifecycle,
    actions,
    sharing,
    sessionShown,
  };
}

export type DesktopApp = ReturnType<typeof createDesktopApp>;

/* the open session is seen while the window shows it, so work that ends
   in front of the reader never reads as new; a session left selected
   behind another page (the list, on a narrow window) is not on screen.
   The mailbox items it shows are on screen with it, so they are opened
   too */
function keepSeen(stores: ShellStores, sessionShown: SessionShownStore) {
  seenMarks.start(new Date().toISOString());
  mailboxSeen.start(new Date().toISOString());
  const stamp = () => {
    const visible =
      typeof document === "undefined" || document.visibilityState !== "hidden";
    const { nodeDid, sessionId } = stores.selection.getState();
    const session = listedSession(stores.fleet.getState(), nodeDid, sessionId);
    if (!session || !keepsSeen(visible, sessionShown.getState().shown, true)) return;
    seenMarks.set(sessionKeyOf(session), seenMarkOf(session));
    mailboxSeen.open(shownWithSession(stores.fleet.getState(), session));
  };
  stores.selection.subscribe(stamp);
  stores.fleet.subscribe(stamp);
  sessionShown.subscribe(stamp);
  if (typeof document !== "undefined")
    document.addEventListener("visibilitychange", stamp);
  stamp();
}

function endHeldTurn(stores: ShellStores) {
  let sent: { requestId: string; latestWhenSent: string | null } | null = null;
  const end = () => {
    const turn = stores.chat.getState().optimisticPendingTurn;
    if (!turn) return;
    const state = stores.session.getState();
    if (turn.nodeDid && turn.nodeDid !== state.session?.nodeDid) return;
    if (sent?.requestId !== turn.requestId) {
      if (state.session?.sessionId !== turn.sessionId) return;
      const latest = state.session.latestRequestId;
      sent = { requestId: turn.requestId, latestWhenSent: latest };
    }
    const queued = stores.chat
      .getState()
      .sentTurns.some(
        (t) =>
          t.nodeDid === turn.nodeDid &&
          t.requestId === turn.requestId &&
          t.sessionId === turn.sessionId &&
          t.queued,
      );
    if (holdsRequest(state, { sessionId: turn.sessionId, ...sent, queued }))
      chat.endPendingTurn(stores.chat, turn.requestId);
  };
  stores.session.subscribe(({ session }) => {
    end();
    const node = session?.nodeDid ?? stores.selection.getState().nodeDid;
    if (!node || !session?.latestRequestId || !session.turnState) return;
    const stops = stores.chat.getState().stoppingTurns;
    if (!stops.length) return;
    const kept = stops.filter(
      (stop) =>
        stop.nodeDid !== node ||
        stop.sessionId !== session.sessionId ||
        (stop.requestId === session.latestRequestId &&
          (!stop.requestDocId ||
            !session.latestRequestDocId ||
            stop.requestDocId === session.latestRequestDocId) &&
          !isTerminalTurnState(session.turnState)),
    );
    if (kept.length !== stops.length) stores.chat.setState({ stoppingTurns: kept });
  });
  stores.chat.subscribe((state, prev) => {
    if (state.optimisticPendingTurn !== prev.optimisticPendingTurn) end();
  });
}

/** Saved messages and Goal changes are shared by every window: one sent or
    discarded in another is so here too, whatever is on screen. */
function followSavedDrafts({ chat }: ShellStores) {
  if (typeof window === "undefined") return;
  window.addEventListener("storage", ({ key }) => {
    if (key === null || isChatDraftKey(key)) chat.setState(loadChatDrafts());
    if (key === null || isGoalDraftKey(key)) chat.setState(loadGoalDrafts());
  });
}

/** A sent turn outlives a switch to another session: selecting its session
    again waits for it until a read of that session shows it
    (`sentTurnRecall.ts`, Lean `SentTurnRecall`). */
function recallSentTurns(stores: ShellStores) {
  stores.selection.subscribe((state, prev) => {
    if (
      state.sessionId !== null &&
      (state.sessionId !== prev.sessionId || state.nodeDid !== prev.nodeDid)
    )
      chat.selectSession(stores.chat, state.nodeDid, state.sessionId);
  });
  stores.session.subscribe((state, prev) => {
    const session = state.session;
    if (!session || (session === prev.session && state.facts === prev.facts)) return;
    if (stores.chat.getState().sentTurnRecall.length === 0) return;
    chat.retireSentTurns(stores.chat, session, (requestId) =>
      sessionHoldsRequest(state, requestId),
    );
  });
}

function followTranscript(stores: ShellStores, view: ShellViewStore) {
  view.subscribe((state, prev) => {
    const projected = state.shellProjection.workflow;
    if (projected !== prev.shellProjection.workflow)
      chat.followProjection(stores.chat, projected);
  });
  const ended = (state: ChatState) =>
    state.localWorkflow.kind === "submittingRequest" && !state.sending;
  stores.chat.subscribe((state, prev) => {
    if (ended(state) && !ended(prev)) chat.resetWorkflow(stores.chat);
  });
}

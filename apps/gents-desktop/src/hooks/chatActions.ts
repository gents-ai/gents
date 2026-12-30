import { splitSkillLines } from "@/ui/lib/skillLines";
import type {
  RequestAttachment,
  SessionSummary,
} from "@source-inc/gents-desktop-client";
import {
  selectedNodeReadinessDecision,
  steerRun,
  steerEdit,
  isTerminalTurnState,
  type ChatSendResult,
  type PendingMessageSteerRequest,
  type PendingQueueEditRequest,
  type DesktopApiAdapter,
  type DesktopInterruptRequestRequest,
  type DesktopSessionSnapshot,
  type GoalControlAction,
  type GoalControlResult,
  type SessionGoalNextAction,
  type SessionGoalState,
  type SessionGoalView,
  sessionGoalControl,
  type SessionGoalControl,
} from "@source-inc/gents-desktop-client";
import type { ChatWorkflowState } from "@source-inc/gents-desktop-chat";
import type { DesktopJobControlRequest } from "@source-inc/gents-desktop-client/generated/DesktopJobControlRequest";
import type { OperatorProcessControlRequest } from "@source-inc/gents-desktop-client/generated/OperatorProcessControlRequest";
import type { QueueDelivery } from "@source-inc/gents-desktop-client/generated/QueueDelivery";
import type { SessionForkResult } from "@source-inc/gents-desktop-client/generated/SessionForkResult";

import { sessionFolder, withFolder, writeChatFolders } from "./chatFolders";
import { chat } from "./chatStore";
import {
  steerAction,
  interruptRoute,
  sameTurn,
  type TurnIdentity,
} from "./turnControl";
import { nodeOrFirst, nodeOf } from "./fleetStore";
import {
  actionFailure,
  plainFailure,
  shownFailure,
  type ReportFailure,
} from "./actionFailure";
import { selection } from "./selectionStore";
import { heldFor, readSession, writeSession } from "./sessionStore";
import type { ShellProjection, ShellStores } from "./shellProjection";
import { ChatViewUpdateError, createChatDelivery } from "./chatDelivery";
import { chatDraftRequest, type ChatDraft } from "./chatDrafts";
import { drawnInTranscript } from "./chatDeliveryView";
import type { SendAttachmentStore } from "./sendAttachments";
import { createGoalDelivery } from "./goalDelivery";
import { goalDraftCommand, type GoalDraft } from "./goalDrafts";
import { GOAL_CHANGED, GOAL_NEXT_STEP, GOAL_NOT_CURRENT } from "./goalState";

type ChatActionParams = {
  api: DesktopApiAdapter;
  stores: ShellStores;
  project: () => ShellProjection;
  refreshSession: (
    nextSessionId: string | null,
  ) => Promise<DesktopSessionSnapshot | null>;
  refreshSnapshot: () => Promise<void>;
  reportFailure: ReportFailure;
  sendAttachments: SendAttachmentStore;
};

function queueEditFailure(
  after: DesktopSessionSnapshot | null,
  requestIds: string[],
  error: unknown,
  operation: "edit" | "steer" = "edit",
): Parameters<ReportFailure> {
  const doing = operation === "steer" ? "steer the message" : "change pending messages";
  if (!after || requestIds.length === 0) return plainFailure(doing, error);
  const waiting = new Set((after.pendingQueue ?? []).map((entry) => entry.requestId));
  const taken = new Set([
    ...after.foldedInputs.map((input) => input.requestId),
    ...(after.latestRequestId ? [after.latestRequestId] : []),
  ]);
  if (requestIds.every((id) => taken.has(id) && !waiting.has(id)))
    return requestIds.length > 1
      ? ["These messages already reached the agent"]
      : ["This message already reached the agent"];
  if (operation === "edit" && requestIds.every((id) => waiting.has(id)))
    return ["The queue changed before it was saved"];
  return plainFailure(doing, error);
}

/** Only an observed state establishes a Goal or its absence (Lean
 * `SessionObservation`). The runtime owner supplies each state's next action
 * and an unknown state's reason; this boundary acts only on those. */
function observedGoal(
  state: SessionGoalState | null,
  nodeDid: string,
  sessionId: string,
  accepts: readonly SessionGoalNextAction[],
): SessionGoalView {
  if (!state) throw new Error("Connect this client before changing a Goal.");
  if (!accepts.includes(state.next))
    throw new Error(
      state.kind === "unknown"
        ? state.reason
        : GOAL_NEXT_STEP[state.next as keyof typeof GOAL_NEXT_STEP],
    );
  if (state.kind !== "observed")
    throw new Error("The Goal state for this chat is not observed.");
  const observation = state.observation;
  if (observation.nodeDid !== nodeDid || observation.sessionId !== sessionId)
    throw new Error("The Goal observation belongs to another chat.");
  return observation;
}

const GOAL_CONTROL_DOING = {
  edit: "edit the Goal",
  pause: "pause the Goal",
  resume: "resume the Goal",
  stop: "remove the Goal",
} as const;
const LISTED_ATTEMPTS = 8;
const LISTED_INTERVAL_MS = 250;

export function createChatActions({
  api,
  stores,
  project,
  refreshSession,
  refreshSnapshot,
  reportFailure,
  sendAttachments,
}: ChatActionParams) {
  const store = stores.selection;
  let submissionInFlight = false;
  const goalDelivery = createGoalDelivery(api, stores);
  const chatDelivery = createChatDelivery(api, stores, sendAttachments);

  const selectedNode = () => nodeOf(stores.fleet.getState(), store.getState().nodeDid);
  const folderFor = (nodeDid: string | null | undefined, sessionId: string | null) =>
    sessionFolder(
      stores.chat.getState().folders,
      stores.fleet.getState(),
      stores.client.getState().snapshot?.bootstrap?.initNodeDid,
      nodeDid,
      sessionId,
    );

  function applyGoalResult(
    result: GoalControlResult,
    draft: GoalDraft,
    intent: number,
  ) {
    if (
      !selection.acceptsIntent(store, intent) ||
      store.getState().nodeDid !== draft.nodeDid ||
      (store.getState().sessionId !== draft.selectedSessionId &&
        store.getState().sessionId !== draft.sessionId) ||
      stores.client.getState().snapshot?.client?.clientDid !== draft.clientDid
    )
      return false;
    let request = null;
    try {
      request = goalDraftCommand(draft);
    } catch {}
    if (draft.selectedSessionId === null) {
      writeChatFolders(stores.chat, (folders) =>
        withFolder(folders, result.sessionId, request?.cwd ?? null),
      );
      selection.adoptSession(store, result.sessionId);
    }
    if (result.requestId) {
      if (request?.action.kind === "create")
        chat.showPendingTurn(
          stores.chat,
          {
            nodeDid: draft.nodeDid,
            sessionId: result.sessionId,
            requestId: result.requestId,
            content: request.action.objective,
            selectedSkillIds: [],
            lifecycleState: "pending",
            foldedIntoRequestId: null,
            origin: null,
            createdAt: new Date().toISOString(),
          },
          draft.queued,
        );
      chat.awaitObservation(stores.chat, {
        nodeDid: draft.nodeDid,
        sessionId: result.sessionId,
        requestId: result.requestId,
      });
    }
    return true;
  }

  async function applyChatResult(
    result: ChatSendResult,
    draft: ChatDraft,
    intent: number,
    acceptsView: () => boolean,
    submittedBehind?: TurnIdentity,
  ) {
    const showing = () =>
      acceptsView() &&
      selection.acceptsIntent(store, intent) &&
      store.getState().nodeDid === draft.nodeDid &&
      (store.getState().sessionId === draft.selectedSessionId ||
        store.getState().sessionId === draft.sessionId) &&
      stores.client.getState().snapshot?.client?.clientDid === draft.clientDid;
    if (!showing()) return false;
    let request = null;
    try {
      request = chatDraftRequest(draft);
    } catch {}
    const attachmentViews = request?.attachments ?? [];
    if (draft.selectedSessionId === null) {
      if (request)
        writeChatFolders(stores.chat, (folders) =>
          withFolder(folders, result.sessionId, request.cwd ?? null),
        );
      selection.adoptSession(store, result.sessionId);
    }
    const sent = splitSkillLines(request?.content ?? "");
    if (request)
      chat.showPendingTurn(
        stores.chat,
        {
          nodeDid: draft.nodeDid,
          ...(draft.queued && request.delivery !== "steer" && submittedBehind
            ? {
                queuedBehind: submittedBehind.requestId,
                queuedBehindDoc: submittedBehind.requestDocId,
              }
            : {}),
          sessionId: result.sessionId,
          requestId: result.requestId,
          /* as gents will store it: the opening /skill lines the composer
             added are skills, not text */
          content: sent.text,
          attachments: attachmentViews,
          selectedSkillIds: sent.skills,
          lifecycleState: "pending",
          foldedIntoRequestId: null,
          origin: null,

          createdAt: new Date(draft.composedAt ?? Date.now()).toISOString(),
        },
        draft.queued,
      );
    chat.awaitObservation(stores.chat, {
      nodeDid: draft.nodeDid,
      sessionId: result.sessionId,
      requestId: result.requestId,
    });
    return true;
  }

  async function sendMessage(
    content: string,
    agentDid?: string | null,
    attachments: RequestAttachment[] = [],
    followUp?: QueueDelivery,
    acceptsView: () => boolean = () => true,

    saved?: () => void,
  ): Promise<ChatSendResult | null> {
    if (submissionInFlight) return null;
    const node = nodeOrFirst(stores.fleet.getState(), store.getState().nodeDid);
    if (!node || (!content.trim() && !attachments.length)) return null;
    const { sessionId: selectedSessionId } = store.getState();
    const held = heldFor(readSession(stores.session), selectedSessionId, node.nodeDid);
    const submittedBehind = held?.latestRequestId
      ? {
          nodeDid: node.nodeDid,
          sessionId: held.sessionId,
          requestId: held.latestRequestId,
          requestDocId: held.latestRequestDocId ?? undefined,
        }
      : undefined;
    const callerDid = stores.client.getState().snapshot?.client?.clientDid;
    const cwd = folderFor(node.nodeDid, selectedSessionId);
    const intent = selection.captureIntent(store);
    let savedRequestId: string | undefined;
    const reportSendFailure = (message: string) => {
      stores.chat.setState({
        submissionError: {
          nodeDid: node.nodeDid,
          sessionId: selectedSessionId,
          message,
          requestId: savedRequestId,
        },
      });
      reportFailure(message);
    };
    stores.chat.setState({ submissionError: null });
    const projection = project();
    const status = projection.shellProjection.nonEmptyContentSendStatus;
    if (status.kind === "disabled") {
      reportSendFailure(status.hint);
      return null;
    }
    const admission =
      agentDid === undefined
        ? projection.agentReadiness
        : selectedNodeReadinessDecision(node, agentDid);
    if (admission.kind !== "ready") {
      reportSendFailure("The selected agent is unavailable");
      return null;
    }
    submissionInFlight = true;
    const ownedWorkflow: ChatWorkflowState = {
      kind: "submittingRequest",
      nodeDid: node.nodeDid,
      sessionId: selectedSessionId,
    };
    chat.beginSubmission(stores.chat, ownedWorkflow);
    try {
      if (!callerDid) throw new Error("Connect this client before sending a message.");
      const result = await chatDelivery.submit(
        {
          clientDid: callerDid,
          nodeDid: node.nodeDid,
          agentDid: admission.agentDid,
          sessionId: selectedSessionId,
          content,
          attachments,
          delivery: status.kind === "queue" ? (followUp ?? null) : null,
          cwd,
        },
        selectedSessionId,
        status.kind === "queue",
        (result, draft) =>
          applyChatResult(result, draft, intent, acceptsView, submittedBehind),
        (draft) => {
          savedRequestId = draft.requestId;
          if (drawnInTranscript(draft, draft.nodeDid, draft.sessionId))
            chat.noteSentTurn(stores.chat, {
              nodeDid: draft.nodeDid,
              sessionId: draft.sessionId,
              requestId: draft.requestId,
              queued: false,
            });
          saved?.();
        },
      );
      return result;
    } catch (error) {
      if (!acceptsView() || !selection.acceptsIntent(store, intent))
        return error instanceof ChatViewUpdateError ? error.result : null;
      chat.resetWorkflow(stores.chat);
      if (error instanceof ChatViewUpdateError) {
        reportFailure(error.message);
        return error.result;
      }
      reportSendFailure(actionFailure("send the message", error));
      return null;
    } finally {
      chat.endSubmission(stores.chat, ownedWorkflow);
      submissionInFlight = false;
    }
  }

  /** A goal starts with its objective as the session's next message. One
      already on the session is replaced, fenced on the revision observed. */
  async function setGoal(
    objective: string,
    agentDid?: string | null,
    acceptsView: () => boolean = () => true,
  ): Promise<GoalControlResult | null> {
    if (submissionInFlight) return null;
    const node = nodeOrFirst(stores.fleet.getState(), store.getState().nodeDid);
    if (!node || !objective.trim()) return null;
    const projection = project();
    const status = projection.shellProjection.nonEmptyContentSendStatus;
    if (status.kind === "disabled") {
      reportFailure(status.hint);
      return null;
    }
    const admission =
      agentDid === undefined
        ? projection.agentReadiness
        : selectedNodeReadinessDecision(node, agentDid);
    if (admission.kind !== "ready") {
      reportFailure("The selected agent is unavailable");
      return null;
    }

    submissionInFlight = true;
    const intentGeneration = selection.captureIntent(store);
    const { sessionId: selectedSessionId } = store.getState();
    const goalClientDid = stores.client.getState().snapshot?.client?.clientDid;
    const goalCwd = folderFor(node?.nodeDid, selectedSessionId);
    const ownedWorkflow: ChatWorkflowState = {
      kind: "submittingRequest",
      nodeDid: node.nodeDid,
      sessionId: selectedSessionId,
    };
    chat.beginSubmission(stores.chat, ownedWorkflow);
    try {
      if (!goalClientDid)
        throw new Error("Connect this client before changing a Goal.");
      const accepts = ["start_goal", "control_goal"] as const;
      const displayed = selectedSessionId
        ? displayedGoal(node.nodeDid, selectedSessionId, accepts)
        : null;
      const current = selectedSessionId
        ? node.runtimeConnection !== "connected"
          ? null
          : observedGoal(
              await api.fetchSessionGoal(node.nodeDid, selectedSessionId),
              node.nodeDid,
              selectedSessionId,
              accepts,
            )
        : null;
      const expected =
        displayed && current && selectedSessionId
          ? fenceOnDisplayed(displayed, current, selectedSessionId)
          : (displayed?.revision ?? null);
      const result = await goalDelivery.submit(
        {
          clientDid: goalClientDid,
          nodeDid: node.nodeDid,
          sessionId: selectedSessionId,
          sessionDocId: current?.sessionDocId ?? null,
          expected,
          agentDid: admission.agentDid,
          action: { kind: "create", objective, tokenBudget: null },
          cwd: goalCwd,
        },
        selectedSessionId,
        (result, draft) =>
          acceptsView() && applyGoalResult(result, draft, intentGeneration),
        status.kind === "queue",
      );
      return result;
    } catch (err) {
      if (!acceptsView() || !selection.acceptsIntent(store, intentGeneration))
        return null;
      chat.resetWorkflow(stores.chat);
      reportFailure(...plainFailure("set the Goal", err));
      return null;
    } finally {
      chat.endSubmission(stores.chat, ownedWorkflow);
      submissionInFlight = false;
    }
  }

  /* The Goal shown when the person acted: only a current view offers a Goal
     action, fenced on the revision it shows (Lean
     `SessionObservation.offered`). */
  function displayedGoal(
    nodeDid: string,
    sessionId: string,
    accepts: readonly SessionGoalNextAction[],
  ): SessionGoalControl {
    const held = stores.session.getState().goal;
    const control = sessionGoalControl(held, sessionId, nodeDid);
    if (!control) throw new Error(GOAL_NOT_CURRENT);
    if (!accepts.includes(control.next))
      throw new Error(
        held?.last?.kind === "unknown"
          ? held.last.reason
          : control.next === "await_publication"
            ? GOAL_NOT_CURRENT
            : GOAL_NEXT_STEP[control.next],
      );
    return control;
  }

  /* A Goal change applies only at the revision the person saw
     (`offered_control_applies_only_at_the_displayed_revision`); when the Goal
     changed since, it is refused here and the current state is read. */
  function fenceOnDisplayed(
    displayed: SessionGoalControl,
    current: SessionGoalView,
    sessionId: string,
  ) {
    const shown = displayed.revision;
    const now = current.goal?.revision ?? null;
    if (shown?.document === now?.document && shown?.composite === now?.composite)
      return shown;
    void Promise.resolve()
      .then(() => refreshSession(sessionId))
      .catch(() => {});
    throw new Error(GOAL_CHANGED);
  }

  async function controlGoal(
    sessionId: string,
    action: Exclude<GoalControlAction, { kind: "create" }>,
  ) {
    const nodeDid =
      heldFor(readSession(stores.session), sessionId, null)?.nodeDid ??
      store.getState().nodeDid;
    const intent = selection.captureIntent(store);
    const goalClientDid = stores.client.getState().snapshot?.client?.clientDid;
    const originalAction = { ...action };
    try {
      if (!nodeDid) throw new Error("no node holds this session");
      if (!goalClientDid)
        throw new Error("Connect this client before changing a Goal.");
      const displayed = displayedGoal(nodeDid, sessionId, ["control_goal"]);
      const current = observedGoal(
        await api.fetchSessionGoal(nodeDid, sessionId),
        nodeDid,
        sessionId,
        ["control_goal"],
      );
      const expected = fenceOnDisplayed(displayed, current, sessionId);
      if (!current.goal || !expected) throw new Error("this session has no Goal");
      await goalDelivery.submit(
        {
          clientDid: goalClientDid,
          nodeDid,
          sessionId,
          sessionDocId: current.sessionDocId,
          expected,
          agentDid: null,
          action: originalAction,
          cwd: null,
        },
        sessionId,
        (result, draft) => applyGoalResult(result, draft, intent),
      );
      if (
        selection.acceptsIntent(store, intent) &&
        store.getState().sessionId === sessionId
      )
        void Promise.resolve()
          .then(() => refreshSession(sessionId))
          .catch(() => {});
    } catch (err) {
      reportFailure(...plainFailure(GOAL_CONTROL_DOING[action.kind], err));
      throw shownFailure(err);
    }
  }

  async function retryMessage(requestId: string) {
    if (submissionInFlight) return;
    const node = selectedNode();
    if (!node) return;
    const status = project().retryShellProjection.nonEmptyContentSendStatus;
    if (status.kind !== "ready") {
      reportFailure(status.hint);
      return;
    }
    submissionInFlight = true;
    const intentGeneration = selection.captureIntent(store);
    const ownedWorkflow: ChatWorkflowState = {
      kind: "submittingRequest",
      nodeDid: node.nodeDid,
      sessionId: store.getState().sessionId,
    };
    chat.beginSubmission(stores.chat, ownedWorkflow);
    try {
      const result = await api.retryRequest(requestId, node.nodeDid);
      if (!selection.acceptsIntent(store, intentGeneration)) return;
      selection.settleSession(store, result.sessionId);
      chat.awaitObservation(stores.chat, {
        nodeDid: node.nodeDid,
        sessionId: result.sessionId,
        requestId: result.requestId,
      });
    } catch (err) {
      if (!selection.acceptsIntent(store, intentGeneration)) return;
      chat.resetWorkflow(stores.chat);
      reportFailure(...plainFailure("retry the message", err));
    } finally {
      chat.endSubmission(stores.chat, ownedWorkflow);
      submissionInFlight = false;
    }
  }

  // A receipt identifies a logical input. Resolve the physical queue fence
  // before sending, without implicitly including any unseen earlier messages.
  async function steerSentMessage(owner: TurnIdentity, requestId: string) {
    const { nodeDid, sessionId } = owner;
    const current = () => {
      const selected = store.getState();
      const session = readSession(stores.session);
      return selected.nodeDid === nodeDid &&
        selected.sessionId === sessionId &&
        session?.nodeDid === nodeDid &&
        session.sessionId === sessionId &&
        session.latestRequestId === owner.requestId &&
        session.turnState === "running" &&
        session.latestRequestOutcome?.cancelCause?.source !== "requestInterrupt" &&
        (!owner.requestDocId || owner.requestDocId === session.latestRequestDocId) &&
        !stores.chat.getState().stoppingTurns.some((s) => sameTurn(s, owner))
        ? session
        : null;
    };
    if (!current()) return;
    const intent = selection.captureIntent(store);
    let session: DesktopSessionSnapshot | null;
    try {
      session = await refreshSession(sessionId);
    } catch (error) {
      if (selection.acceptsIntent(store, intent) && current())
        reportFailure(...plainFailure("refresh the queue for Steer", error));
      return;
    }
    // Do not borrow a queue observed after navigation or a withdrawal/regrant.
    if (!session || !selection.acceptsIntent(store, intent) || session !== current())
      return;
    const queue = session.pendingQueue ?? [];
    const index = queue.findIndex((entry) => entry.requestId === requestId);
    const entry = queue[index];
    if (!entry) {
      if (session.queuedTurns.some((turn) => turn.requestId === requestId))
        reportFailure(
          "The queue hasn’t confirmed this message yet. It’s still queued.",
        );
      return;
    }
    if (
      queue.some((candidate, i) => i !== index && candidate.requestId === requestId) ||
      steerAction(true, true, true, entry.editable && !!steerRun(queue, index)) !==
        "deliver"
    ) {
      reportFailure(
        "The queue changed before Steer could run. Check the pending messages.",
      );
      return;
    }
    await steerPendingMessage({
      ...steerEdit(queue, entry),
      nodeDid,
      sessionId,
      expectedTurnDocId: session.latestRequestDocId ?? undefined,
    });
  }

  async function steerPendingMessage(request: PendingMessageSteerRequest) {
    const before = heldFor(
      readSession(stores.session),
      request.sessionId,
      request.nodeDid,
    );
    const queue = before?.pendingQueue ?? [];
    const at = queue.findIndex((entry) => entry.requestDocId === request.requestDocId);
    const requestIds = queue.slice(0, at + 1).map((entry) => entry.requestId);
    const showing = () =>
      store.getState().nodeDid === request.nodeDid &&
      store.getState().sessionId === request.sessionId;
    try {
      await api.steerPendingMessage(request);
      if (showing()) await refreshSession(request.sessionId);
    } catch (error) {
      const after = showing() ? await refreshSession(request.sessionId) : null;
      reportFailure(
        ...queueEditFailure(after, at < 0 ? [] : requestIds, error, "steer"),
      );
      throw shownFailure(error);
    }
  }

  async function editPendingQueue(request: PendingQueueEditRequest) {
    const selected = new Set(request.selectedRequestDocIds);
    const requestIdsIn = (session: DesktopSessionSnapshot | null) =>
      (session?.pendingQueue ?? [])
        .filter((entry) => selected.has(entry.requestDocId))
        .map((entry) => entry.requestId);
    const before = heldFor(
      readSession(stores.session),
      request.sessionId,
      request.nodeDid,
    );
    const showing = () =>
      store.getState().nodeDid === request.nodeDid &&
      store.getState().sessionId === request.sessionId;
    try {
      await api.editPendingQueue(request);
      if (showing()) await refreshSession(request.sessionId);
    } catch (error) {
      const after = showing() ? await refreshSession(request.sessionId) : null;
      reportFailure(...queueEditFailure(after, requestIdsIn(before), error));
      throw shownFailure(error);
    }
  }

  /** `nodeDid` names the node of a listed session; the open one is found */
  /* a write lands on the runtime's copy, and the app's own copy that the
     lists read catches up over the peer link a moment later */
  async function untilListed(
    nodeDid: string,
    sessionId: string,
    done: (session: SessionSummary) => boolean,
  ) {
    for (let attempt = 0; ; attempt++) {
      await refreshSnapshot();
      const listed = Object.values(stores.fleet.getState().sessions).find(
        (session) => session.nodeDid === nodeDid && session.sessionId === sessionId,
      );
      if (!listed || done(listed) || attempt >= LISTED_ATTEMPTS) return;
      await new Promise((resolve) => setTimeout(resolve, LISTED_INTERVAL_MS));
    }
  }

  async function renameSession(sessionId: string, title: string, nodeDid?: string) {
    const holder =
      nodeDid ??
      heldFor(readSession(stores.session), sessionId, null)?.nodeDid ??
      store.getState().nodeDid;
    try {
      if (!holder) throw new Error("no node holds this session");
      await api.renameSession({ nodeDid: holder, sessionId, title });
      await untilListed(holder, sessionId, (session) => session.title === title);
      if (store.getState().sessionId === sessionId) await refreshSession(sessionId);
    } catch (err) {
      reportFailure(...plainFailure("rename the session", err));
      throw shownFailure(err);
    }
  }

  async function setSessionArchived(session: SessionSummary, archived: boolean) {
    try {
      const receipt = await api.setSessionArchived({
        nodeDid: session.nodeDid,
        sessionId: session.sessionId,
        expectedRevision: session.archiveRevision,
        archived,
      });
      if (receipt.outcome === "conflict") {
        await refreshSnapshot();
        throw new Error("it changed elsewhere, try again");
      }
      await untilListed(
        session.nodeDid,
        session.sessionId,
        (listed) => (listed.archivedAt !== null) === archived,
      );
      return receipt;
    } catch (err) {
      reportFailure(
        ...plainFailure(
          archived ? "archive the session" : "unarchive the session",
          err,
        ),
      );
      throw shownFailure(err);
    }
  }

  async function forkBeforeMessage(
    sessionId: string,
    messageKey: string,
  ): Promise<SessionForkResult> {
    const nodeDid =
      heldFor(readSession(stores.session), sessionId, null)?.nodeDid ??
      store.getState().nodeDid;
    const clientDid = stores.client.getState().snapshot?.client?.clientDid;
    try {
      if (!nodeDid) throw new Error("no node holds this session");
      if (!clientDid) throw new Error("the desktop client is not running");
      const key =
        "gents.chat.editFork:" +
        JSON.stringify([clientDid, nodeDid, sessionId, messageKey]);
      const saved = localStorage.getItem(key);
      const childSessionId = saved ?? crypto.randomUUID();
      if (saved === null) localStorage.setItem(key, childSessionId);
      if (!childSessionId.trim() || localStorage.getItem(key) !== childSessionId)
        throw new Error("The branch destination could not be saved.");
      const result = await api.forkSessionBeforeMessage({
        nodeDid,
        sessionId,
        messageKey,
        clientDid,
        childSessionId,
      });
      if (result.nodeDid !== nodeDid || result.sessionId !== childSessionId)
        throw new Error("The branch reply does not match the saved destination.");
      const folder = folderFor(nodeDid, sessionId);
      if (
        folder !== null ||
        Object.prototype.hasOwnProperty.call(stores.chat.getState().folders, sessionId)
      )
        writeChatFolders(stores.chat, (folders) =>
          withFolder(folders, result.sessionId, folder),
        );
      await refreshSnapshot();
      if (localStorage.getItem(key) === childSessionId) localStorage.removeItem(key);
      return result;
    } catch (err) {
      reportFailure(...plainFailure("start a branch", err));
      throw shownFailure(err);
    }
  }

  async function interruptRequest(
    request: Omit<DesktopInterruptRequestRequest, "cause">,
  ) {
    try {
      const receipt = await api.interruptRequest({
        ...request,
        cause: "userCancelled",
      });
      if (
        receipt?.accepted === false ||
        (receipt?.requestId && receipt.requestId !== request.requestId)
      )
        throw new Error("The runtime did not acknowledge the selected request.");
      return receipt;
    } catch (err) {
      reportFailure(...plainFailure("stop", err));
      throw shownFailure(err);
    }
  }

  async function stopTurn(target: TurnIdentity) {
    const { nodeDid, sessionId, requestId } = target;
    const selected = store.getState();
    const session = stores.session.getState().session;
    const stops = stores.chat.getState().stoppingTurns;
    const { owner, button } = interruptRoute(
      project().shellProjection.workflow.kind,
      selected.nodeDid,
      session,
      stops,
    );
    if (
      selected.sessionId !== sessionId ||
      !owner ||
      !sameTurn(owner, target) ||
      button !== "available"
    )
      return;
    // Reserve before the RPC so a second event in the same render cannot dispatch again.
    stores.chat.setState({ stoppingTurns: [...stops, target] });
    try {
      const receipt = await interruptRequest({
        nodeDid,
        requestId,
        ...(target.requestDocId ? { requestDocId: target.requestDocId } : {}),
      });
      if (
        receipt?.accepted &&
        receipt.interruptedAt &&
        stores.chat.getState().stoppingTurns.includes(target)
      ) {
        writeSession(stores.session, (held) => {
          if (
            !held ||
            held.nodeDid !== nodeDid ||
            held.sessionId !== sessionId ||
            held.latestRequestId !== requestId ||
            isTerminalTurnState(held.turnState) ||
            (target.requestDocId && target.requestDocId !== held.latestRequestDocId)
          )
            return held;
          return {
            ...held,
            latestRequestOutcome: {
              failureReason: null,
              cancelCause: {
                source: "requestInterrupt",
                cause: "userCancelled",
                confidence: "direct",
                at: receipt.interruptedAt,
                evidence: [],
              },
            },
          };
        });
      }
    } catch (error) {
      stores.chat.setState(({ stoppingTurns }) => ({
        stoppingTurns: stoppingTurns.filter((s) => s !== target),
      }));
      throw error;
    }
  }

  function setChatFolder(folder: string | null) {
    const sessionId = store.getState().sessionId;
    writeChatFolders(stores.chat, (folders) => withFolder(folders, sessionId, folder));
  }

  return {
    sendMessage,

    tookSentTurn: (key: string) => chat.tookSentTurn(stores.chat, key),
    editPendingQueue,
    steerPendingMessage,
    steerSentMessage,
    retryMessage,
    renameSession,
    setGoal,
    controlGoal,
    setSessionArchived,
    forkBeforeMessage,
    async recoverGoalChange(
      commandId: string,
      resume = false,
      acceptsView: () => boolean = () => true,
    ) {
      const intent = selection.captureIntent(store);
      const result = await goalDelivery.recover(
        commandId,
        resume,
        (result, draft) => acceptsView() && applyGoalResult(result, draft, intent),
      );
      if (
        result &&
        acceptsView() &&
        selection.acceptsIntent(store, intent) &&
        store.getState().sessionId === result.sessionId &&
        store.getState().nodeDid === result.submissionReceipt?.nodeDid
      )
        void Promise.resolve()
          .then(() => refreshSession(result.sessionId))
          .catch(() => {});
      return result;
    },
    dismissGoalChange: goalDelivery.dismiss,
    /** Resend a failed message under its original identity. */
    async retryChatMessage(requestId: string, acceptsView: () => boolean = () => true) {
      const intent = selection.captureIntent(store);
      const result = await chatDelivery.retry(requestId, (result, draft) =>
        applyChatResult(result, draft, intent, acceptsView),
      );
      if (
        acceptsView() &&
        selection.acceptsIntent(store, intent) &&
        store.getState().sessionId === result.sessionId &&
        store.getState().nodeDid === result.nodeDid
      ) {
        stores.chat.setState((state) =>
          state.submissionError?.nodeDid === result.nodeDid &&
          (state.submissionError.sessionId === result.sessionId ||
            state.submissionError.sessionId === null)
            ? { submissionError: null }
            : {},
        );
        void Promise.resolve()
          .then(() => refreshSession(result.sessionId))
          .catch(() => {});
      }
      return result;
    },
    discardChatMessage: chatDelivery.discard,
    interruptRequest,
    stopTurn,
    backgroundTool: (request: Parameters<DesktopApiAdapter["backgroundTool"]>[0]) =>
      api.backgroundTool(request),
    controlJob: (request: DesktopJobControlRequest) => api.jobControl(request),
    listJobs: (request: Parameters<DesktopApiAdapter["listJobs"]>[0]) =>
      api.listJobs(request),
    getJobView: (request: Parameters<DesktopApiAdapter["getJobView"]>[0]) =>
      api.getJobView(request),
    controlProcess: (request: OperatorProcessControlRequest) =>
      api.processControl(request),
    setChatFolder,
  };
}

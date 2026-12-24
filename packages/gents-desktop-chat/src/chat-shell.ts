import type {
  SessionSummary,
  DeploymentOperationalState,
  DesktopSessionSnapshot,
  OperationalStatus,
  PendingTurnView,
  RequestLifecycleState,
  RenderedTimelineItem,
  RenderedToolCallView,
} from "@source-inc/gents-desktop-client";
import {
  isTerminalTurnState,
  projectClientOperationalStatus,
  projectRuntimeConnectionStatus,
} from "@source-inc/gents-desktop-client";

export type OptimisticPendingTurn = PendingTurnView & {
  nodeDid?: string;
  queuedBehind?: string;
  queuedBehindDoc?: string;
  sessionId: string;
  /** Last observed row when this input was submitted; null denotes an empty timeline. */
  afterItemKey?: string | null;
};

export type RequestProgressPresentation = {
  label: string;
  animated: boolean;
};

export function requestProgressPresentation(
  lifecycleState?: RequestLifecycleState | null,
): RequestProgressPresentation | null {
  if (!lifecycleState) return null;
  switch (lifecycleState) {
    case "workspaceBindingPending":
    case "pending":
      return { label: "Queued", animated: true };
    case "claimed":
      return { label: "Claimed", animated: true };
    case "processing":
      return { label: "Working", animated: true };
    case "waitingForBackend":
      return { label: "Waiting for provider", animated: true };
    case "resumingBackend":
      return { label: "Reconnecting to provider", animated: true };
    case "completed":
      return { label: "Completed", animated: false };
    case "failed":
      return { label: "Failed", animated: false };
    case "superseded":
      return { label: "Superseded", animated: false };
    case "dead":
      return { label: "Expired", animated: false };
    case "interrupted":
      return { label: "Stopped", animated: false };
  }
}

export type TurnState =
  | "waitingForClaim"
  | "running"
  | "completed"
  | "failed"
  | "superseded"
  | "interrupted";

export type ChatBlockedReason =
  | "clientOffline"
  | "nodeNotSelected"
  | "routeNotReady"
  | "runtimeNotConnected"
  | "agentUnavailable"
  | "composerEmpty"
  | "submittingRequest"
  | "waitingForRequestObservation"
  | "sessionMissingFromSnapshot"
  | "inconsistentTurnObservation"
  | "sessionNotOwned";

export type ChatWorkflowState =
  | { kind: "ready" }
  | { kind: "submittingRequest"; nodeDid: string; sessionId?: string | null }
  | {
      kind: "awaitingObservation";
      nodeDid: string;
      sessionId: string;
      requestId: string;
    }
  | {
      kind: "turnInProgress";
      nodeDid: string;
      sessionId: string;
      requestId?: string | null;
      turnState: TurnState;
    }
  | {
      kind: "blocked";
      reason: ChatBlockedReason;
      turnState?: TurnState | null;
    };

export type SendStatus =
  | { kind: "ready" }
  | { kind: "queue"; turnState: TurnState; hint: string }
  | { kind: "disabled"; reason: ChatBlockedReason; hint: string };

export type ChatActivityStatus = {
  kind: "working" | "waiting" | "syncing" | "blocked";
  label: string;
  detail: string;
  animated: boolean;
};

type ProjectionInput = {
  clientAvailable: boolean;
  selectedNodeDid: string | null;
  selectedSessionId: string | null;
  sending: boolean;
  session: Pick<
    DesktopSessionSnapshot,
    | "sessionId"
    | "nodeDid"
    | "turnState"
    | "inferenceActivity"
    | "latestRequestId"
    | "pendingTurn"
    | "queuedTurns"
    | "pendingQueue"
    | "foldedInputs"
  > | null;
  selectedSessionSummary: SessionSummary | null;
  localWorkflow: ChatWorkflowState;
  operationalState: DeploymentOperationalState | null;
};

export type ChatShellProjection = {
  workflow: ChatWorkflowState;
  nonEmptyContentSendStatus: SendStatus;
  activityStatus: ChatActivityStatus | null;
  turnState: TurnState | null;
  activeRequestId: string | null;
};

/**
 * Commit authoritative projection transitions back into the hook's local
 * workflow state; without retiring the tracked request id on a terminal
 * projection, the next snapshot refresh can pin the completed request again
 * and resurrect the interrupt control.
 */
export function reconcileProjectedWorkflow(
  localWorkflow: ChatWorkflowState,
  projectedWorkflow: ChatWorkflowState,
): ChatWorkflowState {
  if (
    (localWorkflow.kind === "awaitingObservation" ||
      localWorkflow.kind === "turnInProgress") &&
    projectedWorkflow.kind === "ready"
  ) {
    return projectedWorkflow;
  }

  if (
    localWorkflow.kind === "awaitingObservation" &&
    projectedWorkflow.kind === "turnInProgress" &&
    localWorkflow.nodeDid === projectedWorkflow.nodeDid &&
    localWorkflow.sessionId === projectedWorkflow.sessionId
  ) {
    return projectedWorkflow;
  }

  if (
    localWorkflow.kind === "turnInProgress" &&
    projectedWorkflow.kind === "turnInProgress" &&
    localWorkflow.nodeDid === projectedWorkflow.nodeDid &&
    localWorkflow.sessionId === projectedWorkflow.sessionId &&
    (localWorkflow.requestId !== projectedWorkflow.requestId ||
      localWorkflow.turnState !== projectedWorkflow.turnState)
  ) {
    return projectedWorkflow;
  }

  return localWorkflow;
}

function isTurnState(value?: string | null): value is TurnState {
  return (
    value === "waitingForClaim" ||
    value === "running" ||
    value === "completed" ||
    value === "failed" ||
    value === "superseded" ||
    value === "interrupted"
  );
}

function blocked(
  reason: ChatBlockedReason,
  turnState?: TurnState | null,
): ChatWorkflowState {
  return { kind: "blocked", reason, turnState };
}

function queueHint(turnState: TurnState) {
  return turnState === "waitingForClaim"
    ? "Queued behind the message waiting to start"
    : "Queued behind the running turn";
}

function hintFor(reason: ChatBlockedReason) {
  switch (reason) {
    case "clientOffline":
      return "Secure client is not running";
    case "nodeNotSelected":
      return "Select a node before sending";
    case "routeNotReady":
      return "Secure route to the node is not ready";
    case "runtimeNotConnected":
      return "The runtime connection is not ready";
    case "agentUnavailable":
      return "The selected agent is unavailable";
    case "composerEmpty":
      return "Type a message to send";
    case "submittingRequest":
      return "Still sending your last message. Try again in a moment.";
    case "waitingForRequestObservation":
      return "Your last message is still on its way. Try again in a moment.";
    case "sessionMissingFromSnapshot":
      return "This session is still loading. Try again in a moment.";
    case "inconsistentTurnObservation":
      return "Still syncing this session. Try again in a moment.";
    case "sessionNotOwned":
      return "Read-only";
  }
}

function chatActivity(status: OperationalStatus): ChatActivityStatus | null {
  if (status.kind === "ready") return null;
  return {
    kind: status.kind,
    label: status.label,
    detail: status.detail,
    animated: status.animated,
  };
}

export function inferenceActivityStatus(
  activity: string | null | undefined,
): ChatActivityStatus | null {
  switch (activity) {
    case "compacting":
      return {
        kind: "working",
        label: "Compacting context…",
        detail: "The agent is shortening its context before continuing.",
        animated: true,
      };
    case "awaiting_provider":
      return {
        kind: "waiting",
        label: "Waiting for provider…",
        detail: "The agent is waiting for the provider to respond.",
        animated: true,
      };
    case "working":
      return {
        kind: "working",
        label: "Agent is working…",
        detail: "The agent is processing the request.",
        animated: true,
      };
    case "waiting":
      return {
        kind: "waiting",
        label: "Waiting…",
        detail: "The agent is waiting for the provider or a tool.",
        animated: true,
      };
    case "retrying":
      return {
        kind: "waiting",
        label: "Retrying provider…",
        detail: "The agent is waiting to retry the provider.",
        animated: true,
      };
    case "credits_required":
      return {
        kind: "blocked",
        label: "Usage credits required",
        detail:
          "The provider won't serve this request's model until the account buys usage credits. To use another model, change the agent's model, then stop this request and send it again.",
        animated: false,
      };
    case "unavailable":
      return {
        kind: "blocked",
        label: "Activity unavailable",
        detail: "The runtime could not report this request’s activity.",
        animated: false,
      };
    default:
      return null;
  }
}

const LIVE_PREFIX = "live-assistant-";

export function liveRequestId(key: string) {
  return key.startsWith(LIVE_PREFIX) ? key.slice(LIVE_PREFIX.length) : null;
}

export const liveAssistantKey = (requestId: string) => LIVE_PREFIX + requestId;

export type ActivityOwner = Partial<
  Pick<
    DesktopSessionSnapshot,
    "latestRequestId" | "latestRequestDocId" | "turnState"
  >
>;

export function currentTool(
  tool: RenderedToolCallView,
  session: ActivityOwner,
) {
  const { latestRequestId: request, latestRequestDocId: doc } = session;
  return Boolean(
    request &&
    tool.statusKind === "running" &&
    !tool.cancelCause &&
    !tool.denial &&
    tool.awaitMode !== "background" &&
    !tool.requestTurn?.settled &&
    (tool.requestTurn?.requestId ?? tool.requestId) === request &&
    (!doc || !tool.requestTurn || tool.requestTurn.requestDocId === doc),
  );
}

export function lastActivity(
  items: readonly RenderedTimelineItem[],
  owner?: ActivityOwner | null,
) {
  let pending: RenderedTimelineItem | undefined;
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]!;
    if (
      item.kind === "turnTarget" ||
      item.kind === "requestContextReductionSummary" ||
      item.kind === "sessionCompaction"
    )
      continue;
    if (
      item.kind === "pendingUserTurn" &&
      owner?.turnState === "running" &&
      owner.latestRequestId &&
      item.requestId !== owner.latestRequestId
    ) {
      pending ??= item;
      continue;
    }
    if (!pending || !owner) return item;
    if (
      item.kind === "toolGroup" &&
      item.tools.some((tool) => currentTool(tool, owner))
    )
      return item;
    if (
      item.kind === "liveAssistant" &&
      liveRequestId(item.itemKey) === owner.latestRequestId
    )
      return item;
    return pending;
  }
  return pending;
}

export function turnActivityStatus(
  turnState: string | null | undefined,
  inferenceActivity: string | null | undefined,
): ChatActivityStatus {
  if (turnState !== "waitingForClaim") {
    const inference = inferenceActivityStatus(inferenceActivity);
    if (inference) return inference;
  }
  return turnState === "waitingForClaim"
    ? {
        kind: "waiting",
        label: "Waiting for the node…",
        detail:
          "The node has not started this request yet. Messages you send now wait behind it.",
        animated: true,
      }
    : {
        kind: "working",
        label: "Agent is working…",
        detail: "Messages you send now wait until this turn finishes.",
        animated: true,
      };
}

function activityStatusFor(
  sendStatus: SendStatus,
  admissionStatus: OperationalStatus | null,
  inferenceActivity: string | null | undefined,
): ChatActivityStatus | null {
  if (sendStatus.kind === "ready") return null;
  if (sendStatus.kind === "queue") {
    return turnActivityStatus(sendStatus.turnState, inferenceActivity);
  }

  switch (sendStatus.reason) {
    case "composerEmpty":
    case "sessionNotOwned":
      return null;
    case "clientOffline":
    case "nodeNotSelected":
    case "routeNotReady":
    case "runtimeNotConnected":
    case "agentUnavailable":
      return admissionStatus ? chatActivity(admissionStatus) : null;
    case "submittingRequest":
      return {
        kind: "syncing",
        label: "Sending message…",
        detail: "Creating the request in the secure conversation.",
        animated: true,
      };
    case "waitingForRequestObservation":
      /* the same words as the step before: to the person both are the send
         still going out, and a label that changes every half second reads
         as noise; the detail still tells the two apart */
      return {
        kind: "syncing",
        label: "Sending message…",
        detail:
          "Your request was created; waiting for it to appear in the shared conversation.",
        animated: true,
      };
    case "sessionMissingFromSnapshot":
      return {
        kind: "syncing",
        label: "Loading session…",
        detail:
          "Reading local session state before another message can be sent.",
        animated: true,
      };
    case "inconsistentTurnObservation":
      return {
        kind: "syncing",
        label: "Syncing turn status…",
        detail: "Waiting for the node to report this turn's status.",
        animated: true,
      };
  }
}

export function projectChatShell(input: ProjectionInput): ChatShellProjection {
  const clientStatus = projectClientOperationalStatus(
    input.clientAvailable,
    Boolean(input.selectedNodeDid),
  );
  const deploymentStatus = input.selectedNodeDid
    ? (input.operationalState?.admissionBlocker ??
      (input.operationalState ? null : projectRuntimeConnectionStatus(null)))
    : null;
  const admissionStatus = clientStatus ?? deploymentStatus;
  const rawObservedTurnState =
    input.session?.turnState ?? input.selectedSessionSummary?.turnState ?? null;
  const observedTurnState: TurnState | null = isTurnState(rawObservedTurnState)
    ? rawObservedTurnState
    : null;

  /* the queue the tray edits can hold a sent request that queuedTurns does
     not list; a request seen in neither stays awaited until the snapshot
     names it, which a replaced or removed request never is */
  const queuedRequestIds = new Set([
    ...(input.session?.queuedTurns ?? []).map((turn) => turn.requestId),
    ...(input.session?.pendingQueue ?? []).map((entry) => entry.requestId),
  ]);
  const foldedRequestIds = new Set(
    (input.session?.foldedInputs ?? []).map((folded) => folded.requestId),
  );
  const trackedRequestId =
    input.localWorkflow.kind === "awaitingObservation" &&
    input.localWorkflow.nodeDid === input.selectedNodeDid &&
    (input.selectedSessionId === input.localWorkflow.sessionId ||
      input.session?.sessionId === input.localWorkflow.sessionId) &&
    !(
      input.localWorkflow.kind === "awaitingObservation" &&
      (queuedRequestIds.has(input.localWorkflow.requestId) ||
        foldedRequestIds.has(input.localWorkflow.requestId))
    )
      ? (input.localWorkflow.requestId ?? null)
      : null;

  const observedLatestRequestId =
    input.session?.latestRequestId ??
    input.selectedSessionSummary?.latestRequestId ??
    null;
  const pendingRequestId = input.session?.pendingTurn?.requestId ?? null;
  const activeRequestId =
    trackedRequestId ?? pendingRequestId ?? observedLatestRequestId;

  let workflow: ChatWorkflowState = input.localWorkflow;

  if (input.localWorkflow.kind === "awaitingObservation") {
    const selectedMatches =
      input.localWorkflow.nodeDid === input.selectedNodeDid &&
      (input.selectedSessionId === input.localWorkflow.sessionId ||
        (input.session?.sessionId === input.localWorkflow.sessionId &&
          input.session.nodeDid === input.localWorkflow.nodeDid));
    const observedAsQueued =
      queuedRequestIds.has(input.localWorkflow.requestId) ||
      foldedRequestIds.has(input.localWorkflow.requestId);
    const requestObserved =
      observedLatestRequestId === input.localWorkflow.requestId ||
      pendingRequestId === input.localWorkflow.requestId ||
      observedAsQueued;

    if (selectedMatches) {
      if (!requestObserved) {
        workflow = input.localWorkflow;
      } else if (observedTurnState && !isTerminalTurnState(observedTurnState)) {
        workflow = {
          kind: "turnInProgress",
          nodeDid: input.localWorkflow.nodeDid,
          sessionId: input.localWorkflow.sessionId,
          requestId: observedAsQueued
            ? activeRequestId
            : input.localWorkflow.requestId,
          turnState: observedTurnState,
        };
      } else if (observedTurnState && isTerminalTurnState(observedTurnState)) {
        workflow = { kind: "ready" };
      } else {
        workflow = blocked("inconsistentTurnObservation");
      }
    } else {
      workflow = { kind: "ready" };
    }
  } else if (input.localWorkflow.kind === "turnInProgress") {
    const selectedMatches =
      input.localWorkflow.nodeDid === input.selectedNodeDid &&
      (input.selectedSessionId === input.localWorkflow.sessionId ||
        (input.session?.sessionId === input.localWorkflow.sessionId &&
          input.session.nodeDid === input.localWorkflow.nodeDid));

    if (!selectedMatches) {
      workflow = { kind: "ready" };
    } else if (observedTurnState) {
      workflow = isTerminalTurnState(observedTurnState)
        ? { kind: "ready" }
        : {
            kind: "turnInProgress",
            nodeDid: input.localWorkflow.nodeDid,
            sessionId: input.localWorkflow.sessionId,
            requestId: activeRequestId,
            turnState: observedTurnState,
          };
    } else if (activeRequestId) {
      workflow = blocked("inconsistentTurnObservation");
    }
  } else if (input.localWorkflow.kind !== "submittingRequest") {
    if (!input.clientAvailable) {
      workflow = blocked("clientOffline");
    } else if (!input.selectedNodeDid) {
      workflow = blocked("nodeNotSelected");
    } else if (input.selectedSessionId) {
      if (!input.session && !input.selectedSessionSummary) {
        workflow = blocked("sessionMissingFromSnapshot");
      } else if (observedTurnState && !isTerminalTurnState(observedTurnState)) {
        workflow = {
          kind: "turnInProgress",
          nodeDid: input.selectedNodeDid,
          sessionId: input.selectedSessionId,
          requestId: activeRequestId,
          turnState: observedTurnState,
        };
      } else if (!observedTurnState && activeRequestId) {
        workflow = blocked("inconsistentTurnObservation");
      } else {
        workflow = { kind: "ready" };
      }
    } else {
      workflow = { kind: "ready" };
    }
  }

  function sendStatusFor(): SendStatus {
    if (admissionStatus) {
      const reason: ChatBlockedReason =
        admissionStatus.layer === "client"
          ? "clientOffline"
          : admissionStatus.layer === "selection"
            ? "nodeNotSelected"
            : admissionStatus === input.operationalState?.connection
              ? "runtimeNotConnected"
              : admissionStatus.layer === "route"
                ? "routeNotReady"
                : "agentUnavailable";
      return {
        kind: "disabled",
        reason,
        hint: admissionStatus.detail,
      };
    }
    const unsendable = input.selectedSessionSummary?.unsendableReason;
    if (unsendable) {
      return {
        kind: "disabled",
        reason: "sessionNotOwned",
        hint: unsendable,
      };
    }
    if (input.sending || input.localWorkflow.kind === "submittingRequest") {
      return {
        kind: "disabled",
        reason: "submittingRequest",
        hint: hintFor("submittingRequest"),
      };
    }
    if (
      workflow.kind === "awaitingObservation" &&
      activeRequestId === workflow.requestId &&
      pendingRequestId !== workflow.requestId &&
      observedLatestRequestId !== workflow.requestId
    ) {
      return {
        kind: "disabled",
        reason: "waitingForRequestObservation",
        hint: hintFor("waitingForRequestObservation"),
      };
    }
    if (workflow.kind === "blocked") {
      return {
        kind: "disabled",
        reason: workflow.reason,
        hint: hintFor(workflow.reason),
      };
    }
    if (
      workflow.kind === "turnInProgress" &&
      !isTerminalTurnState(workflow.turnState)
    ) {
      return {
        kind: "queue",
        turnState: workflow.turnState,
        hint: queueHint(workflow.turnState),
      };
    }
    return { kind: "ready" };
  }

  const nonEmptyContentSendStatus = sendStatusFor();

  return {
    workflow,
    nonEmptyContentSendStatus,
    activityStatus: activityStatusFor(
      nonEmptyContentSendStatus,
      admissionStatus,
      input.session?.inferenceActivity,
    ),
    turnState: observedTurnState,
    activeRequestId,
  };
}

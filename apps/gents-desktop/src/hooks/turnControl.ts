import type { ChatWorkflowState } from "@source-inc/gents-desktop-chat";
import {
  isTerminalTurnState,
  type DesktopSessionSnapshot,
} from "@source-inc/gents-desktop-client";

export type TurnIdentity = {
  nodeDid: string;
  sessionId: string;
  requestId: string;
  requestDocId?: string;
};

export function sameTurn(a: TurnIdentity, b: TurnIdentity) {
  return (
    a.nodeDid === b.nodeDid &&
    a.sessionId === b.sessionId &&
    a.requestId === b.requestId &&
    (!a.requestDocId || !b.requestDocId || a.requestDocId === b.requestDocId)
  );
}

export function interruptControl(
  phase: ChatWorkflowState["kind"],
  turn: string | null,
  requested: boolean,
  observed: boolean,
) {
  if (phase === "blocked" || phase === "ready" || !turn || isTerminalTurnState(turn))
    return "hidden";
  return requested || observed ? "stopping" : "available";
}

export function composerAction(
  button: ReturnType<typeof interruptControl>,
  running: boolean,
  draft: boolean,
  preferSteer: boolean,
) {
  if (button === "hidden") return "send";
  if (button === "stopping") return draft ? "queue" : "stopping";
  if (!draft) return "stop";
  return running && preferSteer ? "steer" : "queue";
}

export function acceptsPress(
  pressed: ReturnType<typeof composerAction>,
  current: ReturnType<typeof composerAction>,
  sameOwner: boolean,
  repeated: boolean,
) {
  return sameOwner && !repeated && pressed === current;
}

export function interruptRoute(
  phase: ChatWorkflowState["kind"],
  nodeDid: string | null,
  session: Pick<
    DesktopSessionSnapshot,
    | "nodeDid"
    | "sessionId"
    | "latestRequestId"
    | "latestRequestDocId"
    | "turnState"
    | "latestRequestOutcome"
  > | null,
  stops: readonly TurnIdentity[],
) {
  if (
    !nodeDid ||
    !session?.latestRequestId ||
    (session.nodeDid && session.nodeDid !== nodeDid)
  )
    return { owner: null, button: "hidden" } as const;
  const owner = {
    nodeDid,
    sessionId: session.sessionId,
    requestId: session.latestRequestId,
    ...(session.latestRequestDocId ? { requestDocId: session.latestRequestDocId } : {}),
  };
  const button = interruptControl(
    phase,
    session.turnState,
    stops.some((stop) => sameTurn(stop, owner)),
    session.latestRequestOutcome?.cancelCause?.source === "requestInterrupt",
  );
  return { owner: button === "hidden" ? null : owner, button } as const;
}

type Snapshot = DesktopSessionSnapshot;

export function preserveFeedback(
  sameOwner: boolean,
  settled: boolean,
  observed: boolean,
  incomingTerminal: boolean,
  incomingObserved: boolean,
) {
  return sameOwner && !incomingTerminal && (settled || (observed && !incomingObserved));
}

export function reconcileInterrupt(held: Snapshot | null, next: Snapshot): Snapshot {
  if (!held || !held.nodeDid || !held.latestRequestId) return next;
  const settled = isTerminalTurnState(held.turnState);
  if (
    !preserveFeedback(
      held.nodeDid === next.nodeDid &&
        held.sessionId === next.sessionId &&
        held.latestRequestId === next.latestRequestId &&
        (!held.latestRequestDocId ||
          !next.latestRequestDocId ||
          held.latestRequestDocId === next.latestRequestDocId),
      settled,
      held.latestRequestOutcome?.cancelCause?.source === "requestInterrupt",
      isTerminalTurnState(next.turnState),
      next.latestRequestOutcome?.cancelCause?.source === "requestInterrupt",
    )
  )
    return next;

  // Keep the settled transcript and accept independently read queue changes.
  if (!settled) return { ...next, latestRequestOutcome: held.latestRequestOutcome };
  if (
    next.projectionRevision &&
    held.projectionRevision &&
    next.projectionRevision.storeVersion < held.projectionRevision.storeVersion
  )
    return held;
  return {
    ...held,
    projectionRevision: next.projectionRevision ?? held.projectionRevision,
    queuedTurns: next.queuedTurns,
    pendingQueue: next.pendingQueue,
  };
}

export function staleTip(
  comparable: boolean,
  older: boolean,
  terminalAdvance: boolean,
) {
  return comparable && older && !terminalAdvance;
}

export function refreshSoon(
  turnChanged: boolean,
  advanced: boolean,
  textChanged: boolean,
) {
  return turnChanged || (advanced && !textChanged);
}

export function steerAction(
  running: boolean,
  localQueue: boolean,
  listed: boolean,
  compatible: boolean,
) {
  if (!running) return "hidden";
  if (listed) return compatible ? "deliver" : "hidden";
  return localQueue ? "resolve" : "hidden";
}

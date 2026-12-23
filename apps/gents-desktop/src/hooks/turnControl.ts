import type { ChatWorkflowState } from "@source-inc/gents-desktop-chat";
import {
  isTerminalTurnState,
  type DesktopSessionSnapshot,
} from "@source-inc/gents-desktop-client";

export type TurnIdentity = {
  nodeDid: string;
  sessionId: string;
  requestId: string;
};

export function sameTurn(a: TurnIdentity, b: TurnIdentity) {
  return (
    a.nodeDid === b.nodeDid &&
    a.sessionId === b.sessionId &&
    a.requestId === b.requestId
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

export function interruptRoute(
  phase: ChatWorkflowState["kind"],
  nodeDid: string | null,
  session: Pick<
    DesktopSessionSnapshot,
    "nodeDid" | "sessionId" | "latestRequestId" | "turnState" | "latestRequestOutcome"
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
  interrupted: boolean,
  observed: boolean,
  incomingTerminal: boolean,
  incomingObserved: boolean,
) {
  return (
    sameOwner && !incomingTerminal && (interrupted || (observed && !incomingObserved))
  );
}

export function reconcileInterrupt(held: Snapshot | null, next: Snapshot): Snapshot {
  if (!held || !held.nodeDid || !held.latestRequestId) return next;
  const interrupted = held.turnState === "interrupted";
  if (
    !preserveFeedback(
      held.nodeDid === next.nodeDid &&
        held.sessionId === next.sessionId &&
        held.latestRequestId === next.latestRequestId,
      interrupted,
      held.latestRequestOutcome?.cancelCause?.source === "requestInterrupt",
      isTerminalTurnState(next.turnState),
      next.latestRequestOutcome?.cancelCause?.source === "requestInterrupt",
    )
  )
    return next;

  // Accept new queue and transcript evidence even when the turn regresses.
  if (!interrupted) return { ...next, latestRequestOutcome: held.latestRequestOutcome };
  return {
    ...next,
    turnState: held.turnState,
    latestRequestOutcome: held.latestRequestOutcome,
    retryEligibility: held.retryEligibility,
    inferenceActivity: null,
    liveCursor: null,
    timelineItems: next.timelineItems.filter((item) => item.kind !== "liveAssistant"),
  };
}

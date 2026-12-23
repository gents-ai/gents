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

import type { ChatWorkflowState } from "@source-inc/gents-desktop-chat";
import {
  isTerminalTurnState,
  type RenderedTimelineItem,
} from "@source-inc/gents-desktop-client";

export function acceptsEscape(
  handled: boolean,
  composing: boolean,
  modified: boolean,
  repeated: boolean,
) {
  return !(handled || composing || modified || repeated);
}

export function stopPending(
  inFlight: boolean,
  hasTarget: boolean,
  requestedHere: boolean,
  observedHere: boolean,
) {
  return inFlight && hasTarget && (requestedHere || observedHere);
}

export function showStop(active: boolean, submitting: boolean, running: boolean) {
  return active || (submitting && running);
}

export function interruptVisible(
  kind: ChatWorkflowState["kind"],
  turn: string | null,
): boolean {
  return showStop(
    kind === "awaitingObservation" || kind === "turnInProgress",
    kind === "submittingRequest",
    turn === "running",
  );
}

export function interruptTarget({
  trackedRequestId,
  latestRequestId,
  turnState,
}: {
  trackedRequestId: string | null;
  latestRequestId: string | null;
  turnState: string | null;
}): string | null {
  if (latestRequestId && turnState && !isTerminalTurnState(turnState))
    return latestRequestId;
  return trackedRequestId;
}

export function activityStatus(
  items: readonly RenderedTimelineItem[],
  stopping: boolean,
): string | null {
  if (stopping) return "Stopping…";
  const last = items[items.length - 1];
  if (last?.kind === "toolGroup") {
    if (last.tools.some((tool) => tool.statusKind === "running")) return null;
    return "Reviewing results";
  }
  if (last?.kind === "liveAssistant" && last.content?.trim()) return "Writing";
  return "Thinking";
}

/** An accepted interrupt can precede the terminal observation. */
export function isStopping({
  inFlight,
  requestId,
  latestRequestId,
  interruptObserved,
  requestedStop,
}: {
  inFlight: boolean;
  requestId: string | null;
  latestRequestId: string | null;
  interruptObserved: boolean;
  requestedStop: string | null;
}): boolean {
  return stopPending(
    inFlight,
    Boolean(requestId),
    requestedStop === requestId,
    latestRequestId === requestId && interruptObserved,
  );
}

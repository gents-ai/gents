import type { ChatWorkflowState } from "@source-inc/gents-desktop-chat";

import { CHAT_SEND_DEADLINE_MS } from "./chatDelivery";

/** A turn this desktop sent, remembered for its session until a read of that
    session shows it (Lean `SentTurnRecall`). Selecting another session drops
    the workflow that waits for it; selecting its session again waits for it
    once more, so a reply that has not started yet streams as soon as it does
    instead of after the next full read. */
export type RecalledTurn = {
  nodeDid: string;
  sessionId: string;
  requestId: string;
  rememberedAt: number;
};

/** Newest first, one per session. */
export type SentTurnRecall = readonly RecalledTurn[];

const sameSession = (
  turn: Pick<RecalledTurn, "nodeDid" | "sessionId">,
  nodeDid: string | null,
  sessionId: string,
) => turn.sessionId === sessionId && (nodeDid === null || turn.nodeDid === nodeDid);

/** `SentTurnRecall.remember`: a sent turn replaces any older one of its session. */
export function rememberSentTurn(
  recall: SentTurnRecall,
  turn: RecalledTurn,
): SentTurnRecall {
  return [
    turn,
    ...recall.filter((held) => !sameSession(held, turn.nodeDid, turn.sessionId)),
  ];
}

/** `SentTurnRecall.retire`: a read of a session retires the remembered turn it
    shows (`shows` is the store's `sessionHoldsRequest`, the shell's
    `observesRequest` plus the transcript's own requests). The same recall
    comes back when nothing changed. */
export function retireObservedTurns(
  recall: SentTurnRecall,
  session: { nodeDid: string | null; sessionId: string },
  shows: (requestId: string) => boolean,
): SentTurnRecall {
  const kept = recall.filter(
    (turn) =>
      !(sameSession(turn, session.nodeDid, session.sessionId) && shows(turn.requestId)),
  );
  return kept.length === recall.length ? recall : kept;
}

/** `SentTurnRecall.forget` for every turn past the send deadline: by then the
    send's own failure (`CHAT_SEND_DEADLINE_MS`) speaks for it, and a session
    must never stay waiting for a turn no read will show. */
export function forgetExpiredTurns(
  recall: SentTurnRecall,
  now: number,
): SentTurnRecall {
  const kept = recall.filter((turn) => now - turn.rememberedAt < CHAT_SEND_DEADLINE_MS);
  return kept.length === recall.length ? recall : kept;
}

/** `workflowAfterSelectSession`: a workflow for another session, or a blocker,
    is dropped; sending and the selected session's own wait are kept. A turn in
    progress is the shell's idle workflow over an observed turn, so it is kept
    for its own session and dropped for another, as a wait is. */
function workflowAfterSelect(
  nodeDid: string | null,
  sessionId: string,
  workflow: ChatWorkflowState,
): ChatWorkflowState {
  switch (workflow.kind) {
    case "blocked":
      return { kind: "ready" };
    case "awaitingObservation":
    case "turnInProgress":
      return sameSession(workflow, nodeDid, sessionId) ? workflow : { kind: "ready" };
    default:
      return workflow;
  }
}

/** `SentTurnRecall.select`: the shell's rule first, then the selected
    session's remembered turn is waited for again where that rule leaves
    nothing to wait for. */
export function workflowOnSelect(
  recall: SentTurnRecall,
  nodeDid: string | null,
  sessionId: string,
  workflow: ChatWorkflowState,
): ChatWorkflowState {
  const cleared = workflowAfterSelect(nodeDid, sessionId, workflow);
  if (cleared.kind !== "ready") return cleared;
  const recalled = recall.find((turn) => sameSession(turn, nodeDid, sessionId));
  return recalled
    ? {
        kind: "awaitingObservation",
        nodeDid: recalled.nodeDid,
        sessionId: recalled.sessionId,
        requestId: recalled.requestId,
      }
    : cleared;
}

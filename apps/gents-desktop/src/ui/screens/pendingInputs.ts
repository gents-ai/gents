import type {
  DesktopSessionSnapshot,
  PendingTurnView,
} from "@source-inc/gents-desktop-client";

export function showPendingInput({
  editable,
  listed,
  folded,
  current,
}: {
  editable: boolean;
  listed: boolean;
  folded: boolean;
  current: boolean;
}) {
  return editable && !listed && !folded && !current;
}

type QueueSnapshot = Pick<
  DesktopSessionSnapshot,
  "queuedTurns" | "pendingQueue" | "latestRequestId" | "foldedInputs"
>;

// A handoff can leave an editable input in the node's queue without a link
// to the new turn. Keep the projected order and splice in only missing inputs.
export function pendingInputs(session: QueueSnapshot): PendingTurnView[] {
  const { queuedTurns, pendingQueue } = session;
  if (!pendingQueue?.length) return queuedTurns;
  const listed = new Set(queuedTurns.map((turn) => turn.requestId));
  const folded = new Set(session.foldedInputs?.map((input) => input.requestId));
  const before = new Map<string, PendingTurnView[]>();
  let missing: PendingTurnView[] = [];
  for (const entry of pendingQueue) {
    const { requestId, editable } = entry;
    const present = listed.has(requestId);
    if (present && missing.length) {
      before.set(requestId, missing);
      missing = [];
    }
    if (
      showPendingInput({
        editable,
        listed: present,
        folded: folded.has(requestId),
        current: requestId === session.latestRequestId,
      })
    ) {
      missing.push({
        requestId,
        content: entry.content,
        selectedSkillIds: entry.selectedSkillIds ?? [],
        attachments: entry.attachments,
        capturedContext: entry.capturedContext,
        origin: null,
        lifecycleState: "pending",
        foldedIntoRequestId: null,
        createdAt: null,
      });
    }
  }
  if (!before.size && !missing.length) return queuedTurns;
  const result: PendingTurnView[] = [];
  for (const turn of queuedTurns)
    result.push(...(before.get(turn.requestId) ?? []), turn);
  return result.concat(missing);
}

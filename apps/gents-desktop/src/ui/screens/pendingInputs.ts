import { splitSkillLines } from "@/ui/lib/skillLines";
import type { NextMessage } from "@/hooks/nextMessages";
import type {
  DesktopSessionSnapshot,
  PendingTurnView,
} from "@source-inc/gents-desktop-client";

export function placement({
  published,
  folded,
  current,
  listed,
  editable,
  source,
}: {
  published: boolean;
  folded: boolean;
  current: boolean;
  listed: boolean;
  editable: boolean;
  source: "queued" | "direct" | "none";
}) {
  if (published || folded || current) return "transcript";
  if (listed || editable || source === "queued") return "queue";
  return source === "direct" ? "optimistic" : "absent";
}

type QueueSnapshot = Pick<
  DesktopSessionSnapshot,
  "queuedTurns" | "pendingQueue" | "latestRequestId" | "foldedInputs"
>;

// The bridge orders projected rows by receipt. The pending read can already
// contain an edit's replacement before the session projection catches up.
export function pendingInputs(
  session: QueueSnapshot,
  published: ReadonlySet<string> = new Set(),
  local?: PendingTurnView | null,
): PendingTurnView[] {
  const { queuedTurns, pendingQueue } = session;
  const folded = new Set(session.foldedInputs?.map((input) => input.requestId));
  const rows = new Map(queuedTurns.map((turn) => [turn.requestId, turn]));
  const result: PendingTurnView[] = [];
  const placed = new Set<string>();
  const put = (turn: PendingTurnView, editable = false) => {
    const requestId = turn.requestId;
    if (placed.has(requestId)) return;
    const where = placement({
      published: published.has(requestId),
      folded: folded.has(requestId),
      current: session.latestRequestId === requestId,
      listed: rows.has(requestId),
      editable,
      source: local?.requestId === requestId ? "queued" : "none",
    });
    if (where === "queue") result.push(turn);
    placed.add(requestId);
  };

  // Keep slots for previously projected requests no longer in the live listing.
  const live = new Set(pendingQueue?.map((entry) => entry.requestId));
  let cursor = 0;
  for (const entry of pendingQueue ?? []) {
    const projected = rows.get(entry.requestId);
    if (projected) {
      while (cursor < queuedTurns.length && !live.has(queuedTurns[cursor]!.requestId))
        put(queuedTurns[cursor++]!);
      cursor++;
      put(projected);
    } else if (entry.editable) {
      put(
        {
          requestId: entry.requestId,
          content: entry.content,
          selectedSkillIds: entry.selectedSkillIds ?? [],
          attachments: entry.attachments,
          capturedContext: entry.capturedContext,
          origin: null,
          lifecycleState: "pending",
          foldedIntoRequestId: null,
          createdAt: null,
        },
        true,
      );
    }
  }
  for (const turn of queuedTurns) put(turn);
  if (local) put(local);
  return result;
}

/** Waiting messages as the tray of pending ones draws them. */
export const nextTurns = (messages: readonly NextMessage[]): PendingTurnView[] =>
  messages.map(({ id, content, attachments }) => {
    const sent = splitSkillLines(content);
    return {
      requestId: id,
      content: sent.text,
      attachments: attachments.map(({ name, mediaType, data }) => ({
        name,
        mediaType,
        size: Math.floor((data.length * 3) / 4),
        digest: "",
      })),
      selectedSkillIds: sent.skills,
      lifecycleState: "pending",
      foldedIntoRequestId: null,
      origin: null,
      createdAt: null,
    };
  });

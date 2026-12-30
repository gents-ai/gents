import { CHAT_SEND_DEADLINE_MS } from "./chatDelivery";
import type { SendStatus } from "./chatDeliveryView";
import type { ChatDraft } from "./chatDrafts";

/** How long a send is in flight before a notice by the composer says so. A
    reply normally arrives well inside it, so the usual send draws nothing
    there and moves nothing. */
export const SLOW_SEND_NOTICE_MS = 10_000;

/** When a send in flight becomes slow enough to show, from its saved
    deadline. Null for one with nothing to wait out: confirmed, failed, or
    kept on this device for a runtime that is away. */
function slowSendAt(draft: ChatDraft): number | null {
  if (draft.confirmed || draft.locallyRetained || draft.pendingUntil === undefined)
    return null;
  return draft.pendingUntil - CHAT_SEND_DEADLINE_MS + SLOW_SEND_NOTICE_MS;
}

/** Whether the composer leaves out a message's notice for now. */
export function quietSend(draft: ChatDraft, status: SendStatus, now: number): boolean {
  if (status !== "pending") return false;
  const at = slowSendAt(draft);
  return at !== null && now < at;
}

/** The earliest moment ahead at which a quiet send becomes slow. */
export function nextSlowSend(drafts: readonly ChatDraft[], now: number): number | null {
  const ahead = drafts
    .map(slowSendAt)
    .filter((at): at is number => at !== null && at > now);
  return ahead.length > 0 ? Math.min(...ahead) : null;
}

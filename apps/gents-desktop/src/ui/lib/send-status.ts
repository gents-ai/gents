import type { ChatBlockedReason, SendStatus } from "@source-inc/gents-desktop-chat";

const TRANSIENT = new Set<ChatBlockedReason>([
  "submittingRequest",
  "waitingForRequestObservation",
  "inconsistentTurnObservation",
  "sessionMissingFromSnapshot",
]);

/** Whether a message is on its way: handed over, and not yet seen in its
    session. The next one waits for it. */
export const messageOnItsWay = (status: SendStatus) =>
  status.kind === "disabled" &&
  (status.reason === "submittingRequest" ||
    status.reason === "waitingForRequestObservation");

/** Whether sending is held up by something that clears by itself. */
export const sendClearsItself = (status: SendStatus) =>
  status.kind === "disabled" && TRANSIENT.has(status.reason);

export function placeholderFor(status: SendStatus, fallback: string): string {
  if (
    status.kind !== "disabled" ||
    TRANSIENT.has(status.reason) ||
    status.reason === "composerEmpty"
  )
    return fallback;
  return status.hint;
}

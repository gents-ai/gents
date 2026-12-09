import type { MailboxItemView, SessionSummary } from "@source-inc/gents-desktop-client";
import { isNewItem, mailboxSeen, type MailboxSeen } from "@/app/mailboxSeen";
import { seenMarks } from "@/app/sessionViews";
import { sessionKeyOf, type FleetState } from "../../hooks/fleetStore";
import { stateOf } from "./live";
import { isNew } from "./seen";

/** A failure of a top-level session, kept and not yet on screen here
    (Lean `Attention.sessionWaits`). */
export const sessionWaits = (s: SessionSummary) =>
  stateOf(s.turnState) === "failed" &&
  !s.archivedAt &&
  isNew(s, seenMarks.of(sessionKeyOf(s)), seenMarks.since());

/** An open mailbox item, new here (Lean `Attention.itemWaits`). */
export const itemWaits = (item: MailboxItemView, opened: MailboxSeen) =>
  item.status === "open" && isNewItem(item, opened);

/** Whether something in the fleet waits on the person, as this device has
    seen and opened it (Lean `Attention.lit`). */
export function attentionLit(fleet: Pick<FleetState, "sessions" | "mailboxOf">) {
  const opened = mailboxSeen.state();
  return (
    Object.values(fleet.sessions).some(sessionWaits) ||
    Object.values(fleet.mailboxOf).some((items) =>
      items.some((item) => itemWaits(item, opened)),
    )
  );
}

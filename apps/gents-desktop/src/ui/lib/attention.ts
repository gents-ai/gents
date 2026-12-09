import type { MailboxItemView, SessionSummary } from "@source-inc/gents-desktop-client";
import { isNewItem, mailboxSeen, type MailboxSeen } from "@/app/mailboxSeen";
import { seenMarks } from "@/app/sessionViews";
import {
  isSessionQuestion,
  sessionItems,
  sessionKeyOf,
  type FleetState,
} from "../../hooks/fleetStore";
import { triageOf } from "@/screens/mailbox-triage";
import { stateOf } from "./live";
import { isNew } from "./seen";

/** A failure of a top-level session, kept and not yet on screen here
    (Lean `Attention.sessionWaits`). */
export const sessionWaits = (s: SessionSummary) =>
  stateOf(s.turnState) === "failed" &&
  !s.archivedAt &&
  isNew(s, seenMarks.of(sessionKeyOf(s)), seenMarks.since());

/** An open mailbox item that asks something of the person, new here (Lean
    `Attention.itemWaits`): a notice that work finished asks nothing. */
export const itemWaits = (item: MailboxItemView, opened: MailboxSeen) =>
  item.status === "open" && triageOf(item.kind) !== "done" && isNewItem(item, opened);

/** The mailbox items a session on screen shows, and so opens: the questions
    it asked and the notices that it failed or finished. Gates and flags
    wait until they are dealt with. */
export const shownWithSession = (
  fleet: Pick<FleetState, "mailboxOf">,
  session: { nodeDid: string; sessionId: string },
) =>
  sessionItems(fleet, session).filter(
    (item) =>
      isSessionQuestion(item) ||
      triageOf(item.kind) === "wrong" ||
      triageOf(item.kind) === "done",
  );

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

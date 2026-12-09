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

/** How many things in the fleet wait on the person, as this device has
    seen and opened them (Lean `Attention.count`); the menu bar icon is
    marked exactly while it is above zero. */
export function attentionCount(fleet: Pick<FleetState, "sessions" | "mailboxOf">) {
  const opened = mailboxSeen.state();
  let count = Object.values(fleet.sessions).filter(sessionWaits).length;
  for (const items of Object.values(fleet.mailboxOf))
    count += items.filter((item) => itemWaits(item, opened)).length;
  return count;
}

/** How many sessions in the fleet are working, archived ones aside. */
export const workingCount = (fleet: Pick<FleetState, "sessions">) =>
  Object.values(fleet.sessions).filter(
    (s) => !s.archivedAt && stateOf(s.turnState) === "working",
  ).length;

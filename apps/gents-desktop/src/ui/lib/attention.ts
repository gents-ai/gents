import type { MailboxItemView, SessionSummary } from "@source-inc/gents-desktop-client";
import { isNewItem, mailboxSeen, type MailboxSeen } from "@/ui/app/mailboxSeen";
import { seenMarks } from "@/ui/app/sessionViews";
import {
  isSessionQuestion,
  sessionItems,
  sessionKeyOf,
  type FleetState,
} from "@/hooks/fleetStore";
import { triageOf } from "@/ui/screens/mailbox-triage";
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

/** Whether a session on screen shows, and so opens, an item of its own: the
    questions it asked and the notices that it failed or finished. Gates and
    flags wait until they are dealt with. */
const showsWithItsSession = (item: MailboxItemView) =>
  isSessionQuestion(item) ||
  triageOf(item.kind) === "wrong" ||
  triageOf(item.kind) === "done";

/** The mailbox items a session on screen shows, and so opens. */
export const shownWithSession = (
  fleet: Pick<FleetState, "mailboxOf">,
  session: { nodeDid: string; sessionId: string },
) => sessionItems(fleet, session).filter(showsWithItsSession);

/** How many things in the fleet wait on the person, as this device has
    seen and opened them (Lean `Attention.count`): a session with the items
    it shows is one, since one look clears them all, and every other item
    is one. The menu bar icon is marked exactly while it is above zero. */
export function attentionCount(fleet: Pick<FleetState, "sessions" | "mailboxOf">) {
  const opened = mailboxSeen.state();
  const thread = (nodeDid: string, sessionId: string) => `${nodeDid}\n${sessionId}`;
  const threads = new Map<string, boolean>();
  for (const s of Object.values(fleet.sessions))
    threads.set(thread(s.nodeDid, s.sessionId), sessionWaits(s));
  let loose = 0;
  for (const items of Object.values(fleet.mailboxOf))
    for (const item of items) {
      if (!itemWaits(item, opened)) continue;
      const own = item.sessionId && thread(item.targetNodeDid, item.sessionId);
      if (own && threads.has(own) && showsWithItsSession(item)) threads.set(own, true);
      else loose += 1;
    }
  return loose + [...threads.values()].filter(Boolean).length;
}

/** How many sessions in the fleet are working, archived ones aside. */
export const workingCount = (fleet: Pick<FleetState, "sessions">) =>
  Object.values(fleet.sessions).filter(
    (s) => !s.archivedAt && stateOf(s.turnState) === "working",
  ).length;

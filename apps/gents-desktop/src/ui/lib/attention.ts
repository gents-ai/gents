import type {
  MailboxItemView,
  QuestionView,
  SessionSummary,
} from "@source-inc/gents-desktop-client";
import { questionOpen } from "@source-inc/gents-desktop-client";
import { isNewItem, mailboxSeen, type MailboxSeen } from "@/app/mailboxSeen";
import { seenMarks } from "@/app/sessionViews";
import {
  questionItem,
  sessionItems,
  sessionQuestions,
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
    `Attention.itemWaits`): a notice that work finished asks nothing. A
    mailbox item is never a question, whatever its kind. */
export const itemWaits = (item: MailboxItemView, opened: MailboxSeen) =>
  item.status === "open" && triageOf(item.kind) !== "done" && isNewItem(item, opened);

/** A question put to this reader that is still open, new here (Lean
    `Attention.itemWaits` for a question): open, with no answer present. */
export const questionWaits = (question: QuestionView, opened: MailboxSeen) =>
  questionOpen(question) && isNewItem(questionItem(question), opened);

/** Whether a session on screen shows, and so opens, a mailbox item of its
    own: the notices that it failed or finished. Gates and flags wait until
    they are dealt with. Its questions always show with it. */
const showsWithItsSession = (item: MailboxItemView) =>
  triageOf(item.kind) === "wrong" || triageOf(item.kind) === "done";

/** The items a session on screen shows, and so opens: its open questions
    and the mailbox notices about it. */
export const shownWithSession = (
  fleet: Pick<FleetState, "mailboxOf" | "questionsOf">,
  session: { nodeDid: string; sessionId: string },
) => [
  ...sessionQuestions(fleet, session).map(questionItem),
  ...sessionItems(fleet, session).filter(showsWithItsSession),
];

/** How many things in the fleet wait on the person, as this device has
    seen and opened them (Lean `Attention.count`): a session with the items
    it shows is one, since one look clears them all, and every other item
    is one. The menu bar icon is marked exactly while it is above zero. */
export function attentionCount(
  fleet: Pick<FleetState, "sessions" | "mailboxOf" | "questionsOf">,
) {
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
  for (const questions of Object.values(fleet.questionsOf))
    for (const question of questions) {
      if (!questionWaits(question, opened)) continue;
      const own = question.sessionId && thread(question.nodeDid, question.sessionId);
      if (own && threads.has(own)) threads.set(own, true);
      else loose += 1;
    }
  return loose + [...threads.values()].filter(Boolean).length;
}

/** How many sessions in the fleet are working, archived ones aside. */
export const workingCount = (fleet: Pick<FleetState, "sessions">) =>
  Object.values(fleet.sessions).filter(
    (s) => !s.archivedAt && stateOf(s.turnState) === "working",
  ).length;

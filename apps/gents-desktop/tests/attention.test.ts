import { act } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type {
  MailboxItemView,
  QuestionView,
  SessionSummary,
} from "@source-inc/gents-desktop-client";

import { markMenuBar } from "../src/hooks/menuBarMark";
import type { MenuBarStatus } from "../src/lib/nativeShell";
import { sessionKeyOf } from "../src/hooks/fleetStore";
import { mailboxSeen, resetMailboxSeen } from "../src/ui/app/mailboxSeen";
import { resetSessionViews, seenMarks, sessionViews } from "../src/ui/app/sessionViews";
import { node, publish, testApp } from "./app-fixture";
import { asked } from "./question-fixture";

const NODE = "did:key:z6MkAgent";
const later = () => new Date(Date.now() + 60_000).toISOString();

const session = (
  sessionId: string,
  turnState: string,
  latestRequestId = "r1",
): SessionSummary =>
  ({
    sessionId,
    nodeDid: NODE,
    requesterDid: null,
    startedBy: null,
    archivedAt: null,
    latestRequestId,
    turnState,
    updatedAt: later(),
    title: sessionId,
  }) as SessionSummary;

const question = (questionId: string, sessionId: string): QuestionView =>
  asked(questionId, {}, { nodeDid: NODE, sessionId, createdAt: later() });

/* a question filed through the mailbox before questions moved to their
   sessions: a plain item now */
const storedAsk = (itemId: string, sessionId: string): MailboxItemView =>
  ({ ...note(itemId, "ask", sessionId), action: "start_request" }) as MailboxItemView;

const note = (
  itemId: string,
  kind = "flag",
  sessionId: string | null = null,
): MailboxItemView =>
  ({
    itemId,
    nodeDid: NODE,
    targetNodeDid: NODE,
    sessionId,
    kind,
    action: "review",
    status: "open",
    title: "Worth a look",
    payload: null,
    createdAt: later(),
  }) as MailboxItemView;

/** an app whose main window tells the menu bar, and what it told */
function watched(
  fleet: {
    sessions?: SessionSummary[];
    mailboxItems?: MailboxItemView[];
    questions?: QuestionView[];
  },
  speaks = true,
) {
  const app = testApp({ deployments: [node({ nodeDid: NODE, ...fleet })] });
  const tell = vi.fn(async (_status: MenuBarStatus) => {});
  const stop = markMenuBar(app.stores, { speaks: () => speaks, tell });
  const sent = () => tell.mock.calls.map(([status]) => status);
  return { app, sent, stop };
}

const told = (waiting: number, working = 0): MenuBarStatus => ({ waiting, working });

const show = (app: ReturnType<typeof testApp>, sessionId: string | null) =>
  act(() => app.stores.selection.setState({ nodeDid: NODE, sessionId }));

describe("the menu bar mark", () => {
  beforeEach(resetSessionViews);

  it("lights for a failure not yet seen, and is sent only when it changes", () => {
    const { app, sent } = watched({ sessions: [session("s1", "failed")] });
    expect(sent()).toEqual([told(1)]);
    const withSecond = (turnState: string) =>
      act(() =>
        publish(app, [
          node({
            nodeDid: NODE,
            sessions: [session("s1", "failed"), session("s2", turnState)],
          }),
        ]),
      );
    withSecond("completed");
    expect(sent()).toEqual([told(1)]);
    withSecond("running");
    expect(sent()).toEqual([told(1), told(1, 1)]);
  });

  it("counts the sessions working, and never lights for work that finished alone", () => {
    const { app, sent } = watched({ sessions: [session("s1", "running")] });
    act(() =>
      publish(app, [node({ nodeDid: NODE, sessions: [session("s1", "completed")] })]),
    );
    expect(sent()).toEqual([told(0, 1), told(0)]);
  });

  it("counts each thing that waits, and no archived session as working", () => {
    const archived = { ...session("s4", "running"), archivedAt: later() };
    const { sent } = watched({
      sessions: [
        session("s1", "failed"),
        session("s2", "failed"),
        session("s3", "running"),
        archived,
      ],
      mailboxItems: [note("i1"), note("i2", "finished")],
      questions: [question("q1", "s3")],
    });
    expect(sent()).toEqual([told(4, 1)]);
  });

  it("clears once the failed session is on screen", () => {
    const { app, sent } = watched({ sessions: [session("s1", "failed")] });
    show(app, "s1");
    expect(sent()).toEqual([told(1), told(0)]);
  });

  it("lights for a question, and clears once its session is on screen", () => {
    const { app, sent } = watched({
      sessions: [session("s1", "completed")],
      questions: [question("q1", "s1")],
    });
    expect(sent()).toEqual([told(1)]);
    show(app, "s1");
    expect(sent()).toEqual([told(1), told(0)]);
    expect(mailboxSeen.state().opened).toHaveLength(1);
  });

  it("stays dark for a question asked in the session on screen", () => {
    const { app, sent } = watched({ sessions: [session("s1", "completed")] });
    show(app, "s1");
    act(() =>
      publish(app, [
        node({
          nodeDid: NODE,
          sessions: [session("s1", "completed")],
          questions: [question("q1", "s1")],
        }),
      ]),
    );
    expect(sent()).toEqual([told(0)]);
  });

  it("lights for a new mailbox item, and clears once it is opened", () => {
    const item = note("i1");
    const { sent } = watched({ mailboxItems: [item] });
    expect(sent()).toEqual([told(1)]);
    act(() => mailboxSeen.open([item]));
    expect(sent()).toEqual([told(1), told(0)]);
  });

  it("never lights for a notice that work finished", () => {
    const { sent } = watched({ mailboxItems: [note("i1", "finished", "s1")] });
    expect(sent()).toEqual([told(0)]);
  });

  it("clears once a failed session is on screen with its failure notice, but not its gate", () => {
    const failure = note("i1", "failed", "s1");
    const gate = note("i2", "gate", "s1");
    const { app, sent } = watched({
      sessions: [session("s1", "failed")],
      mailboxItems: [failure],
    });
    expect(sent()).toEqual([told(1)]);
    show(app, "s1");
    expect(sent()).toEqual([told(1), told(0)]);

    act(() =>
      publish(app, [
        node({
          nodeDid: NODE,
          sessions: [session("s1", "failed")],
          mailboxItems: [failure, gate],
        }),
      ]),
    );
    expect(sent()).toEqual([told(1), told(0), told(1)]);
  });

  it("counts a failed session and its gate as two, since showing it opens no gate", () => {
    const { sent } = watched({
      sessions: [session("s1", "failed")],
      mailboxItems: [note("i1", "gate", "s1")],
    });
    expect(sent()).toEqual([told(2)]);
  });

  it("counts a question a session asked as one with its session", () => {
    const { sent } = watched({
      sessions: [session("s1", "completed")],
      questions: [question("q1", "s1"), question("q2", "s1")],
    });
    expect(sent()).toEqual([told(1)]);
  });

  it("stops counting a question once it is answered or withdrawn", () => {
    const { app, sent } = watched({ questions: [question("q1", "s9")] });
    expect(sent()).toEqual([told(1)]);
    act(() =>
      publish(app, [
        node({
          nodeDid: NODE,
          questions: [{ ...question("q1", "s9"), status: "withdrawn" }],
        }),
      ]),
    );
    expect(sent()).toEqual([told(1), told(0)]);
  });

  it("counts a stored mailbox ask as a mailbox item, never opened by its session", () => {
    const { app, sent } = watched({
      sessions: [session("s1", "completed")],
      mailboxItems: [storedAsk("i1", "s1")],
    });
    expect(sent()).toEqual([told(1)]);
    show(app, "s1");
    expect(sent()).toEqual([told(1)]);
    expect(mailboxSeen.state().opened).toHaveLength(0);
  });

  it("hears nothing from another window's write that changed no mark or item", () => {
    const failed = session("s1", "failed");
    watched({ sessions: [failed], mailboxItems: [note("i1")] });
    const marks = vi.fn();
    const opened = vi.fn();
    const stops = [seenMarks.follow(marks), mailboxSeen.follow(opened)];
    act(() => {
      for (const key of ["gents-session-views", "gents-mailbox-seen"])
        window.dispatchEvent(new StorageEvent("storage", { key }));
    });
    /* a reading place another window saved */
    act(() => sessionViews.setPlace("s1", { key: "row", offset: 0, sequence: 1 }));
    const placed = localStorage.getItem("gents-session-views");
    act(() => sessionViews.setPlace("s1", null));
    localStorage.setItem("gents-session-views", placed!);
    act(() => {
      window.dispatchEvent(new StorageEvent("storage", { key: "gents-session-views" }));
    });
    expect(sessionViews.placeOf("s1")).toEqual({ key: "row", offset: 0, sequence: 1 });
    for (const stop of stops) stop();
    expect(marks).not.toHaveBeenCalled();
    expect(opened).not.toHaveBeenCalled();
  });

  it("clears when another window shows the failed session", () => {
    const failed = session("s1", "failed");
    const { sent } = watched({ sessions: [failed] });
    /* what another window keeps once it showed the session */
    act(() => seenMarks.set(sessionKeyOf(failed), { request: "r1", done: true }));
    const elsewhere = localStorage.getItem("gents-session-views");
    act(() => seenMarks.forget(sessionKeyOf(failed)));
    expect(sent()).toEqual([told(1), told(0), told(1)]);

    localStorage.setItem("gents-session-views", elsewhere!);
    act(() => {
      window.dispatchEvent(new StorageEvent("storage", { key: "gents-session-views" }));
    });
    expect(sent()).toEqual([told(1), told(0), told(1), told(0)]);
  });

  it("clears when another window opens the item", () => {
    const item = note("i1");
    const { sent } = watched({ mailboxItems: [item] });
    /* what another window keeps once it opened the item */
    act(() => mailboxSeen.open([item]));
    const elsewhere = localStorage.getItem("gents-mailbox-seen");
    act(() => {
      resetMailboxSeen();
      mailboxSeen.start(new Date().toISOString());
    });
    expect(sent()).toEqual([told(1), told(0), told(1)]);

    localStorage.setItem("gents-mailbox-seen", elsewhere!);
    act(() => {
      window.dispatchEvent(new StorageEvent("storage", { key: "gents-mailbox-seen" }));
    });
    expect(sent()).toEqual([told(1), told(0), told(1), told(0)]);
  });

  it("is set only by the main window", () => {
    const { sent } = watched({ sessions: [session("s1", "failed")] }, false);
    expect(sent()).toEqual([]);
  });

  it("clears when it stops, and tells nothing when there was nothing", () => {
    const { sent, stop } = watched({
      sessions: [session("s1", "failed"), session("s2", "running")],
    });
    stop();
    expect(sent()).toEqual([told(1, 1), told(0)]);

    const quiet = watched({ sessions: [session("s3", "completed")] });
    quiet.stop();
    expect(quiet.sent()).toEqual([told(0)]);
  });
});

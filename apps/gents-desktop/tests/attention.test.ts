import { act } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { MailboxItemView, SessionSummary } from "@source-inc/gents-desktop-client";

import { markMenuBar } from "../src/hooks/menuBarMark";
import { sessionKeyOf } from "../src/hooks/fleetStore";
import { mailboxSeen, resetMailboxSeen } from "../src/ui/app/mailboxSeen";
import { resetSessionViews, seenMarks, sessionViews } from "../src/ui/app/sessionViews";
import { node, publish, testApp } from "./app-fixture";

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

const question = (itemId: string, sessionId: string): MailboxItemView =>
  ({
    itemId,
    nodeDid: NODE,
    targetNodeDid: NODE,
    sessionId,
    kind: "ask",
    action: "start_request",
    status: "open",
    title: "Which colour?",
    payload: JSON.stringify({
      version: 2,
      prompt: "Which colour?",
      options: [
        { id: "red", label: "Red" },
        { id: "blue", label: "Blue" },
      ],
      multi_select: false,
      allow_free_text: false,
      optional: false,
    }),
    createdAt: later(),
  }) as MailboxItemView;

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

/** an app whose main window marks the menu bar, and the marks it sent */
function watched(
  fleet: { sessions?: SessionSummary[]; mailboxItems?: MailboxItemView[] },
  speaks = true,
) {
  const app = testApp({ deployments: [node({ nodeDid: NODE, ...fleet })] });
  const mark = vi.fn(async (_lit: boolean) => {});
  const stop = markMenuBar(app.stores, { speaks: () => speaks, mark });
  const sent = () => mark.mock.calls.map(([lit]) => lit);
  return { app, sent, stop };
}

const show = (app: ReturnType<typeof testApp>, sessionId: string | null) =>
  act(() => app.stores.selection.setState({ nodeDid: NODE, sessionId }));

describe("the menu bar mark", () => {
  beforeEach(resetSessionViews);

  it("lights for a failure not yet seen, and is sent only when it changes", () => {
    const { app, sent } = watched({ sessions: [session("s1", "failed")] });
    expect(sent()).toEqual([true]);
    act(() =>
      publish(app, [
        node({
          nodeDid: NODE,
          sessions: [session("s1", "failed"), session("s2", "running")],
        }),
      ]),
    );
    expect(sent()).toEqual([true]);
  });

  it("never lights for work that finished alone", () => {
    const { app, sent } = watched({ sessions: [session("s1", "running")] });
    act(() =>
      publish(app, [node({ nodeDid: NODE, sessions: [session("s1", "completed")] })]),
    );
    expect(sent()).toEqual([false]);
  });

  it("clears once the failed session is on screen", () => {
    const { app, sent } = watched({ sessions: [session("s1", "failed")] });
    show(app, "s1");
    expect(sent()).toEqual([true, false]);
  });

  it("lights for a question, and clears once its session is on screen", () => {
    const { app, sent } = watched({
      sessions: [session("s1", "completed")],
      mailboxItems: [question("q1", "s1")],
    });
    expect(sent()).toEqual([true]);
    show(app, "s1");
    expect(sent()).toEqual([true, false]);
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
          mailboxItems: [question("q1", "s1")],
        }),
      ]),
    );
    expect(sent()).toEqual([false]);
  });

  it("lights for a new mailbox item, and clears once it is opened", () => {
    const item = note("i1");
    const { sent } = watched({ mailboxItems: [item] });
    expect(sent()).toEqual([true]);
    act(() => mailboxSeen.open([item]));
    expect(sent()).toEqual([true, false]);
  });

  it("never lights for a notice that work finished", () => {
    const { sent } = watched({ mailboxItems: [note("i1", "finished", "s1")] });
    expect(sent()).toEqual([false]);
  });

  it("clears once a failed session is on screen with its failure notice, but not its gate", () => {
    const failure = note("i1", "failed", "s1");
    const gate = note("i2", "gate", "s1");
    const { app, sent } = watched({
      sessions: [session("s1", "failed")],
      mailboxItems: [failure],
    });
    show(app, "s1");
    expect(sent()).toEqual([true, false]);

    act(() =>
      publish(app, [
        node({
          nodeDid: NODE,
          sessions: [session("s1", "failed")],
          mailboxItems: [failure, gate],
        }),
      ]),
    );
    expect(sent()).toEqual([true, false, true]);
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
    expect(sent()).toEqual([true, false, true]);

    localStorage.setItem("gents-session-views", elsewhere!);
    act(() => {
      window.dispatchEvent(new StorageEvent("storage", { key: "gents-session-views" }));
    });
    expect(sent()).toEqual([true, false, true, false]);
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
    expect(sent()).toEqual([true, false, true]);

    localStorage.setItem("gents-mailbox-seen", elsewhere!);
    act(() => {
      window.dispatchEvent(new StorageEvent("storage", { key: "gents-mailbox-seen" }));
    });
    expect(sent()).toEqual([true, false, true, false]);
  });

  it("is set only by the main window", () => {
    const { sent } = watched({ sessions: [session("s1", "failed")] }, false);
    expect(sent()).toEqual([]);
  });

  it("clears when it stops", () => {
    const { sent, stop } = watched({ sessions: [session("s1", "failed")] });
    stop();
    expect(sent()).toEqual([true, false]);
  });
});

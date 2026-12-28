import { act } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { SessionSummary } from "@source-inc/gents-desktop-client";

import { markMenuBar } from "../src/hooks/menuBarMark";
import type { MenuBarStatus } from "../src/lib/nativeShell";
import { sessionKeyOf } from "../src/hooks/fleetStore";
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

/** an app whose main window tells the menu bar, and what it told */
function watched(fleet: { sessions?: SessionSummary[] }, speaks = true) {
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
    });
    expect(sent()).toEqual([told(2, 1)]);
  });

  it("clears once the failed session is on screen", () => {
    const { app, sent } = watched({ sessions: [session("s1", "failed")] });
    show(app, "s1");
    expect(sent()).toEqual([told(1), told(0)]);
  });

  it("hears nothing from another window's write that changed no mark", () => {
    const failed = session("s1", "failed");
    watched({ sessions: [failed] });
    const marks = vi.fn();
    const stop = seenMarks.follow(marks);
    act(() => {
      window.dispatchEvent(new StorageEvent("storage", { key: "gents-session-views" }));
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
    stop();
    expect(marks).not.toHaveBeenCalled();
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

import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createStore } from "zustand/vanilla";
import type { MailboxItemView, SessionSummary } from "@source-inc/gents-desktop-client";

import { sessionKeyOf, type FleetState } from "../src/hooks/fleetStore";
import { changesBetween, type NotifyKind } from "../src/ui/lib/notify/events";
import {
  notifyPlatform,
  type Notice,
  type NotifyPermission,
  type NotifyPlatform,
} from "../src/ui/lib/notify/platform";
import {
  FOLLOW_WITHIN,
  MISSED_KEPT,
  PACE,
  type PaceDeps,
} from "../src/ui/lib/notify/pace";
import { createPluginNotifier } from "../src/ui/lib/notify/plugins";
import {
  BURST_MOST,
  BURST_QUIET,
  noticesFor,
  watchNotifications,
} from "../src/ui/lib/notify/watch";
import { notifyOffered, preferences, resetPreferences } from "../src/ui/preferences";

const NODE = "did:key:node";
const START = Date.parse("2026-11-02T12:00:00Z");

const session = (
  sessionId: string,
  turnState: string,
  latestRequestId = "r1",
  more: Partial<SessionSummary> = {},
) =>
  ({
    sessionId,
    nodeDid: NODE,
    requesterDid: null,
    title: `Session ${sessionId}`,
    turnState,
    latestRequestId,
    startedBy: null,
    ...more,
  }) as SessionSummary;

const item = (itemId: string, more: Partial<MailboxItemView> = {}) =>
  ({
    itemId,
    itemKey: itemId,
    nodeDid: NODE,
    status: "open",
    kind: "finished",
    title: `Item ${itemId}`,
    payload: null,
    sessionId: null,
    targetNodeDid: NODE,
    createdAt: new Date(START + 1000).toISOString(),
    ...more,
  }) as MailboxItemView;

const question = (itemId: string, sessionId: string) =>
  item(itemId, {
    kind: "ask",
    action: "start_request",
    sourceKind: "session",
    sourceId: sessionId,
    requestId: "request",
    targetAgentDid: "default",
    sessionId,
    payload: JSON.stringify({
      version: 1,
      prompt: "Which one?",
      options: [
        { id: "a", label: "A" },
        { id: "b", label: "B" },
      ],
      multi_select: false,
      allow_free_text: true,
    }),
  });

const fleetOf = (
  sessions: SessionSummary[],
  items: MailboxItemView[] = [],
): Pick<FleetState, "sessions" | "mailboxOf"> => ({
  sessions: Object.fromEntries(sessions.map((s) => [sessionKeyOf(s), s])),
  mailboxOf: { [NODE]: items },
});

describe("what the notifications tell", () => {
  const since = new Date(START).toISOString();

  it("says nothing about what had already happened when the view was first seen", () => {
    const before = fleetOf([]);
    const after = fleetOf(
      [session("a", "completed")],
      [item("old", { createdAt: new Date(START - 1000).toISOString() })],
    );
    expect(changesBetween(before, after, since)).toEqual([]);
  });

  it("tells a session that finished or failed, once per request", () => {
    const running = fleetOf([session("a", "running"), session("b", "running")]);
    const ended = fleetOf([session("a", "completed"), session("b", "failed")]);
    const events = changesBetween(running, ended, since);
    expect(events.map((e) => [e.kind, e.title])).toEqual([
      ["finished", "Session a"],
      ["failed", "Session b"],
    ]);
    expect(changesBetween(ended, ended, since)).toEqual([]);
    const again = fleetOf([session("a", "completed", "r2"), session("b", "failed")]);
    expect(changesBetween(ended, again, since).map((e) => e.key)).toHaveLength(1);
  });

  it("tells a worker only when it failed, and nothing for a stopped turn", () => {
    const worker = { startedBy: { sessionId: "p" } } as Partial<SessionSummary>;
    const before = fleetOf([
      session("w1", "running", "r1", worker),
      session("w2", "running", "r1", worker),
      session("s", "running"),
    ]);
    const after = fleetOf([
      session("w1", "completed", "r1", worker),
      session("w2", "failed", "r1", worker),
      session("s", "interrupted"),
    ]);
    const events = changesBetween(before, after, since);
    expect(events).toHaveLength(1);
    expect(events[0]).toMatchObject({ kind: "failed", worker: true });
  });

  it("tells a finished session only once its queued turns are done, then once", () => {
    const running = fleetOf([session("a", "running", "r1")]);
    /* the turn ended with the next message waiting: the row shows that one */
    const queued = fleetOf([session("a", "waitingForClaim", "r2")]);
    const next = fleetOf([session("a", "running", "r2")]);
    const done = fleetOf([session("a", "completed", "r2")]);
    expect(changesBetween(running, queued, since)).toEqual([]);
    expect(changesBetween(queued, next, since)).toEqual([]);
    expect(changesBetween(running, next, since)).toEqual([]);
    expect(changesBetween(next, done, since).map((e) => [e.kind, e.key])).toEqual([
      ["finished", `${sessionKeyOf(session("a", "completed"))}\u0000r2`],
    ]);
    expect(changesBetween(done, done, since)).toEqual([]);
  });

  it("tells a question that arrived, and a new mailbox item", () => {
    const before = fleetOf([session("a", "running")]);
    const after = fleetOf([session("a", "running")], [question("q", "a"), item("m")]);
    const events = changesBetween(before, after, since);
    expect(events.map((e) => [e.kind, e.title, e.to])).toEqual([
      ["question", "Session a", { name: "session", sessionId: "a", nodeDid: NODE }],
      ["mailbox", "Item m", { name: "mailbox" }],
    ]);
  });
});

describe("what a notification says", () => {
  it("names a question only in its body, and in the app's own line", () => {
    const before = fleetOf([session("a", "running")]);
    const after = fleetOf([session("a", "running")], [question("q", "a")]);
    const [asked] = noticesFor(
      changesBetween(before, after, new Date(START).toISOString()),
    );
    expect(asked).toMatchObject({
      title: "A session needs your answer",
      body: "Session a",
      said: "Needs your answer: Session a",
    });
  });
});

describe("the notification owner", () => {
  /* the owner's clock is the fake timers' own, so a timer reads the time
     it fires at */
  const now = () => Date.now();
  let focused = false;
  let visible = false;
  let shown: (Notice & { at: number })[] = [];
  let opened: unknown[] = [];
  /* the view a click opened in, where the shell chose another */
  let openedIn: (string | undefined)[] = [];
  let offered: { title: string; action: string; open: () => void }[] = [];
  let focusHandlers: (() => void)[] = [];
  let kinds: Record<NotifyKind, boolean>;
  /* this window speaks for the fleet, and whether another one is in front */
  let speaks = true;
  let otherInFront = false;
  /* a plugin's own window is in front, which shows one page */
  let pageInFront = false;
  let supported = true;
  let permission: NotifyPermission = "granted";
  let requested = 0;
  let offeredOnce = false;
  let asked: { missed: string; turnOn: () => void }[] = [];
  /* what the system answers Turn on with */
  let answer: NotifyPermission | Error = "granted";
  /* while holding, each permission read waits until the test answers it */
  let holding = false;
  let reads: (() => void)[] = [];
  /* the system refuses every notice */
  let refusing = false;
  let failures: string[] = [];

  const platform = (reportsClicks: boolean): NotifyPlatform => ({
    supported,
    permission: async () => {
      if (holding) await new Promise<void>((answer) => reads.push(answer));
      return permission;
    },
    request: async () => {
      requested += 1;
      if (answer instanceof Error) throw answer;
      permission = answer;
      return permission;
    },
    show: async (n) => {
      if (refusing) throw new Error("refused");
      shown.push({ ...n, at: now() });
    },
    reportsClicks,
  });

  const back = () => focusHandlers.forEach((then) => then());
  /* a notice as the person reads it: a single one's name is in its body */
  const named = (n: Notice) =>
    /^\d+ /.test(n.title) ? n.title : `${n.title}: ${n.body}`;

  const paceDeps = (reportsClicks: boolean, own: (() => void)[]): PaceDeps => ({
    platform: platform(reportsClicks),
    now,
    focused: () => focused,
    appInFront: async (pages) => focused || otherInFront || (pages && pageInFront),
    open: (to, window) => {
      opened.push(to);
      openedIn.push(window);
    },
    offer: (o, open) => void offered.push({ title: o.title, action: o.action, open }),
    onFocus: (then) => {
      focusHandlers.push(then);
      own.push(then);
      return () => {};
    },
    offered: () => offeredOnce,
    markOffered: () => void (offeredOnce = true),
    askOffer: (missed, turnOn) => void asked.push({ missed, turnOn }),
    failed: (message) => void failures.push(message),
  });

  const start = (initial: SessionSummary[], reportsClicks = false) => {
    const fleet = createStore(() => fleetOf(initial) as FleetState);
    const selection = createStore(() => ({
      nodeDid: NODE as string | null,
      sessionId: null as string | null,
    }));
    const own: (() => void)[] = [];
    const pace = paceDeps(reportsClicks, own);
    const stop = watchNotifications(
      { fleet: fleet as never, selection: selection as never },
      {
        ...pace,
        visible: () => visible,
        kinds: () => kinds,
        speaks: () => speaks,
      },
    );
    const set = (sessions: SessionSummary[], items: MailboxItemView[] = []) =>
      fleet.setState(fleetOf(sessions, items) as FleetState, true);
    /* this window alone comes back to the front */
    const backHere = () => own.forEach((then) => then());
    return { set, selection, stop, backHere, pace };
  };

  const pass = async (ms: number) => {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(ms);
    });
  };

  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(START);
    focused = false;
    visible = false;
    shown = [];
    opened = [];
    openedIn = [];
    offered = [];
    focusHandlers = [];
    speaks = true;
    otherInFront = false;
    pageInFront = false;
    supported = true;
    permission = "granted";
    requested = 0;
    offeredOnce = false;
    asked = [];
    answer = "granted";
    holding = false;
    reads = [];
    refusing = false;
    failures = [];
    kinds = { finished: true, failed: true, question: true, mailbox: true };
  });
  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it("tells a finished session after the burst settles", async () => {
    const { set } = start([session("a", "running")]);
    set([session("a", "completed")]);
    expect(shown).toEqual([]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Session finished: Session a"]);
    expect(shown[0]!.replaces).toBe("finished");
  });

  it("paces a steady stream: the first burst at once, then one summary a window", async () => {
    const ids = ["a", "b", "c"];
    const turns: Record<string, number> = { a: 0, b: 0, c: 0 };
    const { set } = start(ids.map((id) => session(id, "running")));
    const began = now();
    let finished = 0;
    for (let step = 0; now() - START < 180_000; step += 1) {
      const id = ids[step % ids.length]!;
      turns[id]! += 1;
      finished += 1;
      set(
        ids.map((i) => session(i, turns[i] ? "completed" : "running", `r${turns[i]}`)),
      );
      await pass(7000);
    }
    expect(shown[0]).toMatchObject({ title: "Session finished", body: "Session a" });
    expect(shown[0]!.at - began).toBe(BURST_QUIET);
    const during = shown.length;
    expect(during).toBeGreaterThanOrEqual(3);
    expect(during).toBeLessThanOrEqual(1 + 180_000 / PACE);
    await pass(PACE);
    const gaps = shown.slice(1).map((n, i) => n.at - shown[i]!.at);
    expect(gaps.every((gap) => gap >= PACE)).toBe(true);
    /* each summary names every session that finished in its window once */
    for (const summary of shown.slice(1, during)) {
      expect(summary.title).toBe("3 sessions finished");
      expect(summary.body!.split(", ").sort()).toEqual([
        "Session a",
        "Session b",
        "Session c",
      ]);
    }
    expect(finished).toBeGreaterThan(3 * during);
    expect(shown.slice(1).every((n) => n.replaces === "finished")).toBe(true);
  });

  it("tells a question at once while finished sessions wait for their summary", async () => {
    const { set } = start([session("a", "running"), session("b", "running")]);
    const began = now();
    set([session("a", "completed"), session("b", "running")]);
    await pass(10_000);
    set([session("a", "completed"), session("b", "completed")]);
    await pass(10_000);
    set([session("a", "completed"), session("b", "completed")], [question("q", "a")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual([
      "Session finished: Session a",
      "A session needs your answer: Session a",
    ]);
    set(
      [session("a", "completed", "r2"), session("b", "completed")],
      [question("q", "a")],
    );
    await pass(PACE);
    expect(shown.map((n) => [named(n), n.at - began])).toEqual([
      ["Session finished: Session a", BURST_QUIET],
      ["A session needs your answer: Session a", 20_000 + BURST_QUIET],
      ["2 sessions finished", BURST_QUIET + PACE],
    ]);
  });

  it("tells a failure at once while finished sessions wait for their summary", async () => {
    const { set } = start([
      session("a", "running"),
      session("b", "running"),
      session("c", "running"),
    ]);
    const began = now();
    set([session("a", "completed"), session("b", "running"), session("c", "running")]);
    await pass(10_000);
    set([
      session("a", "completed"),
      session("b", "completed"),
      session("c", "running"),
    ]);
    await pass(10_000);
    set([session("a", "completed"), session("b", "completed"), session("c", "failed")]);
    await pass(BURST_QUIET);
    set([
      session("a", "completed", "r2"),
      session("b", "completed"),
      session("c", "failed"),
    ]);
    await pass(PACE);
    expect(shown.map((n) => [named(n), n.at - began])).toEqual([
      ["Session finished: Session a", BURST_QUIET],
      ["Session failed: Session c", 20_000 + BURST_QUIET],
      ["2 sessions finished", BURST_QUIET + PACE],
    ]);
  });

  it("names each session once in a summary, however many turns it finished", async () => {
    const ids = ["a", "b", "c"];
    const { set } = start(ids.map((id) => session(id, "running")));
    const turns = (done: Partial<Record<string, number>>) =>
      ids.map((id) =>
        session(id, done[id] ? "completed" : "running", `r${done[id] ?? 0}`),
      );
    set(turns({ a: 1 }));
    await pass(10_000);
    for (const done of [
      { a: 1, b: 1 },
      { a: 1, b: 1, c: 1 },
      { a: 2, b: 1, c: 1 },
      { a: 2, b: 2, c: 1 },
    ]) {
      set(turns(done));
      await pass(10_000);
    }
    await pass(PACE);
    expect(shown.map((n) => [n.title, n.body])).toEqual([
      ["Session finished", "Session a"],
      ["3 sessions finished", "Session b, Session c, Session a"],
    ]);
  });

  it("sums up each held kind on its own", async () => {
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "running")]);
    await pass(10_000);
    set(
      [session("a", "completed"), session("b", "completed")],
      [item("m1"), item("m2")],
    );
    await pass(PACE);
    expect(shown.map((n) => [named(n), n.replaces])).toEqual([
      ["Session finished: Session a", "finished"],
      ["Session finished: Session b", "finished"],
      ["2 new items in the mailbox", "mailbox"],
    ]);
  });

  it("holds a burst that flushes while the summary's permission is read", async () => {
    const { set } = start(["a", "b", "c"].map((id) => session(id, "running")));
    const began = now();
    set([session("a", "completed"), session("b", "running"), session("c", "running")]);
    await pass(10_000);
    set([
      session("a", "completed"),
      session("b", "completed"),
      session("c", "running"),
    ]);
    await pass(PACE - 10_000 + BURST_QUIET - 1);
    holding = true;
    await pass(1);
    set([
      session("a", "completed"),
      session("b", "completed"),
      session("c", "completed"),
    ]);
    await pass(BURST_QUIET);
    holding = false;
    expect(reads).toHaveLength(2);
    reads[1]!();
    await pass(0);
    reads[0]!();
    await pass(0);
    await pass(PACE);
    expect(shown.map((n) => [named(n), n.at - began])).toEqual([
      ["Session finished: Session a", BURST_QUIET],
      ["Session finished: Session b", BURST_QUIET + PACE + BURST_QUIET],
      ["Session finished: Session c", BURST_QUIET + 2 * PACE],
    ]);
  });

  it("lets a late summary cover what arrived after its window ended", async () => {
    const { set } = start(["a", "b", "c"].map((id) => session(id, "running")));
    set([session("a", "completed"), session("b", "running"), session("c", "running")]);
    await pass(10_000);
    set([
      session("a", "completed"),
      session("b", "completed"),
      session("c", "running"),
    ]);
    await pass(10_000);
    holding = true;
    set([
      session("a", "completed"),
      session("b", "completed"),
      session("c", "completed"),
    ]);
    await pass(BURST_QUIET);
    holding = false;
    /* a throttled background window: the clock passes the window's end
       before the summary's timer runs */
    vi.setSystemTime(START + BURST_QUIET + PACE + 1000);
    reads.forEach((answer) => answer());
    await pass(0);
    expect(shown.map(named)).toEqual(["Session finished: Session a"]);
    await pass(PACE);
    expect(shown.map(named)).toEqual([
      "Session finished: Session a",
      "2 sessions finished",
    ]);
  });

  it("tells a session that finished twice in one burst once", async () => {
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed", "r1"), session("b", "running")]);
    await pass(1000);
    set([session("a", "completed", "r2"), session("b", "running")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Session finished: Session a"]);
  });

  it("opens no window with a notice the system refused", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const { set } = start([session("a", "running"), session("b", "running")]);
    refusing = true;
    set([session("a", "completed"), session("b", "running")]);
    await pass(10_000);
    refusing = false;
    set([session("a", "completed"), session("b", "completed")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Session finished: Session b"]);
  });

  it("drops what it held once the window comes to the front", async () => {
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "running")]);
    await pass(10_000);
    set([session("a", "completed"), session("b", "completed")]);
    await pass(BURST_QUIET);
    focused = true;
    back();
    focused = false;
    await pass(PACE);
    expect(shown.map(named)).toEqual(["Session finished: Session a"]);
  });

  it("tells a burst of one kind as one notification", async () => {
    const { set } = start(
      ["a", "b", "c", "d", "e"].map((id) => session(id, "running")),
    );
    const done = (ids: string[]) =>
      ["a", "b", "c", "d", "e"].map((id) =>
        session(id, ids.includes(id) ? "completed" : "running"),
      );
    set(done(["a"]));
    await pass(1000);
    set(done(["a", "b", "c", "d"]));
    await pass(BURST_QUIET);
    expect(shown).toHaveLength(1);
    expect(shown[0]).toMatchObject({
      title: "4 sessions finished",
      body: "Session a, Session b, Session c, and 1 more",
    });
  });

  it("tells a burst that keeps going after a while anyway", async () => {
    const ids = Array.from({ length: 10 }, (_, i) => `s${i}`);
    const { set } = start(ids.map((id) => session(id, "running")));
    for (let i = 0; i < ids.length; i += 1) {
      set(ids.map((id, j) => session(id, j <= i ? "completed" : "running")));
      await pass(BURST_QUIET - 500);
      if (now() - START >= BURST_MOST) break;
    }
    expect(shown.length).toBeGreaterThan(0);
  });

  it("stays quiet while the window is in front, and about the session on screen", async () => {
    const { set, selection } = start([
      session("a", "running"),
      session("b", "running"),
    ]);
    focused = true;
    visible = true;
    set([session("a", "completed"), session("b", "running")]);
    await pass(BURST_QUIET);
    expect(shown).toEqual([]);
    focused = false;
    selection.setState({ nodeDid: NODE, sessionId: "b" });
    set([session("a", "completed"), session("b", "completed")]);
    await pass(BURST_QUIET);
    expect(shown).toEqual([]);
  });

  it("follows each kind's switch", async () => {
    kinds.finished = false;
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "failed")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Session failed: Session b"]);
  });

  it("tells a question and a mailbox item that arrived", async () => {
    const { set } = start([session("a", "running")]);
    set([session("a", "running")], [question("q", "a"), item("m")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual([
      "A session needs your answer: Session a",
      "New in your mailbox: Item m",
    ]);
    /* a question stays beside the others; a mailbox item takes its kind's place */
    expect(shown.map((n) => n.replaces)).toEqual([undefined, "mailbox"]);
  });

  it("opens what a clicked notification is about", async () => {
    const { set } = start([session("a", "running")], true);
    set([session("a", "completed")]);
    await pass(BURST_QUIET);
    shown[0]!.onClick?.();
    expect(opened).toEqual([{ name: "session", sessionId: "a", nodeDid: NODE }]);
  });

  it("opens a clicked notice, one session or a summary, in the view the shell brought forward", async () => {
    const ids = ["a", "b", "c"];
    const { set } = start(
      ids.map((id) => session(id, "running")),
      true,
    );
    set([session("a", "completed"), session("b", "running"), session("c", "running")]);
    await pass(10_000);
    set(ids.map((id) => session(id, "completed")));
    await pass(PACE);
    expect(shown.map((n) => n.title)).toEqual([
      "Session finished",
      "2 sessions finished",
    ]);
    /* main closed out of sight; the person works in another view */
    for (const notice of shown) notice.onClick?.("gents-view-1");
    expect(opened).toEqual([
      { name: "session", sessionId: "a", nodeDid: NODE },
      { name: "sessions" },
    ]);
    expect(openedIn).toEqual(["gents-view-1", "gents-view-1"]);
  });

  it("without click callbacks, offers it when the window comes back soon after, and opens only on Open", async () => {
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "running")]);
    await pass(BURST_QUIET);
    await pass(1000);
    back();
    expect(offered.map(({ title, action }) => ({ title, action }))).toEqual([
      { title: "Session a finished", action: "Open" },
    ]);
    expect(opened).toEqual([]);
    offered[0]!.open();
    expect(opened).toEqual([{ name: "session", sessionId: "a", nodeDid: NODE }]);
    await pass(PACE);
    set([session("a", "completed"), session("b", "completed")]);
    await pass(BURST_QUIET);
    expect(shown).toHaveLength(2);
    await pass(FOLLOW_WITHIN + 1);
    back();
    expect(offered).toHaveLength(1);
    expect(opened).toHaveLength(1);
  });

  it("offers a burst with Show, which opens its list", async () => {
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "completed")]);
    await pass(BURST_QUIET);
    back();
    expect(offered.map(({ title, action }) => ({ title, action }))).toEqual([
      { title: "2 sessions finished", action: "Show" },
    ]);
    offered[0]!.open();
    expect(opened).toEqual([{ name: "sessions" }]);
  });

  it("before the system was asked, offers once when the person is back, and only Turn on asks", async () => {
    permission = "default";
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "running")]);
    await pass(BURST_QUIET);
    expect(shown).toEqual([]);
    expect(asked).toEqual([]);
    back();
    await pass(0);
    expect(asked.map(({ missed }) => missed)).toEqual(["Session a finished"]);
    expect(requested).toBe(0);
    asked[0]!.turnOn();
    await pass(0);
    expect(requested).toBe(1);
    expect(shown.map((n) => n.title)).toEqual(["Notifications are on"]);
    set([session("a", "completed"), session("b", "completed")]);
    await pass(BURST_QUIET);
    back();
    await pass(0);
    expect(asked).toHaveLength(1);
    expect(shown.map((n) => [n.title, n.body])).toEqual([
      [
        "Notifications are on",
        "The app tells you here when a session finishes or needs you.",
      ],
      ["Session finished", "Session b"],
    ]);
    expect(failures).toEqual([]);
  });

  it("says everything missed in the one offer, what needs the person first", async () => {
    permission = "default";
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "running")]);
    await pass(BURST_QUIET);
    set([session("a", "completed"), session("b", "failed")]);
    await pass(BURST_QUIET);
    back();
    await pass(0);
    expect(asked.map(({ missed }) => missed)).toEqual([
      "Session b failed, Session a finished",
    ]);
  });

  it("names a session once in the offer, however many bursts it finished in", async () => {
    permission = "default";
    const { set } = start([session("a", "running")]);
    set([session("a", "completed")]);
    await pass(BURST_QUIET);
    set([session("a", "running", "r2")]);
    set([session("a", "completed", "r2")]);
    await pass(BURST_QUIET);
    back();
    await pass(0);
    expect(asked.map(({ missed }) => missed)).toEqual(["Session a finished"]);
  });

  it("keeps what needs the person first once what was missed passes the cap", async () => {
    permission = "default";
    const many = Array.from({ length: MISSED_KEPT }, (_, n) => `s${n}`);
    const { set } = start([
      session("x", "running"),
      ...many.map((id) => session(id, "running")),
    ]);
    set([session("x", "failed"), ...many.map((id) => session(id, "running"))]);
    await pass(BURST_QUIET);
    set([session("x", "failed"), ...many.map((id) => session(id, "completed"))]);
    await pass(BURST_QUIET);
    back();
    await pass(0);
    expect(asked.map(({ missed }) => missed)).toEqual([
      `Session x failed, ${MISSED_KEPT - 1} sessions finished`,
    ]);
  });

  it("says so in the app when Turn on fails", async () => {
    permission = "default";
    answer = new Error("refused");
    const { set } = start([session("a", "running")]);
    set([session("a", "completed")]);
    await pass(BURST_QUIET);
    back();
    await pass(0);
    asked[0]!.turnOn();
    await pass(0);
    expect(failures).toEqual(["Couldn't turn on notifications: refused"]);
    expect(shown).toEqual([]);
  });

  it("offers at once when the person came back while the permission was read", async () => {
    permission = "default";
    holding = true;
    const { set } = start([session("a", "running")]);
    set([session("a", "completed")]);
    await pass(BURST_QUIET);
    focused = true;
    back();
    reads.forEach((answer) => answer());
    await pass(0);
    expect(asked.map(({ missed }) => missed)).toEqual(["Session a finished"]);
  });

  it("offers in one window only, the others reading that it was offered", async () => {
    permission = "default";
    const first = start([session("a", "running")]);
    const second = start([session("a", "running")]);
    first.set([session("a", "completed")]);
    second.set([session("a", "completed")]);
    await pass(BURST_QUIET);
    first.backHere();
    await pass(0);
    second.backHere();
    await pass(0);
    expect(asked).toHaveLength(1);
  });

  it("offers nothing again once offered, nor once the system said no, and asks nothing", async () => {
    const warn = vi.spyOn(console, "warn");
    permission = "default";
    offeredOnce = true;
    const { set } = start([session("a", "running")]);
    set([session("a", "completed")]);
    await pass(BURST_QUIET);
    back();
    await pass(0);
    permission = "denied";
    offeredOnce = false;
    set([session("a", "completed", "r2")]);
    await pass(BURST_QUIET);
    back();
    await pass(0);
    expect({ shown, asked, requested }).toEqual({ shown: [], asked: [], requested: 0 });
    expect(warn).not.toHaveBeenCalled();
  });

  it("tells and offers nothing from a window that doesn't speak for the fleet", async () => {
    speaks = false;
    const { set } = start([session("a", "running")]);
    set([session("a", "completed")]);
    await pass(BURST_QUIET);
    expect(shown).toEqual([]);
    permission = "default";
    set([session("a", "completed", "r2")]);
    await pass(BURST_QUIET);
    back();
    await pass(0);
    expect({ shown, asked }).toEqual({ shown: [], asked: [] });
  });

  it("tells nothing while another window of the app is in front", async () => {
    otherInFront = true;
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "running")]);
    await pass(BURST_QUIET);
    expect(shown).toEqual([]);
    otherInFront = false;
    set([session("a", "completed"), session("b", "completed")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Session finished: Session b"]);
    set([session("a", "completed", "r2"), session("b", "completed")]);
    await pass(BURST_QUIET);
    /* the summary falls due while the person is in another window */
    otherInFront = true;
    await pass(PACE);
    expect(shown.map(named)).toEqual(["Session finished: Session b"]);
  });

  it("tells a question while a plugin's own window is in front, which shows only its page", async () => {
    pageInFront = true;
    const { set } = start([session("a", "running")]);
    set([session("a", "running")], [question("q", "a")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["A session needs your answer: Session a"]);
  });

  it("keeps its own pace whatever a plugin tells", async () => {
    const { set, pace } = start([session("a", "running")]);
    const notify = createPluginNotifier({
      ...pace,
      enabled: () => true,
      speaks: () => true,
      switchedOn: () => true,
      blocked: async () => false,
      show: () => {},
      offerKind: () => {},
    });
    await notify(
      {
        id: "board",
        name: "Board",
        key: "acme/kit/board",
        kinds: [{ kind: "task", label: "Task" }],
        pack: "acme/kit",
      },
      { kind: "task", title: "New task" },
    );
    await pass(10_000);
    set([session("a", "completed")]);
    await pass(BURST_QUIET);
    expect(shown.map((n) => [n.title, n.at - START])).toEqual([
      ["acme/kit: New task", 0],
      ["Session finished", 10_000 + BURST_QUIET],
    ]);
  });

  it("tells nothing it held once it stops", async () => {
    const { set, stop } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "running")]);
    await pass(10_000);
    set([session("a", "completed"), session("b", "completed")]);
    await pass(BURST_QUIET);
    stop();
    await pass(PACE);
    expect(shown.map(named)).toEqual(["Session finished: Session a"]);
  });

  it("neither tells nor offers where the device has no system notifications", async () => {
    supported = false;
    permission = "default";
    const { set } = start([session("a", "running")]);
    set([session("a", "completed")]);
    await pass(BURST_QUIET);
    back();
    await pass(0);
    expect({ shown, asked, requested }).toEqual({ shown: [], asked: [], requested: 0 });
  });
});

describe("the notification settings", () => {
  /* jsdom has no Notification API; these are a desktop's settings */
  const supported = notifyPlatform.supported;
  beforeEach(() => {
    notifyPlatform.supported = true;
    resetPreferences();
  });
  afterEach(() => {
    vi.restoreAllMocks();
    notifyPlatform.supported = supported;
    act(() => resetPreferences());
  });

  it("switch each kind on this device", async () => {
    const { NotificationsGroup } =
      await import("../src/ui/screens/settings/NotificationsGroup");
    render(<NotificationsGroup />);
    const finished = screen.getByRole("switch", { name: "Finished" });
    expect(finished).toBeChecked();
    fireEvent.click(finished);
    expect(screen.getByRole("switch", { name: "Finished" })).not.toBeChecked();
    act(() => preferences.setNotify("finished", true));
    expect(screen.getByRole("switch", { name: "Finished" })).toBeChecked();
  });

  it("say in place whether the test notification was refused or sent", async () => {
    const { NotificationsGroup } =
      await import("../src/ui/screens/settings/NotificationsGroup");
    vi.spyOn(notifyPlatform, "permission").mockResolvedValue("granted");
    const show = vi
      .spyOn(notifyPlatform, "show")
      .mockRejectedValueOnce(new Error("not allowed"))
      .mockResolvedValueOnce();
    render(<NotificationsGroup />);
    const button = await screen.findByRole("button", {
      name: "Send a test notification",
    });
    await vi.waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    expect(
      await screen.findByText("Couldn't show a notification: not allowed"),
    ).toBeInTheDocument();
    fireEvent.click(button);
    expect(await screen.findByText(/^Sent\./)).toBeInTheDocument();
    expect(show).toHaveBeenCalledTimes(2);
  });

  it("say they couldn't read the system's settings, not that notifications are on", async () => {
    const { NotificationsGroup } =
      await import("../src/ui/screens/settings/NotificationsGroup");
    vi.spyOn(notifyPlatform, "permission").mockRejectedValue(new Error("not allowed"));
    render(<NotificationsGroup />);
    expect(
      await screen.findByText(/couldn't read the system's notification settings/),
    ).toBeInTheDocument();
    expect(screen.queryByText(/tells you about your sessions/)).toBeNull();
    expect(
      screen.getByRole("button", { name: "Send a test notification" }),
    ).toBeDisabled();
  });

  it("never ask the system by being shown, only when the person presses Turn on", async () => {
    const { NotificationsGroup } =
      await import("../src/ui/screens/settings/NotificationsGroup");
    vi.spyOn(notifyPlatform, "permission").mockResolvedValue("default");
    const request = vi.spyOn(notifyPlatform, "request").mockResolvedValue("granted");
    render(<NotificationsGroup />);
    const turnOn = await screen.findByRole("button", { name: "Turn on" });
    expect(request).not.toHaveBeenCalled();
    fireEvent.click(turnOn);
    await vi.waitFor(() =>
      expect(
        screen.getByRole("button", { name: "Send a test notification" }),
      ).toBeEnabled(),
    );
    expect(request).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("button", { name: "Turn on" })).toBeNull();
  });

  it("count Turn on as the offer, even when the system leaves it unanswered", async () => {
    const { NotificationsGroup } =
      await import("../src/ui/screens/settings/NotificationsGroup");
    vi.spyOn(notifyPlatform, "permission").mockResolvedValue("default");
    vi.spyOn(notifyPlatform, "request").mockResolvedValue("default");
    render(<NotificationsGroup />);
    expect(notifyOffered()).toBe(false);
    fireEvent.click(await screen.findByRole("button", { name: "Turn on" }));
    expect(notifyOffered()).toBe(true);
  });

  it("say so where the device has no system notifications", async () => {
    const { NotificationsGroup } =
      await import("../src/ui/screens/settings/NotificationsGroup");
    const request = vi.spyOn(notifyPlatform, "request");
    notifyPlatform.supported = false;
    render(<NotificationsGroup />);
    expect(
      screen.getByText("Notifications aren't available on this device"),
    ).toBeInTheDocument();
    expect(screen.queryByRole("switch", { name: "Finished" })).toBeNull();
    expect(request).not.toHaveBeenCalled();
  });

  it("have their own Settings section for everyone", async () => {
    const { SettingsScreen } =
      await import("../src/ui/screens/settings/SettingsScreen");
    const { renderIn, testApp } = await import("./app-fixture");
    renderIn(testApp(), <SettingsScreen section="notifications" />);
    expect(screen.getByRole("switch", { name: "Finished" })).toBeInTheDocument();
    expect(
      screen.getAllByRole("link", { name: /Notifications/ }).length,
    ).toBeGreaterThan(0);
  });
});

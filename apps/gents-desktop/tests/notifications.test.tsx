import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createStore } from "zustand/vanilla";
import type {
  MailboxItemView,
  QuestionView,
  SessionSummary,
} from "@source-inc/gents-desktop-client";

import { sessionKeyOf, type FleetState, type NodeView } from "../src/hooks/fleetStore";
import { createSessionShownStore } from "../src/hooks/sessionShown";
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
import {
  notifyMinSeconds,
  notifyOffered,
  preferences,
  resetPreferences,
} from "../src/ui/preferences";
import { mailboxSeen, resetMailboxSeen } from "../src/ui/app/mailboxSeen";
import { resetSessionViews, seenMarks } from "../src/ui/app/sessionViews";
import { seenMarkOf } from "../src/ui/lib/seen";
import { questionItem } from "../src/hooks/fleetStore";
import { asked } from "./question-fixture";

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

/* a question put to this reader in session `sessionId` */
const question = (questionId: string, sessionId: string): QuestionView =>
  asked(
    questionId,
    {
      prompt: "Which one?",
      options: [
        { id: "a", label: "A" },
        { id: "b", label: "B" },
      ],
    },
    {
      nodeDid: NODE,
      sessionId,
      requestId: "request",
      askerDid: "default",
      replyAgentDid: "default",
      createdAt: new Date(START + 1000).toISOString(),
    },
  );

type Listed = MailboxItemView | QuestionView;
const isQuestion = (listed: Listed): listed is QuestionView => "questionId" in listed;

/* the node lists its sessions, open mailbox items and the questions put to
   this reader; `listed: false` drops it out of the fleet, and `connection`
   is how its runtime connection reads */
const fleetOf = (
  sessions: SessionSummary[],
  items: Listed[] = [],
  node: { listed?: boolean; connection?: string } = {},
): Pick<
  FleetState,
  "sessions" | "mailboxOf" | "questionsOf" | "nodes" | "sessionsOf"
> => ({
  sessions: Object.fromEntries(sessions.map((s) => [sessionKeyOf(s), s])),
  ...(node.listed === false
    ? { nodes: {}, sessionsOf: {}, mailboxOf: {}, questionsOf: {} }
    : {
        nodes: {
          [NODE]: {
            nodeDid: NODE,
            runtimeConnection: node.connection ?? "connected",
          } as NodeView,
        },
        sessionsOf: { [NODE]: sessions },
        mailboxOf: {
          [NODE]: items.filter(
            (listed): listed is MailboxItemView => !isQuestion(listed),
          ),
        },
        questionsOf: { [NODE]: items.filter(isQuestion) },
      }),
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
      ["mailbox", "Item m", { name: "mailbox" }],
      ["question", "Session a", { name: "session", sessionId: "a", nodeDid: NODE }],
    ]);
    expect(events[1]!.about).toEqual({
      item: { nodeDid: NODE, itemId: "q", question: true },
    });
  });

  it("tells a stored mailbox ask as a mailbox item, never as a question", () => {
    const before = fleetOf([session("a", "running")]);
    const after = fleetOf(
      [session("a", "running")],
      [item("old-ask", { kind: "ask", action: "start_request", sessionId: "a" })],
    );
    expect(changesBetween(before, after, since).map((e) => [e.kind, e.to])).toEqual([
      ["mailbox", { name: "mailbox" }],
    ]);
  });

  it("tells no question that is answered or withdrawn as it is first listed", () => {
    const before = fleetOf([session("a", "running")]);
    const after = fleetOf(
      [session("a", "running")],
      [
        { ...question("q1", "a"), answered: true },
        { ...question("q2", "a"), status: "withdrawn" },
      ],
    );
    expect(changesBetween(before, after, since)).toEqual([]);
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
  /* the shortest finished turn told, in seconds */
  let minimum = 0;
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
  /* the notices the platform can withdraw, and those it was asked to */
  let withdrawable: (n: Notice) => boolean = () => false;
  let withdrawn: string[] = [];
  /* the items their node reports answered, dismissed or expired, and the
     items it was asked about */
  let settledAtNode = new Set<string>();
  let askedNode: string[] = [];
  /* while held, each node's answer waits until the test gives it; while
     failing, each read fails */
  let holdingAnswers = false;
  let answers: (() => void)[] = [];
  let failingReads = false;
  /* the platform throws as it is called, before it returns */
  let throwing = false;
  /* while held, each notice the system takes settles when the test says */
  let heldShows = false;
  let settling: (() => void)[] = [];
  let stops: (() => void)[] = [];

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
    show: (n) => {
      if (throwing) throw new Error("thrown");
      return (async () => {
        if (refusing) throw new Error("refused");
        shown.push({ ...n, at: now() });
        if (heldShows) await new Promise<void>((settle) => settling.push(settle));
        if (withdrawable(n))
          return { withdraw: async () => void withdrawn.push(named(n)) };
      })();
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
    const sessionShown = createSessionShownStore();
    const own: (() => void)[] = [];
    const pace = paceDeps(reportsClicks, own);
    const stop = watchNotifications(
      {
        fleet: fleet as never,
        selection: selection as never,
        sessionShown,
        settledAtNode: async ({ itemId }) => {
          askedNode.push(itemId);
          if (holdingAnswers) await new Promise<void>((give) => answers.push(give));
          if (failingReads) throw new Error("unreachable");
          return settledAtNode.has(itemId);
        },
      },
      {
        ...pace,
        visible: () => visible,
        kinds: () => kinds,
        minimum: () => minimum,
        speaks: () => speaks,
      },
    );
    stops.push(stop);
    const set = (
      sessions: SessionSummary[],
      items: Listed[] = [],
      node: Parameters<typeof fleetOf>[2] = {},
    ) => fleet.setState(fleetOf(sessions, items, node) as FleetState, true);
    /* this window alone comes back to the front */
    const backHere = () => own.forEach((then) => then());
    return { set, selection, sessionShown, stop, backHere, pace };
  };

  /* another window showed the session: this one hears of it only as the
     `storage` event of what that window saved */
  const shownElsewhere = (s: SessionSummary) => {
    const key = "gents-session-views";
    const saved = JSON.parse(localStorage.getItem(key)!) as {
      state: { seen: unknown[] };
    };
    const mark = { session: sessionKeyOf(s), mark: seenMarkOf(s) };
    saved.state.seen = [mark, ...saved.state.seen];
    localStorage.setItem(key, JSON.stringify(saved));
    window.dispatchEvent(new StorageEvent("storage", { key }));
  };
  const shownHere = (s: SessionSummary) =>
    seenMarks.set(sessionKeyOf(s), seenMarkOf(s));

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
    withdrawable = () => false;
    withdrawn = [];
    settledAtNode = new Set();
    askedNode = [];
    holdingAnswers = false;
    answers = [];
    failingReads = false;
    throwing = false;
    heldShows = false;
    settling = [];
    stops = [];
    resetSessionViews();
    resetMailboxSeen();
    kinds = { finished: true, failed: true, question: true, mailbox: true };
    minimum = 0;
  });
  afterEach(() => {
    for (const stop of stops) stop();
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
      ["3 sessions finished", "Session c, Session a, Session b"],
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
      /* the first is not seen yet, so the one in its place names it too */
      ["2 sessions finished", "finished"],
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
      ["2 sessions finished", BURST_QUIET + PACE + BURST_QUIET],
      ["3 sessions finished", BURST_QUIET + 2 * PACE],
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
      "3 sessions finished",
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
    /* the person never heard of the first, so the next names it */
    expect(shown.map(named)).toEqual(["2 sessions finished"]);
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

  it("tells about the selected session while another page shows", async () => {
    const { set, selection, sessionShown } = start([session("a", "running")]);
    visible = true;
    selection.setState({ nodeDid: NODE, sessionId: "a" });
    sessionShown.setState({ shown: false });
    set([session("a", "completed")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Session finished: Session a"]);
  });

  it("follows each kind's switch", async () => {
    kinds.finished = false;
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "failed")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Session failed: Session b"]);
  });

  describe("with a minimum turn length", () => {
    /* a session idle as the watcher starts, then a turn that runs `ms` */
    const ran = async (
      set: (s: SessionSummary[]) => void,
      id: string,
      ms: number,
      end = "completed",
    ) => {
      set([session(id, "running", "r2")]);
      await pass(ms);
      set([session(id, end, "r2")]);
    };

    it("stays quiet about a turn shorter than the minimum, and tells a longer one", async () => {
      minimum = 30;
      const { set } = start([session("a", "completed", "r1")]);
      await ran(set, "a", 10_000);
      await pass(BURST_QUIET);
      expect(shown).toEqual([]);
      set([session("a", "running", "r3")]);
      await pass(40_000);
      set([session("a", "completed", "r3")]);
      await pass(BURST_QUIET);
      expect(shown.map(named)).toEqual(["Session finished: Session a"]);
    });

    it("tells a failure however soon it came", async () => {
      minimum = 30;
      const { set } = start([session("a", "completed", "r1")]);
      await ran(set, "a", 5_000, "failed");
      await pass(BURST_QUIET);
      expect(shown.map(named)).toEqual(["Session failed: Session a"]);
    });

    it("tells a question however soon it came", async () => {
      minimum = 30;
      const { set } = start([session("a", "completed", "r1")]);
      set([session("a", "running", "r2")]);
      await pass(1_000);
      set([session("a", "running", "r2")], [question("q", "a")]);
      await pass(BURST_QUIET);
      expect(shown.map(named)).toEqual(["A session needs your answer: Session a"]);
    });

    it("tells a turn running at startup, and one begun and ended unseen over a stretch longer than the minimum", async () => {
      minimum = 30;
      const { set } = start([session("a", "running"), session("b", "completed", "r1")]);
      await pass(40_000);
      set([session("a", "completed"), session("b", "completed", "r2")]);
      await pass(BURST_QUIET);
      expect(shown.map(named)).toEqual(["2 sessions finished"]);
    });

    it("holds back a turn begun and ended between two views closer than the minimum", async () => {
      minimum = 30;
      const { set } = start([session("b", "completed", "r1")]);
      await pass(1_000);
      set([session("b", "completed", "r2")]);
      await pass(BURST_QUIET);
      expect(shown).toEqual([]);
    });

    it("holds back a turn of exactly the minimum, and tells one a moment longer", async () => {
      minimum = 30;
      const { set } = start([
        session("a", "completed", "r1"),
        session("b", "completed", "r1"),
      ]);
      await ran(set, "a", 30_000);
      await pass(BURST_QUIET);
      expect(shown).toEqual([]);
      set([session("a", "completed", "r2"), session("b", "running", "r2")]);
      await pass(30_001);
      set([session("a", "completed", "r2"), session("b", "completed", "r2")]);
      await pass(BURST_QUIET);
      expect(shown.map(named)).toEqual(["Session finished: Session b"]);
    });

    it("tells a turn first seen after its node was away, however soon it then ended", async () => {
      minimum = 30;
      const { set } = start([session("a", "completed", "r1")]);
      /* the node drops out; its rows stay as they were while a long turn runs */
      set([session("a", "completed", "r1")], [], { connection: "disconnected" });
      await pass(20 * 60_000);
      set([session("a", "running", "r2")]);
      await pass(10_000);
      set([session("a", "completed", "r2")]);
      await pass(BURST_QUIET);
      expect(shown.map(named)).toEqual(["Session finished: Session a"]);
    });

    it("measures work that runs on into a follow-up from where it began", async () => {
      minimum = 30;
      const { set } = start([session("a", "completed", "r1")]);
      set([session("a", "running", "r2")]);
      await pass(10 * 60_000);
      /* the follow-up queued behind r2 is claimed as r2 ends */
      set([session("a", "running", "r3")]);
      await pass(20_000);
      set([session("a", "completed", "r3")]);
      await pass(BURST_QUIET);
      expect(shown.map(named)).toEqual(["Session finished: Session a"]);
    });

    it("tells a turn of a session that first showed up already working", async () => {
      minimum = 30;
      const { set } = start([session("a", "completed", "r1")]);
      /* a session syncing in mid-turn, then one more view before it ends */
      set([session("a", "completed", "r1"), session("b", "running", "r1")]);
      await pass(1_000);
      set([session("a", "completed", "r1"), session("b", "running", "r1")]);
      await pass(1_000);
      set([session("a", "completed", "r1"), session("b", "completed", "r1")]);
      await pass(BURST_QUIET);
      expect(shown.map(named)).toEqual(["Session finished: Session b"]);
    });

    it("tells every finished turn while it is Off", async () => {
      const { set } = start([session("a", "completed", "r1")]);
      await ran(set, "a", 1_000);
      await pass(BURST_QUIET);
      expect(shown.map(named)).toEqual(["Session finished: Session a"]);
    });

    it("never tells a turn it held back, even once the minimum is lowered", async () => {
      minimum = 30;
      const { set } = start([session("a", "completed", "r1")]);
      await ran(set, "a", 10_000);
      minimum = 0;
      /* the same request reads as running and ended again */
      set([session("a", "running", "r2")]);
      set([session("a", "completed", "r2")], [item("m")]);
      await pass(BURST_QUIET);
      expect(shown.map(named)).toEqual(["New in your mailbox: Item m"]);
    });

    it("still drops at tell time a longer turn seen meanwhile", async () => {
      minimum = 30;
      const { set } = start([session("a", "completed", "r1")]);
      await ran(set, "a", 40_000);
      shownElsewhere(session("a", "completed", "r2"));
      await pass(BURST_QUIET);
      expect(shown).toEqual([]);
    });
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
      "3 sessions finished",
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

  it("leaves out of the offer what was seen in another window while the person was away", async () => {
    permission = "default";
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "running")]);
    await pass(BURST_QUIET);
    set([session("a", "completed"), session("b", "completed")]);
    await pass(BURST_QUIET);
    shownElsewhere(session("a", "completed"));
    back();
    await pass(0);
    expect(asked.map(({ missed }) => missed)).toEqual(["Session b finished"]);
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

  it("withdraws a finished notice once another window shows its session", async () => {
    withdrawable = () => true;
    const { set, selection } = start([session("a", "running")]);
    set([session("a", "completed")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Session finished: Session a"]);
    shownElsewhere(session("a", "running"));
    await pass(0);
    expect(withdrawn).toEqual([]);
    shownElsewhere(session("a", "completed"));
    await pass(0);
    expect(withdrawn).toEqual(["Session finished: Session a"]);
    expect(selection.getState().sessionId).toBeNull();
  });

  it("keeps a summary until every session it names was seen, and shows nothing again", async () => {
    withdrawable = () => true;
    const ids = ["a", "b", "c"];
    const { set } = start(ids.map((id) => session(id, "running")));
    set(ids.map((id) => session(id, "completed")));
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["3 sessions finished"]);
    shownHere(session("a", "completed"));
    shownElsewhere(session("b", "completed"));
    await pass(PACE);
    expect(withdrawn).toEqual([]);
    shownHere(session("c", "completed"));
    await pass(PACE);
    expect(withdrawn).toEqual(["3 sessions finished"]);
    expect(shown).toHaveLength(1);
  });

  it("withdraws a question once answered elsewhere, and a mailbox notice once opened", async () => {
    withdrawable = () => true;
    const { set } = start([session("a", "running")]);
    set([session("a", "running")], [question("q", "a"), item("m")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual([
      "A session needs your answer: Session a",
      "New in your mailbox: Item m",
    ]);
    /* the fleet lists only open items: one answered elsewhere leaves it, and
       its node says so */
    settledAtNode.add("q");
    set([session("a", "running")], [item("m")]);
    await pass(0);
    expect(withdrawn).toEqual(["A session needs your answer: Session a"]);
    mailboxSeen.open([item("m")]);
    await pass(0);
    expect(withdrawn).toEqual([
      "A session needs your answer: Session a",
      "New in your mailbox: Item m",
    ]);
  });

  it("withdraws a question's notice once its asker withdrew it, while it is still listed", async () => {
    withdrawable = () => true;
    const { set } = start([session("a", "running")]);
    set([session("a", "running")], [question("q", "a")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["A session needs your answer: Session a"]);
    settledAtNode.add("q");
    set([session("a", "running")], [{ ...question("q", "a"), status: "withdrawn" }]);
    await pass(0);
    expect({ withdrawn, askedNode }).toEqual({
      withdrawn: ["A session needs your answer: Session a"],
      askedNode: ["q"],
    });
  });

  it("keeps an item's notice while its node is gone, refused or empty, and withdraws it once the node lists its mailbox without it", async () => {
    withdrawable = () => true;
    settledAtNode.add("q");
    const { set } = start([session("a", "running")]);
    set([session("a", "running")], [question("q", "a")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["A session needs your answer: Session a"]);
    set([session("a", "running")], [], { listed: false });
    await pass(0);
    set([session("a", "running")], [], { connection: "refused" });
    await pass(0);
    set([], []);
    await pass(0);
    expect({ withdrawn, askedNode }).toEqual({ withdrawn: [], askedNode: [] });
    set([session("a", "running")], []);
    await pass(0);
    expect(withdrawn).toEqual(["A session needs your answer: Session a"]);
  });

  it("keeps an item's notice when it leaves a listed mailbox but its node does not report it settled", async () => {
    withdrawable = () => true;
    const { set } = start([session("a", "running")]);
    set([session("a", "running")], [question("q", "a")]);
    await pass(BURST_QUIET);
    /* read access to the mailbox alone was revoked, or the item's creator
       deleted it: the mailbox reads empty while the node still lists */
    set([session("a", "running")], []);
    await pass(PACE);
    set([session("a", "completed")], []);
    await pass(PACE);
    expect({ withdrawn, askedNode }).toEqual({ withdrawn: [], askedNode: ["q"] });
    /* back in the mailbox, and out again: the node is asked again */
    set([session("a", "completed")], [question("q", "a")]);
    await pass(0);
    settledAtNode.add("q");
    set([session("a", "completed")], []);
    await pass(0);
    expect({ withdrawn, askedNode }).toEqual({
      withdrawn: ["A session needs your answer: Session a"],
      askedNode: ["q", "q"],
    });
  });

  it("tells nothing that was seen already as it is told", async () => {
    withdrawable = () => true;
    const { set } = start([session("a", "running")]);
    set([session("a", "completed")], [question("q", "a")]);
    /* before the burst is told, another window shows the session, and the
       question is answered elsewhere */
    settledAtNode.add("q");
    shownElsewhere(session("a", "completed"));
    set([session("a", "completed")], []);
    await pass(BURST_QUIET);
    expect({ shown, withdrawn }).toEqual({ shown: [], withdrawn: [] });
  });

  it("withdraws a held item settled before its summary once its node answers, after the summary was posted", async () => {
    withdrawable = () => true;
    const { set } = start([session("a", "running")]);
    set([session("a", "completed")]);
    await pass(BURST_QUIET);
    /* an item arrives while the pace window is open, and is held */
    set([session("a", "completed")], [item("m")]);
    await pass(BURST_QUIET);
    /* it is dismissed on another device before the summary, and its node
       answers only once the summary was posted */
    holdingAnswers = true;
    settledAtNode.add("m");
    set([session("a", "completed")], []);
    await pass(PACE);
    expect({ shown: shown.map(named), withdrawn, askedNode }).toEqual({
      shown: ["Session finished: Session a", "New in your mailbox: Item m"],
      withdrawn: [],
      askedNode: ["m"],
    });
    answers.forEach((give) => give());
    await pass(0);
    expect(withdrawn).toEqual(["New in your mailbox: Item m"]);
  });

  it("never lets a read made before an item came back answer for one made after it left again", async () => {
    withdrawable = () => true;
    const { set } = start([session("a", "running")]);
    set([session("a", "running")], [item("m")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["New in your mailbox: Item m"]);
    holdingAnswers = true;
    /* it leaves, comes back open and leaves again while the first read waits */
    set([session("a", "running")], []);
    await pass(0);
    set([session("a", "running")], [item("m")]);
    await pass(0);
    set([session("a", "running")], []);
    await pass(0);
    expect(askedNode).toEqual(["m", "m"]);
    /* the first read answers from before it was settled, the second after */
    answers[0]!();
    await pass(0);
    settledAtNode.add("m");
    answers[1]!();
    await pass(0);
    expect(withdrawn).toEqual(["New in your mailbox: Item m"]);
  });

  it("asks the node again after a read that answered nothing", async () => {
    withdrawable = () => true;
    const { set } = start([session("a", "running")]);
    set([session("a", "running")], [question("q", "a")]);
    await pass(BURST_QUIET);
    /* answered on another device while the read of its node fails */
    settledAtNode.add("q");
    failingReads = true;
    set([session("a", "running")], []);
    await pass(0);
    expect({ withdrawn, askedNode }).toEqual({ withdrawn: [], askedNode: ["q"] });
    failingReads = false;
    set([session("a", "completed")], []);
    await pass(0);
    expect({ withdrawn, askedNode }).toEqual({
      withdrawn: ["A session needs your answer: Session a"],
      askedNode: ["q", "q"],
    });
  });

  it("withdraws a worker's failure once the session that started it was seen", async () => {
    withdrawable = () => true;
    const starter = session("p", "completed", "rp");
    const worker = (turnState: string) =>
      session("w", turnState, "rw", {
        startedBy: { nodeDid: NODE, sessionId: "p", requesterDid: null } as never,
      });
    const { set } = start([starter, worker("running")]);
    set([starter, worker("failed")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Worker failed: Session w"]);
    shownHere(starter);
    await pass(0);
    expect(withdrawn).toEqual(["Worker failed: Session w"]);
  });

  it("tells a worker's failure though its starter was seen before it failed, and withdraws it only after a later look", async () => {
    withdrawable = () => true;
    const starter = session("p", "completed", "rp");
    const worker = (turnState: string) =>
      session("w", turnState, "rw", {
        startedBy: { nodeDid: NODE, sessionId: "p", requesterDid: null } as never,
      });
    const { set } = start([starter, worker("running")]);
    /* the person looked at the starter after its turn ended, before the
       worker failed */
    shownHere(starter);
    set([starter, worker("failed")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Worker failed: Session w"]);
    await pass(PACE);
    expect(withdrawn).toEqual([]);
    /* the failure wakes the starter, and the person looks at it again */
    const woken = session("p", "completed", "rwake");
    set([woken, worker("failed")]);
    shownHere(woken);
    await pass(0);
    expect(withdrawn).toEqual(["Worker failed: Session w"]);
  });

  it("keeps a notice whose replacement the system refused, and withdraws it once seen", async () => {
    withdrawable = () => true;
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "running")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Session finished: Session a"]);
    refusing = true;
    set([session("a", "completed"), session("b", "completed")]);
    await pass(PACE);
    shownHere(session("a", "completed"));
    await pass(0);
    expect(withdrawn).toEqual(["Session finished: Session a"]);
  });

  it("never withdraws a notice that took the place of one seen while it was posted", async () => {
    withdrawable = () => true;
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "running")]);
    await pass(BURST_QUIET);
    set([session("a", "completed"), session("b", "completed")]);
    heldShows = true;
    await pass(PACE);
    expect(shown.map((n) => [named(n), n.replaces])).toEqual([
      ["Session finished: Session a", "finished"],
      ["2 sessions finished", "finished"],
    ]);
    /* the summary is still being posted in the place of the first notice */
    shownHere(session("a", "completed"));
    settling.forEach((settle) => settle());
    await pass(0);
    expect(withdrawn).toEqual([]);
    shownHere(session("b", "completed"));
    await pass(0);
    expect(withdrawn).toEqual(["2 sessions finished"]);
  });

  it("never withdraws on behalf of a notice the system took after another took its place", async () => {
    withdrawable = () => true;
    heldShows = true;
    const { set } = start([session("a", "running"), session("b", "running")]);
    set([session("a", "completed"), session("b", "running")]);
    await pass(BURST_QUIET);
    set([session("a", "completed"), session("b", "completed")]);
    await pass(PACE);
    expect(shown.map(named)).toEqual([
      "Session finished: Session a",
      "2 sessions finished",
    ]);
    settling[0]!();
    await pass(0);
    shownHere(session("a", "completed"));
    await pass(0);
    expect(withdrawn).toEqual([]);
    settling[1]!();
    shownHere(session("b", "completed"));
    await pass(0);
    expect(withdrawn).toEqual(["2 sessions finished"]);
  });

  it("withdraws a notice whose session was seen while it was posted", async () => {
    withdrawable = () => true;
    heldShows = true;
    const { set } = start([session("a", "running")]);
    set([session("a", "completed")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Session finished: Session a"]);
    shownHere(session("a", "completed"));
    settling.forEach((settle) => settle());
    await pass(0);
    expect(withdrawn).toEqual(["Session finished: Session a"]);
  });

  it("settles a place whose post threw before the platform returned", async () => {
    withdrawable = () => true;
    const { set } = start([session("a", "running"), session("b", "running")]);
    throwing = true;
    set([session("a", "completed"), session("b", "running")]);
    await pass(BURST_QUIET);
    throwing = false;
    set([session("a", "completed"), session("b", "completed")]);
    await pass(PACE);
    /* the first post threw, so the next names its session too */
    expect(shown.map(named)).toEqual(["2 sessions finished"]);
    shownHere(session("b", "completed"));
    await pass(0);
    expect(withdrawn).toEqual([]);
    shownHere(session("a", "completed"));
    await pass(0);
    expect(withdrawn).toEqual(["2 sessions finished"]);
  });

  it("withdraws only what the platform can, leaving the rest to the person", async () => {
    withdrawable = (n) => n.title !== "New in your mailbox";
    const { set } = start([session("a", "running")]);
    set([session("a", "running")], [question("q", "a"), item("m")]);
    await pass(BURST_QUIET);
    mailboxSeen.open([questionItem(question("q", "a")), item("m")]);
    await pass(0);
    expect(withdrawn).toEqual(["A session needs your answer: Session a"]);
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

  it("does not resurrect a withdrawn finished session after it starts a new request", async () => {
    withdrawable = () => true;
    const { set } = start([
      session("a", "running", "r1"),
      session("b", "running", "r10"),
    ]);
    set([session("a", "completed", "r1"), session("b", "running", "r10")]);
    await pass(BURST_QUIET);
    expect(shown.map(named)).toEqual(["Session finished: Session a"]);

    shownHere(session("a", "completed", "r1"));
    await pass(0);
    expect(withdrawn).toEqual(["Session finished: Session a"]);

    /* a starts a new request and its seen mark advances to r2 */
    shownHere(session("a", "running", "r2"));
    set([session("a", "running", "r2"), session("b", "completed", "r10")]);
    await pass(PACE);
    expect(shown.map(named)).toEqual([
      "Session finished: Session a",
      "Session finished: Session b",
    ]);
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

  it("choose the shortest finished turn told, Off at first and only while Finished is on", async () => {
    const { NotificationsGroup } =
      await import("../src/ui/screens/settings/NotificationsGroup");
    render(<NotificationsGroup />);
    const minimum = () =>
      screen.getByRole("combobox", { name: "Only after working longer than" });
    expect(minimum()).toHaveTextContent("Off");
    expect(
      screen.getByText(
        "Stays quiet about a session that finished within that time. Failures and questions are always told.",
      ),
    ).toBeInTheDocument();
    const user = userEvent.setup();
    await user.click(minimum());
    expect(
      (await screen.findAllByRole("option")).map((option) => option.textContent),
    ).toEqual(["Off", "30 s", "1 min", "5 min"]);
    await user.click(screen.getByRole("option", { name: "1 min" }));
    expect(notifyMinSeconds()).toBe(60);
    await vi.waitFor(() => expect(minimum()).toHaveTextContent("1 min"));
    expect(minimum()).toBeEnabled();
    fireEvent.click(screen.getByRole("switch", { name: "Finished" }));
    expect(minimum()).toBeDisabled();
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

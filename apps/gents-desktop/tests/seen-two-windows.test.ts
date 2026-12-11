import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type MailboxModule = typeof import("../src/ui/app/mailboxSeen");
type ViewsModule = typeof import("../src/ui/app/sessionViews");

const MAILBOX = "gents-mailbox-seen";
const VIEWS = "gents-session-views";
const NODE = "did:key:node";
const SINCE = "2026-12-01T00:00:00.000Z";

const item = (itemId: string) => ({ nodeDid: NODE, itemId });
const keyOf = (itemId: string) => `${NODE}:${itemId}`;
const session = (id: string) => `${NODE}:${id}` as `${string}:${string}`;
const done = (request: string) => ({ request, done: true });

/* one window's copy of a store: a fresh module over the shared localStorage */
async function windowOf<M>(load: () => Promise<M>): Promise<M> {
  vi.resetModules();
  return load();
}
const mailboxWindow = () =>
  windowOf<MailboxModule>(() => import("../src/ui/app/mailboxSeen"));
const viewsWindow = () =>
  windowOf<ViewsModule>(() => import("../src/ui/app/sessionViews"));

const saved = (key: string) =>
  (
    JSON.parse(localStorage.getItem(key) ?? "null") as {
      state: Record<string, unknown>;
    }
  )?.state;
const hear = (key: string) =>
  window.dispatchEvent(new StorageEvent("storage", { key }));

describe("two windows keeping what this device has seen", () => {
  const resets: (() => void)[] = [];
  beforeEach(() => localStorage.clear());
  /* a window left with what it held would answer the next test's events */
  afterEach(() => {
    for (const reset of resets.splice(0)) reset();
    localStorage.clear();
  });

  async function twoMailboxes() {
    const a = await mailboxWindow();
    a.mailboxSeen.start(SINCE);
    const b = await mailboxWindow();
    resets.push(a.resetMailboxSeen, b.resetMailboxSeen);
    return { a: a.mailboxSeen, b: b.mailboxSeen };
  }

  async function twoViews() {
    const a = await viewsWindow();
    a.seenMarks.start(SINCE);
    const b = await viewsWindow();
    resets.push(a.resetSessionViews, b.resetSessionViews);
    return { a, b };
  }

  it("keeps an item one window opened when another, behind on it, opens one", async () => {
    const { a, b } = await twoMailboxes();
    a.open([item("x")]);
    b.open([item("y")]);
    expect(saved(MAILBOX)?.opened).toEqual([keyOf("y"), keyOf("x")]);
    expect(b.state().opened).toEqual([keyOf("y"), keyOf("x")]);
  });

  it("keeps a session one window saw when another, behind on it, sees one", async () => {
    const { a, b } = await twoViews();
    a.seenMarks.set(session("s1"), done("r1"));
    b.seenMarks.set(session("s2"), done("r2"));
    expect(saved(VIEWS)?.seen).toEqual([
      { session: session("s2"), mark: done("r2") },
      { session: session("s1"), mark: done("r1") },
    ]);
  });

  it("keeps a reading place from dropping a mark another window saved", async () => {
    const { a, b } = await twoViews();
    a.seenMarks.set(session("s1"), done("r1"));
    b.sessionViews.setPlace("s2", { key: "row", offset: 0, sequence: 1 });
    expect(saved(VIEWS)?.seen).toEqual([{ session: session("s1"), mark: done("r1") }]);
  });

  it("keeps a mark one window forgot forgotten when another, behind on it, saves", async () => {
    const { a, b } = await twoViews();
    a.seenMarks.set(session("s1"), done("r1"));
    const c = await viewsWindow();
    resets.push(c.resetSessionViews);
    expect(c.seenMarks.of(session("s1"))).toEqual(done("r1"));
    a.seenMarks.forget(session("s1"));
    c.seenMarks.set(session("s2"), done("r2"));
    expect(saved(VIEWS)?.seen).toEqual([{ session: session("s2"), mark: done("r2") }]);
    hear(VIEWS);
    for (const views of [a, b, c]) expect(views.seenMarks.of(session("s1"))).toBeNull();
  });

  it("saves back an item a lagging save dropped once it hears that save", async () => {
    const { a } = await twoMailboxes();
    a.open([item("x")]);
    /* another window's save from a read that lagged the open */
    localStorage.setItem(
      MAILBOX,
      JSON.stringify({ state: { opened: [keyOf("y")], since: SINCE }, version: 1 }),
    );
    hear(MAILBOX);
    expect(a.state().opened).toEqual([keyOf("y"), keyOf("x")]);
    expect(saved(MAILBOX)?.opened).toEqual([keyOf("y"), keyOf("x")]);
  });

  it("keeps both windows' new items at the cap, cutting storage's oldest to fit", async () => {
    const full = Array.from({ length: 500 }, (_, n) => `old${n}`);
    localStorage.setItem(
      MAILBOX,
      JSON.stringify({ state: { opened: full.map(keyOf), since: SINCE }, version: 1 }),
    );
    const { a, b } = await twoMailboxes();
    a.open([item("x")]);
    b.open([item("y")]);
    const opened = saved(MAILBOX)?.opened as string[];
    expect(opened).toHaveLength(500);
    expect(opened.slice(0, 3)).toEqual([keyOf("y"), keyOf("x"), keyOf("old0")]);
    /* hearing that save at the cap saves nothing back */
    const before = localStorage.getItem(MAILBOX);
    hear(MAILBOX);
    expect(localStorage.getItem(MAILBOX)).toBe(before);
    expect(a.state().opened).toEqual(opened);
  });
});

describe("a window whose storage refuses its saves", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    localStorage.clear();
  });

  const refuse = () =>
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
  const unavailable = () =>
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => null);

  for (const [name, broken] of [
    ["full", () => refuse()],
    ["unavailable", () => (refuse(), unavailable())],
  ] as const)
    it(`keeps what it saw and opened for the run when storage is ${name}`, async () => {
      const views = await viewsWindow();
      const mailbox = await mailboxWindow();
      views.seenMarks.start(SINCE);
      mailbox.mailboxSeen.start(SINCE);
      broken();
      views.seenMarks.set(session("s1"), done("r1"));
      views.seenMarks.set(session("s2"), done("r2"));
      views.sessionViews.setPlace("s1", { key: "row", offset: 0, sequence: 1 });
      mailbox.mailboxSeen.open([item("x")]);
      mailbox.mailboxSeen.open([item("y")]);
      expect(views.seenMarks.of(session("s1"))).toEqual(done("r1"));
      expect(views.seenMarks.of(session("s2"))).toEqual(done("r2"));
      expect(views.sessionViews.placeOf("s1")).toEqual({
        key: "row",
        offset: 0,
        sequence: 1,
      });
      expect(mailbox.mailboxSeen.state().opened).toEqual([keyOf("y"), keyOf("x")]);
      views.resetSessionViews();
      mailbox.resetMailboxSeen();
    });
});

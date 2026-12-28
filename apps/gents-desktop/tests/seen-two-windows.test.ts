import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type ViewsModule = typeof import("../src/ui/app/sessionViews");

const VIEWS = "gents-session-views";
const NODE = "did:key:node";
const SINCE = "2026-12-01T00:00:00.000Z";

const session = (id: string) => `${NODE}:${id}` as `${string}:${string}`;
const done = (request: string) => ({ request, done: true });

/* one window's copy of a store: a fresh module over the shared localStorage */
async function windowOf<M>(load: () => Promise<M>): Promise<M> {
  vi.resetModules();
  return load();
}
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

  async function twoViews() {
    const a = await viewsWindow();
    a.seenMarks.start(SINCE);
    const b = await viewsWindow();
    resets.push(a.resetSessionViews, b.resetSessionViews);
    return { a, b };
  }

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
    it(`keeps what it saw for the run when storage is ${name}`, async () => {
      const views = await viewsWindow();
      views.seenMarks.start(SINCE);
      broken();
      views.seenMarks.set(session("s1"), done("r1"));
      views.seenMarks.set(session("s2"), done("r2"));
      views.sessionViews.setPlace("s1", { key: "row", offset: 0, sequence: 1 });
      expect(views.seenMarks.of(session("s1"))).toEqual(done("r1"));
      expect(views.seenMarks.of(session("s2"))).toEqual(done("r2"));
      expect(views.sessionViews.placeOf("s1")).toEqual({
        key: "row",
        offset: 0,
        sequence: 1,
      });
      views.resetSessionViews();
    });
});

/* The owner's own writes must not read as the reader's motion, and a
   foot target the browser already refused is not rewritten. The fake
   scroller clamps a write to a real maximum a fraction below the scroll
   range, as WebKit does at 125%: the setter keeps whole CSS px, so the
   browser reads back one px short. */
import { act, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { holdRow } from "../src/ui/lib/scroll";
import type {
  ReaderPlace,
  useTranscriptList as UseTranscriptList,
} from "../src/ui/lib/transcriptList";

const SAFARI =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15";
const CHROME =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

type Entry = { key: string };
const entries: Entry[] = [{ key: "a" }, { key: "b" }, { key: "c" }];
/* every row is 20 px tall, so row "b" sits at content position 20 */
const ROW_PX = 20;

/* the case 3 and case 7 literals: the scroller's writes on the tree before
   the change. Case 3 must pass unchanged after it. */
const CASE3_SETS: number[] = [600, 610, 620, 630, 631, 641];
const CASE7_SETS: number[] = [600, 610, 620, 630, 640, 650];

let useTranscriptList: typeof UseTranscriptList;

/* the module's DEFERS_WRITES is fixed when it loads: the user agent is set,
   the module registry reset, and only then is the module imported */
async function loadHook(userAgent: string) {
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue(userAgent);
  vi.resetModules();
  ({ useTranscriptList } = await import("../src/ui/lib/transcriptList"));
}

/* a scroller whose scrollHeight and clientHeight are whole, and whose real
   maximum is `shortBy` below their difference. `floor` keeps whole px only */
function fakeScroller(opts: { shortBy: number; floor: boolean }) {
  const el = document.createElement("div");
  const fake = {
    el,
    sets: [] as number[],
    events: 0,
    stored: 0,
    scrollHeight: 1000,
    clientHeight: 400,
    dropWrites: false,
  };
  const realMax = () => fake.scrollHeight - fake.clientHeight - opts.shortBy;
  Object.defineProperty(el, "scrollHeight", {
    get: () => fake.scrollHeight,
    configurable: true,
  });
  Object.defineProperty(el, "clientHeight", {
    get: () => fake.clientHeight,
    configurable: true,
  });
  Object.defineProperty(el, "scrollTop", {
    configurable: true,
    get: () => fake.stored,
    set: (value: number) => {
      fake.sets.push(value);
      if (fake.dropWrites) return;
      const before = fake.stored;
      const clamped = Math.min(value, realMax());
      fake.stored = opts.floor ? Math.floor(clamped) : clamped;
      /* the browser reports a scroll after the write, at a later step */
      if (fake.stored !== before)
        queueMicrotask(() => el.dispatchEvent(new Event("scroll")));
    },
  });
  /* the list's own scrollToIndex is never used here; the jsdom polyfill would
     write scrollTop for it, which is not the owner's write, so it is stubbed */
  Object.defineProperty(el, "scrollTo", { value: () => {}, configurable: true });
  el.addEventListener("scroll", () => {
    fake.events += 1;
  });
  return fake;
}

type Fake = ReturnType<typeof fakeScroller>;

/* rows keep their content positions: a row's place is its index times its
   height, less the view's scrollTop, as in a real layout */
function rowsAtTheirPlaces(fake: Fake) {
  return vi
    .spyOn(HTMLElement.prototype, "getBoundingClientRect")
    .mockImplementation(function (this: HTMLElement) {
      const index = entries.findIndex((entry) => entry.key === this.dataset.rowKey);
      const top = index < 0 ? 0 : index * ROW_PX - fake.stored;
      const height = index < 0 ? 0 : ROW_PX;
      return {
        top,
        bottom: top + height,
        left: 0,
        right: 0,
        width: 0,
        height,
        x: 0,
        y: top,
        toJSON() {
          return this;
        },
      } as DOMRect;
    });
}

/* the offset that puts row "b" at `target` */
const offsetFor = (target: number) => ROW_PX - target;

function mountHarness(fake: Fake) {
  const handle: { goTo: ((place: ReaderPlace) => void) | null } = { goTo: null };
  function Harness() {
    const list = useTranscriptList<Entry>({
      scroller: fake.el,
      subject: "session",
      entries,
      keyOf: (entry) => entry.key,
      estimateOf: () => ROW_PX,
      sentTurn: null,
      anchorSentTurn: false,
      tookSentTurn: () => {},
      turnWorks: () => false,
      turns: [],
    });
    handle.goTo = list.goTo;
    return (
      <div data-testid="list" {...list.listProps}>
        {list.items.map((item) => (
          <div
            key={entries[item.index]!.key}
            {...list.attributes(item.index, item.start)}
          >
            {entries[item.index]!.key}
          </div>
        ))}
      </div>
    );
  }
  return { Harness, handle };
}

/* the list's carry: the margin the owner sets on the content while the view
   is moved by the reader's fling */
const carriedBy = () =>
  document.querySelector<HTMLElement>("[data-testid='list']")!.style.marginTop;

describe("transcript list zoom follow (WebKit, DEFERS_WRITES)", () => {
  let now = 0;

  beforeEach(async () => {
    now = 0;
    await loadHook(SAFARI);
    vi.spyOn(performance, "now").mockImplementation(() => now);
    vi.useFakeTimers({
      toFake: [
        "setTimeout",
        "clearTimeout",
        "requestAnimationFrame",
        "cancelAnimationFrame",
      ],
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("keeps estimates through unrelated commits but rekeys a changed transcript", () => {
    const fake = fakeScroller({ shortBy: 0, floor: false });
    Object.defineProperty(fake.el, "offsetHeight", { get: () => fake.clientHeight });
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(
      function (this: HTMLElement) {
        return new DOMRect(0, 0, 390, this.dataset.rowKey ? ROW_PX : 0);
      },
    );
    const keyOf = (row: Entry) => row.key;
    const estimateOf = vi.fn(() => ROW_PX);
    const rows = Array.from({ length: 600 }, (_, i) => ({ key: String(i) }));
    function List({ items }: { items: Entry[] }) {
      const list = useTranscriptList<Entry>({
        scroller: fake.el,
        subject: "session",
        entries: items,
        keyOf,
        estimateOf,
        sentTurn: null,
        anchorSentTurn: false,
        tookSentTurn: () => {},
        turnWorks: () => false,
        turns: [],
      });
      return (
        <div {...list.listProps}>
          {list.items.map((row) => (
            <div
              key={items[row.index]!.key}
              {...list.attributes(row.index, row.start)}
            />
          ))}
        </div>
      );
    }
    const mounted = render(<List items={rows} />);
    expect(estimateOf).toHaveBeenCalled();
    expect(mounted.container.querySelectorAll("[data-row-key]").length).toBeLessThan(
      60,
    );
    estimateOf.mockClear();
    for (let i = 0; i < 50; i++) mounted.rerender(<List items={rows} />);
    expect(estimateOf).not.toHaveBeenCalled();
    mounted.rerender(<List items={[{ key: "new" }, ...rows]} />);
    expect(estimateOf).toHaveBeenCalled();
    mounted.unmount();
  });

  /* renders the owner on `fake`, and lets its landing finish by frames alone:
     the clock does not move, so the owner's own write is as recent as it was
     when made; returns the handle and a re-run of the owner */
  async function mount(fake: Fake) {
    rowsAtTheirPlaces(fake);
    const { Harness, handle } = mountHarness(fake);
    let rerender: () => void = () => {};
    await act(async () => {
      const result = render(<Harness />);
      rerender = () => result.rerender(<Harness />);
    });
    for (let i = 0; i < 40; i += 1) {
      vi.advanceTimersByTime(16);
      await act(async () => {
        rerender();
      });
    }
    return { handle, rerender };
  }

  /* time passes; every step re-runs the owner through a commit, as the list
     does after each layout */
  async function rest(rerender: () => void, ms = 1000) {
    for (let i = 0; i < 8; i += 1) {
      now += ms / 8;
      vi.advanceTimersByTime(ms / 8);
      await act(async () => {
        rerender();
      });
    }
  }

  /* grows the list by `px`; the owner's write, if any, is made before any
     scroll listener runs */
  function grow(fake: Fake, rerender: () => void, px: number) {
    const before = fake.events;
    act(() => {
      fake.scrollHeight += px;
      rerender();
    });
    expect(fake.events).toBe(before);
  }

  it("harness: following writes the foot on mount", async () => {
    const fake = fakeScroller({ shortBy: 0.4, floor: true });
    await mount(fake);
    expect(fake.sets[0]).toBe(600);
    expect(fake.stored).toBe(599);
    expect(fake.el.dataset.following).toBe("true");
  });

  it("1: a clamped foot write does not make the owner carry the next growth", async () => {
    const fake = fakeScroller({ shortBy: 0.4, floor: true });
    const { rerender } = await mount(fake);
    grow(fake, rerender, 10);
    expect(carriedBy()).toBe("");
    await rest(rerender);
    expect(fake.sets).toEqual([600, 610]);
  });

  it("2: five growths give one write each, with no repeated value", async () => {
    const fake = fakeScroller({ shortBy: 0.4, floor: true });
    const { rerender } = await mount(fake);
    for (let i = 0; i < 5; i += 1) {
      grow(fake, rerender, 10);
      await rest(rerender, 200);
    }
    expect(fake.sets).toEqual([600, 610, 620, 630, 640, 650]);
  });

  it("3: at zoom 1 each growth, including 1 px, is one write to the new foot", async () => {
    const fake = fakeScroller({ shortBy: 0, floor: true });
    const { rerender } = await mount(fake);
    for (const px of [10, 10, 10, 1, 10]) {
      grow(fake, rerender, px);
      await rest(rerender, 200);
    }
    expect(fake.sets).toEqual(CASE3_SETS);
  });

  /* the reader's wheel comes first, as in a browser; the scroll it causes is
     then judged as the reader's move (the wheel-led exit, not the scroll) */
  it("4: the reader's wheel up ends following, and its scroll is the reader's move", async () => {
    const fake = fakeScroller({ shortBy: 0.4, floor: true });
    const { rerender } = await mount(fake);
    grow(fake, rerender, 10);
    await rest(rerender);
    act(() => {
      fake.el.dispatchEvent(Object.assign(new Event("wheel"), { deltaY: -40 }));
      fake.stored = fake.stored - 2;
      fake.el.dispatchEvent(new Event("scroll"));
    });
    await rest(rerender);
    expect(fake.el.dataset.following).toBe("false");
  });

  /* a bare scroll up from the foot, with no input, is not the reader leaving:
     the view at the foot keeps following */
  it("4b: a scroll with no input from the foot keeps following", async () => {
    const fake = fakeScroller({ shortBy: 0.4, floor: true });
    const { rerender } = await mount(fake);
    grow(fake, rerender, 10);
    await rest(rerender);
    act(() => {
      fake.stored = fake.stored - 2;
      fake.el.dispatchEvent(new Event("scroll"));
    });
    await rest(rerender);
    expect(fake.el.dataset.following).toBe("true");
  });

  /* a 1 px growth at the fractional max: the new foot differs from the last
     asked value, so the owner writes it and is not skipped as refused */
  it("2b: a 1 px growth at the fractional max writes the new foot", async () => {
    const fake = fakeScroller({ shortBy: 0.4, floor: true });
    const { rerender } = await mount(fake);
    grow(fake, rerender, 1);
    expect(carriedBy()).toBe("");
    await rest(rerender);
    expect(fake.sets).toEqual([600, 601]);
    expect(fake.stored).toBe(600);
  });

  it("5: a dropped write is written again, and no reader motion is flagged", async () => {
    const fake = fakeScroller({ shortBy: 0.4, floor: true });
    const { rerender } = await mount(fake);
    fake.dropWrites = true;
    grow(fake, rerender, 10);
    expect(carriedBy()).toBe("");
    await rest(rerender);
    fake.dropWrites = false;
    await rest(rerender);
    expect(fake.el.dataset.following).toBe("true");
    expect(carriedBy()).toBe("");
    expect(fake.sets[fake.sets.length - 1]).toBe(610);
    expect(fake.sets.filter((value) => value === 610).length).toBeGreaterThanOrEqual(2);
  });

  it("6a: read mode at the foot does not rewrite a value the browser refused", async () => {
    const fake = fakeScroller({ shortBy: 0.4, floor: true });
    const { handle, rerender } = await mount(fake);
    await rest(rerender);
    /* the held row's target is the foot: next === max */
    await act(async () => {
      handle.goTo!({ key: "b", offset: offsetFor(600) });
    });
    await rest(rerender);
    expect(fake.el.dataset.following).toBe("false");
    expect(fake.sets).toEqual([600]);
  });

  it("6b: read mode at the foot writes a different target that the browser kept 1 px less", async () => {
    const fake = fakeScroller({ shortBy: 0.4, floor: true });
    const { handle, rerender } = await mount(fake);
    await rest(rerender);
    /* asks 598, then 599 (the browser keeps 1 px less than the foot), then
       the foot 600: the last value asked (599) is not the foot, so the write
       is made even though the view sits 1 px short */
    for (const target of [598, 599, 600]) {
      await act(async () => {
        handle.goTo!({ key: "b", offset: offsetFor(target) });
      });
      await rest(rerender);
    }
    expect(fake.sets.slice(0, 4)).toEqual([600, 598, 599, 600]);
  });
});

describe("transcript list zoom follow (Chromium, fractional scrollTop)", () => {
  let now = 0;

  beforeEach(async () => {
    now = 0;
    await loadHook(CHROME);
    vi.spyOn(performance, "now").mockImplementation(() => now);
    vi.useFakeTimers({
      toFake: [
        "setTimeout",
        "clearTimeout",
        "requestAnimationFrame",
        "cancelAnimationFrame",
      ],
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("7: the same growth script writes what it wrote before the change", async () => {
    const fake = fakeScroller({ shortBy: 0.4, floor: false });
    rowsAtTheirPlaces(fake);
    const { Harness } = mountHarness(fake);
    let rerender: () => void = () => {};
    await act(async () => {
      const result = render(<Harness />);
      rerender = () => result.rerender(<Harness />);
    });
    for (let i = 0; i < 5; i += 1) {
      act(() => {
        fake.scrollHeight += 10;
        rerender();
      });
      for (let frame = 0; frame < 8; frame += 1) {
        now += 25;
        vi.advanceTimersByTime(25);
        await act(async () => {
          rerender();
        });
      }
    }
    expect(fake.sets).toEqual(CASE7_SETS);
  });
});

describe("a row with something stuck to the view in it", () => {
  beforeEach(async () => {
    await loadHook(CHROME);
    vi.spyOn(performance, "now").mockReturnValue(0);
    vi.useFakeTimers({
      toFake: [
        "setTimeout",
        "clearTimeout",
        "requestAnimationFrame",
        "cancelAnimationFrame",
      ],
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  /* the rows are drawn inside the scroller, so what a row asks reaches it */
  async function mountIn(fake: Fake, laidOut: boolean) {
    rowsAtTheirPlaces(fake);
    function List() {
      const list = useTranscriptList<Entry>({
        scroller: fake.el,
        subject: "session",
        entries,
        keyOf: (entry) => entry.key,
        estimateOf: () => ROW_PX,
        sentTurn: null,
        anchorSentTurn: false,
        tookSentTurn: () => {},
        turnWorks: () => false,
        turns: [],
      });
      return (
        <div {...list.listProps}>
          {list.items.map((item) => (
            <div
              key={entries[item.index]!.key}
              {...list.attributes(item.index, item.start, laidOut)}
            />
          ))}
        </div>
      );
    }
    await act(async () => {
      render(<List />, { container: fake.el });
    });
    return fake.el.querySelector<HTMLElement>("[data-row-key='b']")!;
  }

  it("rests a held row lower by as much as its stuck header asks", async () => {
    const fake = fakeScroller({ shortBy: 0, floor: false });
    const row = await mountIn(fake, false);
    act(() => holdRow(row));
    expect(fake.sets).toEqual([600]);
    act(() => holdRow(row, 120));
    expect(fake.sets).toEqual([600, 480]);
  });

  it("places a laid-out row by its top, with no transform", async () => {
    const moved = await mountIn(fakeScroller({ shortBy: 0, floor: false }), false);
    expect(moved.style.top).toBe("0px");
    expect(moved.style.transform).toBe(`translateY(${ROW_PX}px)`);
    const laidOut = await mountIn(fakeScroller({ shortBy: 0, floor: false }), true);
    expect(laidOut.style.top).toBe(`${ROW_PX}px`);
    expect(laidOut.style.transform).toBe("");
  });
});

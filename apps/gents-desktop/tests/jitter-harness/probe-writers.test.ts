/* The recorder's write capture: the four ways a script moves the scroller (the
   scrollTop setter, scrollTo, scrollBy, scrollIntoView). The recorder
   runs in jsdom here, in-process, with no browser: the scroll methods are fakes that
   store the offset directly, so each real write is recorded once, and the setter is
   the recorder's own. Every capture has a must-fire case and a must-not-fire case.

   The legacy `caller` field keeps its old names and default ("browser"), so earlier
   recordings read the same. The new `writer` field carries the named writers. */

import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";

import { installRecorderInPage, VIEWPORT } from "./probe";

type Rec = {
  frames: Array<Record<string, unknown>>;
  events: Array<Record<string, unknown>>;
};
type Stored = { _st?: number };

const recorder = () => (window as unknown as { __jitterProbe: Rec }).__jitterProbe;
const writes = () => recorder().events.filter((e) => e.type === "write");
const slot = (el: Element) =>
  el.closest<HTMLElement>('[data-slot="scroll-area-viewport"]');
const store = (el: Element, top: number) => {
  (el as unknown as Stored)._st = top;
};

const rafQueue: FrameRequestCallback[] = [];
const hadProp = { value: undefined as PropertyDescriptor | undefined };
const savedMethods: Record<string, unknown> = {};

beforeAll(() => {
  hadProp.value = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop");
  /* a plain stored offset: the real getter and setter jsdom would otherwise lack */
  Object.defineProperty(Element.prototype, "scrollTop", {
    configurable: true,
    get(this: Element) {
      return (this as unknown as Stored)._st ?? 0;
    },
    set(this: Element, value: number) {
      store(this, value);
    },
  });
  for (const name of ["scrollTo", "scrollBy", "scrollIntoView"]) {
    savedMethods[name] = (HTMLElement.prototype as unknown as Record<string, unknown>)[
      name
    ];
  }
  /* fakes that write the stored offset, never the scrollTop property (that would be
     recorded as a setter write too) */
  HTMLElement.prototype.scrollTo = function (
    this: HTMLElement,
    a?: unknown,
    b?: unknown,
  ) {
    const top = typeof a === "object" && a !== null ? (a as { top?: number }).top : b;
    if (typeof top === "number") store(this, Math.max(0, top));
  };
  HTMLElement.prototype.scrollBy = function (
    this: HTMLElement,
    a?: unknown,
    b?: unknown,
  ) {
    const dy = typeof a === "object" && a !== null ? (a as { top?: number }).top : b;
    if (typeof dy === "number") store(this, Math.max(0, (this.scrollTop ?? 0) + dy));
  };
  /* the row's scroll: the viewport jumps to 200, as a row scrolled into view would */
  HTMLElement.prototype.scrollIntoView = function (this: HTMLElement) {
    const viewport = slot(this);
    if (viewport) store(viewport, 200);
  };
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
    rafQueue.push(cb);
    return rafQueue.length;
  });
});

afterAll(() => {
  if (hadProp.value)
    Object.defineProperty(Element.prototype, "scrollTop", hadProp.value);
  for (const [name, value] of Object.entries(savedMethods)) {
    (HTMLElement.prototype as unknown as Record<string, unknown>)[name] = value;
  }
  vi.unstubAllGlobals();
});

/** a fresh transcript scroller with two rows and an element outside it, recorder installed */
function mount(): { scroller: HTMLElement; row: HTMLElement; outside: HTMLElement } {
  rafQueue.length = 0;
  document.body.innerHTML =
    '<div data-slot="scroll-area-viewport" data-following="true">' +
    '<div data-row-key="r0"></div><div data-row-key="r1"></div></div>' +
    '<div id="outside"></div>';
  const scroller = document.querySelector<HTMLElement>(VIEWPORT)!;
  installRecorderInPage({ viewport: VIEWPORT, rects: false });
  return {
    scroller,
    row: scroller.querySelector<HTMLElement>('[data-row-key="r1"]')!,
    outside: document.getElementById("outside")!,
  };
}

describe("recorder: write capture (scrollTop setter, scrollTo, scrollBy, scrollIntoView)", () => {
  it("must fire: a scrollTo({top}) from an unnamed call is one scrollTo write, unattributed, caller browser", () => {
    const { scroller } = mount();
    scroller.scrollTo({ top: 120 });
    const [w] = writes();
    expect(writes()).toHaveLength(1);
    expect(w).toMatchObject({
      kind: "scrollTo",
      from: 0,
      to: 120,
      writer: "unattributed",
      caller: "browser",
    });
  });

  it("must fire: scrollBy({top}) is a write to from + the delta; scrollTo(x, y) takes y", () => {
    const { scroller } = mount();
    scroller.scrollTo({ top: 120 });
    scroller.scrollBy({ top: 30 });
    scroller.scrollTo(0, 64);
    const [a, b, c] = writes();
    expect(a).toMatchObject({ kind: "scrollTo", to: 120 });
    expect(b).toMatchObject({ kind: "scrollBy", from: 120, to: 150 });
    expect(c).toMatchObject({ kind: "scrollTo", from: 150, to: 64 });
  });

  it("must fire: scrollIntoView on a row that moves the viewport is a write from before to after", () => {
    const { row } = mount();
    row.scrollIntoView();
    const [w] = writes();
    expect(writes()).toHaveLength(1);
    expect(w).toMatchObject({ kind: "scrollIntoView", from: 0, to: 200 });
  });

  it("must fire: the scrollTop setter is still recorded, kind setter, with its writer", () => {
    const { scroller } = mount();
    scroller.scrollTop = 30;
    expect(writes()).toHaveLength(1);
    expect(writes()[0]).toMatchObject({
      kind: "setter",
      from: 0,
      to: 30,
      back: 30,
      writer: "unattributed",
      caller: "browser",
    });
  });

  it("must not fire: a scrollTo with no vertical target (left only) is not a write", () => {
    const { scroller } = mount();
    scroller.scrollTo({ left: 10 } as ScrollToOptions);
    expect(writes()).toHaveLength(0);
  });

  it("must not fire: scrollTo on an element that is not the transcript scroller is not recorded", () => {
    const { outside } = mount();
    outside.scrollTo({ top: 50 });
    expect(writes()).toHaveLength(0);
  });

  it("must not fire: scrollIntoView on an element outside the scroller is not recorded", () => {
    const { outside } = mount();
    outside.scrollIntoView();
    expect(writes()).toHaveLength(0);
  });

  it("must not fire: a scrollIntoView that leaves the viewport where it was is not a write", () => {
    const { scroller, row } = mount();
    store(scroller, 200);
    row.scrollIntoView();
    expect(writes()).toHaveLength(0);
  });

  it("attributes by the named writer in the stack: reconcile, and the owner write (transcriptList)", () => {
    const { scroller } = mount();
    function reconcile(el: HTMLElement) {
      el.scrollTo({ top: 40 });
    }
    function transcriptListWrite(el: HTMLElement) {
      el.scrollTo({ top: 80 });
    }
    reconcile(scroller);
    transcriptListWrite(scroller);
    const [a, b] = writes();
    /* the legacy caller keeps its old names: reconcile is one of them */
    expect(a).toMatchObject({ writer: "reconcile", caller: "reconcile" });
    /* the owner write is a named writer but not a legacy caller, so caller stays browser */
    expect(b).toMatchObject({ writer: "owner-write", caller: "browser" });
  });

  it("the back1 read-back is filled at the next frame sample", () => {
    const { scroller } = mount();
    scroller.scrollTo({ top: 100 });
    expect(writes()[0].back1).toBeUndefined();
    rafQueue.shift()?.(0);
    expect(writes()[0].back1).toBe(100);
  });
});

describe("recorder: liveChars per frame (the live row's character count)", () => {
  it("must fire: a live row of five characters records liveChars 5, the same value as liveLen", () => {
    const { scroller } = mount();
    const live = document.createElement("div");
    live.setAttribute("data-testid", "live-assistant");
    live.textContent = "hello";
    scroller.appendChild(live);
    rafQueue.shift()?.(0);
    expect(recorder().frames[0]).toMatchObject({ liveChars: 5, liveLen: 5 });
  });

  it("must not fire: with no live row, liveChars is null, not zero", () => {
    mount();
    rafQueue.shift()?.(0);
    expect(recorder().frames[0].liveChars).toBeNull();
  });
});

describe("recorder: clientWidth per frame (input to the idle scenario S2's scrollbar exclusion)", () => {
  it("must fire: each frame records the scroller's clientWidth, so a change between frames is visible", () => {
    const { scroller } = mount();
    let width = 800;
    Object.defineProperty(scroller, "clientWidth", {
      configurable: true,
      get: () => width,
    });
    rafQueue.shift()?.(0);
    width = 785;
    rafQueue.shift()?.(0);
    const frames = recorder().frames;
    expect(frames[0].clientWidth).toBe(800);
    expect(frames[1].clientWidth).toBe(785);
  });

  it("must not fire: a steady clientWidth records the same value in every frame", () => {
    const { scroller } = mount();
    Object.defineProperty(scroller, "clientWidth", {
      configurable: true,
      get: () => 800,
    });
    rafQueue.shift()?.(0);
    rafQueue.shift()?.(0);
    const frames = recorder().frames;
    expect(frames[0].clientWidth).toBe(800);
    expect(frames[1].clientWidth).toBe(800);
  });
});

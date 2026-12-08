/* Self-check 5 (the harness's own unit tests): the bounce analyser on canned logs. Node only, no browser.
   Lives under tests/jitter-harness/ so Playwright (testDir tests/playwright) never
   loads it; the vitest include pattern for tests/ picks it up. */

import { describe, expect, it } from "vitest";

import {
  analyseRun,
  diffAt,
  findBounces,
  findReversals,
  growthClasses,
  isLayoutInput,
  revealPassOff,
  revealPassOn,
  type Frame,
  type Move,
  type Options,
  type RunEvent,
} from "./analyze";

const base = (over: Partial<Options> = {}): Options => ({
  mode: "follow",
  windowStartT: 0,
  windowEndT: 100_000,
  build: "dev",
  rects: true,
  ...over,
});

const frame = (i: number, t: number, over: Partial<Frame> = {}): Frame => ({
  i,
  t,
  dt: 16,
  liveH: null,
  liveTop: null,
  liveInView: false,
  liveLen: null,
  targetLen: 0,
  top: 0,
  height: 1000,
  clientHeight: 400,
  following: true,
  landing: false,
  hidden: 0,
  rows: [],
  rowCount: 0,
  dupHeads: 0,
  heldKey: null,
  heldY: null,
  mutLive: 0,
  mutOther: 0,
  streamed: 0,
  ...over,
});

/** one anchor row at a given offset per frame; its row is always the nearest to the middle */
function anchorFrames(offsets: Array<[t: number, offset: number]>): Frame[] {
  return offsets.map(([t, offset], i) =>
    frame(i, t, { rows: [["anchor", offset, 40]], rowCount: 1 }),
  );
}

const moveList = (pairs: Array<[t: number, dy: number]>): Move[] =>
  pairs.map(([t, dy], i) => ({ i, t, dy, key: "anchor" }));

type Input = Extract<RunEvent, { type: "input" }>;
const input = (over: Partial<Input> & Pick<Input, "kind" | "t">): Input => ({
  type: "input",
  i: 1,
  trusted: true,
  setup: false,
  ...over,
});

describe("analyser: bounces", () => {
  it("counts a known 4 px down-up bounce at both windows", () => {
    const frames = anchorFrames([
      [0, 100],
      [50, 96],
      [100, 100],
    ]);
    const analysis = analyseRun(frames, [], base());
    expect(analysis.bounces["200"]).toHaveLength(1);
    expect(analysis.bounces["200"][0]).toMatchObject({ firstPx: -4, returnPx: 4 });
    expect(analysis.bounces["1000"]).toHaveLength(1);
  });

  it("does not count a steady growth staircase as a bounce", () => {
    const frames = anchorFrames(
      Array.from({ length: 10 }, (_, k) => [k * 16, 200 - k * 3] as [number, number]),
    );
    const analysis = analyseRun(frames, [], base());
    expect(analysis.bounces["200"]).toHaveLength(0);
    expect(analysis.bounces["1000"]).toHaveLength(0);
  });

  it("does not count the same bounce when a wheel event falls in its window", () => {
    const frames = anchorFrames([
      [0, 100],
      [50, 96],
      [100, 100],
    ]);
    const events: RunEvent[] = [input({ kind: "wheel", t: 75, deltaY: -120 })];
    expect(analyseRun(frames, events, base()).bounces["200"]).toHaveLength(0);
  });

  it("counts the bounce when only a zero-movement mousemove falls in its window", () => {
    const frames = anchorFrames([
      [0, 100],
      [50, 96],
      [100, 100],
    ]);
    const events: RunEvent[] = [
      input({ kind: "mousemove", t: 75, movementX: 0, movementY: 0 }),
    ];
    expect(analyseRun(frames, events, base()).bounces["200"]).toHaveLength(1);
  });

  it("counts the bounce when the paired zero-movement pointermove falls in its window (WebKit sends it with the mousemove)", () => {
    const frames = anchorFrames([
      [0, 100],
      [50, 96],
      [100, 100],
    ]);
    const events: RunEvent[] = [
      input({ kind: "pointermove", t: 74, movementX: 0, movementY: 0 }),
      input({ kind: "mousemove", t: 75, movementX: 0, movementY: 0 }),
    ];
    const analysis = analyseRun(frames, events, base());
    expect(analysis.bounces["200"]).toHaveLength(1);
    expect(analysis.inputsInWindow).toBe(0);
    expect(analysis.layoutMoves).toBe(2);
  });

  it("a pointermove with real movement still cancels the bounce", () => {
    const frames = anchorFrames([
      [0, 100],
      [50, 96],
      [100, 100],
    ]);
    const events: RunEvent[] = [
      input({ kind: "pointermove", t: 75, movementX: 3, movementY: 1 }),
    ];
    expect(analyseRun(frames, events, base()).bounces["200"]).toHaveLength(0);
  });

  it("counts a 400 ms shrink then return at 1,000 ms but not at 200 ms", () => {
    const frames = [
      frame(0, 0, { liveH: 100, liveInView: true, liveTop: 200 }),
      frame(1, 16, { liveH: 96, liveInView: true, liveTop: 200, liveSnippet: "x" }),
      frame(2, 416, { liveH: 100, liveInView: true, liveTop: 200 }),
    ];
    const analysis = analyseRun(frames, [], base());
    expect(analysis.liveBounces["200"]).toHaveLength(0);
    expect(analysis.liveBounces["1000"]).toHaveLength(1);
  });

  it("reports a +20 then -3 reversal, which the original rule does not count", () => {
    const frames = anchorFrames([
      [0, 100],
      [16, 120],
      [66, 117],
    ]);
    const analysis = analyseRun(frames, [], base());
    expect(analysis.bounces["200"]).toHaveLength(0);
    expect(analysis.bounces["1000"]).toHaveLength(0);
    expect(analysis.reversals).toHaveLength(1);
    expect(analysis.reversals[0]).toMatchObject({ px: -3, trendPx: 20 });
  });

  it("the reversal rule uses the trend, not the bounce rule", () => {
    const reversals = findReversals(
      moveList([
        [0, 20],
        [66, -3],
      ]),
      [],
    );
    expect(reversals).toHaveLength(1);
    expect(
      findBounces(
        moveList([
          [0, 20],
          [66, -3],
        ]),
        1000,
        [],
      ),
    ).toHaveLength(0);
  });
});

describe("analyser: input classification", () => {
  it("wheel, key and touch are always input", () => {
    expect(isLayoutInput(input({ kind: "wheel", t: 0 }))).toBe(false);
    expect(isLayoutInput(input({ kind: "keydown", t: 0 }))).toBe(false);
    expect(isLayoutInput(input({ kind: "touchmove", t: 0 }))).toBe(false);
  });

  it("zero-movement mousemove and pointermove are layout; moving ones are input", () => {
    expect(
      isLayoutInput(input({ kind: "mousemove", t: 0, movementX: 0, movementY: 0 })),
    ).toBe(true);
    expect(
      isLayoutInput(input({ kind: "pointermove", t: 0, movementX: 0, movementY: 0 })),
    ).toBe(true);
    expect(
      isLayoutInput(input({ kind: "pointermove", t: 0, movementX: 0, movementY: 2 })),
    ).toBe(false);
    expect(
      isLayoutInput(input({ kind: "mousemove", t: 0, movementX: 1, movementY: 0 })),
    ).toBe(false);
  });
});

describe("analyser: shrink snippet names the end of the row", () => {
  it("diffAt shows the tails, not the head, with both lengths", () => {
    const head = "x".repeat(200);
    const before = head + "the reveal word";
    const after = head + "the reveal";
    const text = diffAt(before, after, { before: 300, after: 290 });
    expect(text).toContain("before tail");
    expect(text).toContain("the reveal word");
    expect(text).toContain("after tail");
    expect(text).toContain("(len 300 -> 290)");
  });

  it("a shrink's shrinkAt carries the end-of-row text", () => {
    const frames = [
      frame(0, 0, { liveH: 100, liveLen: 500, liveSnippet: "…end of para. The" }),
      frame(1, 16, { liveH: 76, liveLen: 480, liveSnippet: "…end of para." }),
    ];
    const shrink = analyseRun(frames, [], base()).liveShrinks[0];
    expect(shrink.shrinkAt).toContain("end of para.");
    expect(shrink.shrinkAt).toContain("(len 500 -> 480)");
  });
});

describe("analyser: reveal versus delivery (self-check 3 pass rules)", () => {
  it("counts 1 char per frame with no delivery as reveal-driven", () => {
    const frames = Array.from({ length: 10 }, (_, k) =>
      frame(k, k * 16, { liveLen: 100 + k }),
    );
    const report = growthClasses(frames, [], 0, 1e9);
    expect(report.growthFrames).toBe(9);
    expect(report.revealDriven).toBe(9);
    expect(report.deliveryDriven).toBe(0);
  });

  it("growth with a store update in the 2 frames before is delivery-driven", () => {
    const frames = Array.from({ length: 6 }, (_, k) =>
      frame(k, k * 16, { liveLen: k < 5 ? 100 : 105 }),
    );
    const events: RunEvent[] = [
      { type: "store", i: 4, t: frames[4].t, sent: "x", total: 1, tokenKind: "token" },
    ];
    const report = growthClasses(frames, events, 0, 1e9);
    expect(report.deliveryDriven).toBe(1);
    expect(report.revealDriven).toBe(0);
  });

  it("settle: a row that keeps changing 4 frames after a delivery reports 4", () => {
    const lengths = [100, 101, 102, 103, 104, 104, 104, 104];
    const frames = lengths.map((len, k) => frame(k, k * 16, { liveLen: len }));
    const events: RunEvent[] = [
      { type: "store", i: 0, t: frames[0].t, sent: "x", total: 1, tokenKind: "token" },
    ];
    expect(growthClasses(frames, events, 0, 1e9).maxSettleFrames).toBe(4);
  });

  it("settle: a row that is steady right after a delivery reports 1 frame", () => {
    const lengths = [100, 100, 100, 105, 105, 105, 105];
    const frames = lengths.map((len, k) => frame(k, k * 16, { liveLen: len }));
    const events: RunEvent[] = [
      { type: "store", i: 2, t: frames[2].t, sent: "x", total: 1, tokenKind: "token" },
    ];
    const report = growthClasses(frames, events, 0, 1e9);
    expect(report.maxSettleFrames).toBe(1);
    expect(report.revealDriven).toBe(0);
  });

  it("reduced motion ON passes with no reveal growth and a 2-frame settle", () => {
    const report = {
      growthFrames: 3,
      deliveryDriven: 3,
      revealDriven: 0,
      maxSettleFrames: 2,
      settledDeliveries: 3,
    };
    expect(revealPassOn(report, true)).toBe(true);
  });

  it("reduced motion ON fails with more than one reveal-driven frame, a slow settle, or unmatched media", () => {
    expect(
      revealPassOn(
        {
          growthFrames: 5,
          deliveryDriven: 0,
          revealDriven: 5,
          maxSettleFrames: 0,
          settledDeliveries: 1,
        },
        true,
      ),
    ).toBe(false);
    expect(
      revealPassOn(
        {
          growthFrames: 1,
          deliveryDriven: 1,
          revealDriven: 0,
          maxSettleFrames: 4,
          settledDeliveries: 1,
        },
        true,
      ),
    ).toBe(false);
    expect(
      revealPassOn(
        {
          growthFrames: 0,
          deliveryDriven: 0,
          revealDriven: 0,
          maxSettleFrames: 0,
          settledDeliveries: 0,
        },
        false,
      ),
    ).toBe(false);
  });

  it("reduced motion OFF passes only with the media query unmatched and at least 10 reveal frames", () => {
    const many = {
      growthFrames: 12,
      deliveryDriven: 0,
      revealDriven: 12,
      maxSettleFrames: null,
      settledDeliveries: 0,
    };
    const few = {
      growthFrames: 3,
      deliveryDriven: 0,
      revealDriven: 3,
      maxSettleFrames: null,
      settledDeliveries: 0,
    };
    expect(revealPassOff(many, false)).toBe(true);
    expect(revealPassOff(few, false)).toBe(false);
    expect(revealPassOff(many, true)).toBe(false);
  });
});

describe("analyser: long frames", () => {
  it("flags a frame above the floor and 2.5 times the median", () => {
    const frames = Array.from({ length: 12 }, (_, k) =>
      frame(k, k * 16, { dt: k === 6 ? 200 : 16 }),
    );
    expect(analyseRun(frames, [], base()).longFrames).toBe(1);
  });
});

describe("analyser: follow mode", () => {
  it("re-picks the anchor when it leaves the drawn range, with no false jump", () => {
    /* k1 is the anchor (nearest the middle) until it leaves the drawn range at
       frame 5; k2 is drawn from frame 4 at the same offset, so its movement is
       zero and the re-pick is not a jump */
    const frames: Frame[] = [
      frame(0, 0, { rows: [["k1", 180, 40]], rowCount: 1 }),
      frame(1, 16, { rows: [["k1", 180, 40]], rowCount: 1 }),
      frame(2, 32, { rows: [["k1", 180, 40]], rowCount: 1 }),
      frame(3, 48, { rows: [["k1", 180, 40]], rowCount: 1 }),
      frame(4, 64, {
        rows: [
          ["k1", 180, 40],
          ["k2", 220, 40],
        ],
        rowCount: 2,
      }),
      frame(5, 80, { rows: [["k2", 220, 40]], rowCount: 1 }),
      frame(6, 96, { rows: [["k2", 220, 40]], rowCount: 1 }),
    ];
    const analysis = analyseRun(frames, [], base());
    expect(analysis.anchorRepicks).toBe(1);
    expect(analysis.bounces["200"]).toHaveLength(0);
    expect(analysis.bounces["1000"]).toHaveLength(0);
  });
});

/* The device-pixel checks (a) to (g) (defined in analyze.ts). Canned frames, Node only,
   no browser. Every check has a positive case that fires and a "must not fire" partner.
   Kept apart from analyze.test.ts, which covers the bounce analysis. */

import { describe, expect, it } from "vitest";

import {
  analyseDevicePixels,
  analyseRun,
  classifyMove,
  countShimmers,
  deviceUnit,
  findBounces,
  judgeWholeList,
  largestCluster,
  type DrawnRow,
  type Frame,
  type Move,
  type Options,
  type RunEvent,
} from "./analyze";
import { N_PX } from "./thresholds";

const base = (over: Partial<Options> = {}): Options => ({
  mode: "follow",
  windowStartT: 0,
  windowEndT: 100_000,
  build: "dev",
  rects: true,
  ...over,
});

/** a frame with the device-pixel fields filled: maxTop 500 unless overridden */
const hf = (i: number, t: number, over: Partial<Frame> = {}): Frame => ({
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
  maxTop: 500,
  ...over,
});

/** four drawn rows of 40 px, at content positions 0, 40, 80, 120, seen at scrollTop `top`;
    `shift` moves the whole block (a content change, not a scroll) */
const rowsAt = (top: number, shift = 0, ty = 0): DrawnRow[] =>
  [0, 1, 2, 3].map((k) => [`r${k}`, k * 40 - top + shift, 40, ty]);

const write = (
  i: number,
  t: number,
  to: number,
  over: Partial<Extract<RunEvent, { type: "write" }>> = {},
): RunEvent => ({
  type: "write",
  i,
  t,
  from: to,
  to,
  caller: "reconcile",
  stack: "",
  ...over,
});

describe("device-pixel checks: device units and move classes", () => {
  it("one device pixel is 1/DSF: 0.8 CSS px at 1.25, 0.5 at 2", () => {
    expect(deviceUnit(1.25)).toBeCloseTo(0.8);
    expect(deviceUnit(2)).toBeCloseTo(0.5);
  });

  it("a 0.8 px move at DSF 1.25 is one device pixel; a 0.3 px move at DSF 2 is sub-device-pixel", () => {
    expect(classifyMove(0.8, 1.25)).toBe("devicePx");
    expect(classifyMove(0.3, 2)).toBe("sub");
  });

  it("must not fire: a 0.02 px move is noise, a 0.05 px move is below the counted size, and a 0.8 px move at DSF 2 is large", () => {
    expect(classifyMove(0.02, 2)).toBe("noise");
    expect(classifyMove(0.05, 2)).toBe("below");
    expect(classifyMove(0.8, 2)).toBe("large");
  });

  it("N_PX stays 2, so a 0.8 px move is still not a bounce (run-2 lists unchanged)", () => {
    expect(N_PX).toBe(2);
    const moves: Move[] = [
      { i: 1, t: 0, dy: -0.8, key: "a" },
      { i: 2, t: 50, dy: 0.8, key: "a" },
    ];
    expect(findBounces(moves, 200, [])).toHaveLength(0);
    const big: Move[] = [
      { i: 1, t: 0, dy: -4, key: "a" },
      { i: 2, t: 50, dy: 4, key: "a" },
    ];
    expect(findBounces(big, 200, [])).toHaveLength(1);
  });
});

describe("check (a): the judged rule (a dominant cluster of stable rows)", () => {
  it("a frame with only 2 shared stable rows is unjudged; a single row is unjudged", () => {
    expect(
      judgeWholeList([
        { key: "a", v: -2 },
        { key: "b", v: -2 },
      ]).judged,
    ).toBe(false);
    expect(judgeWholeList([{ key: "a", v: -2 }]).judged).toBe(false);
  });

  it("3 of 4 rows moving together, with one outlier, is still judged", () => {
    const j = judgeWholeList([
      { key: "a", v: -20 },
      { key: "b", v: -20 },
      { key: "c", v: -20 },
      { key: "d", v: 5 },
    ]);
    expect(j.judged).toBe(true);
    expect(j.size).toBe(3);
    expect(j.centre).toBeCloseTo(-20);
  });

  it("must not fire: 2 of 4 rows moving together is not a dominant cluster", () => {
    const j = judgeWholeList([
      { key: "a", v: -20 },
      { key: "b", v: -20 },
      { key: "c", v: 5 },
      { key: "d", v: 9 },
    ]);
    expect(j.judged).toBe(false);
    expect(
      largestCluster([
        { key: "a", v: 1 },
        { key: "b", v: 9 },
      ]).keys,
    ).toHaveLength(1);
  });
});

describe('check (a): whole-list moves and "explained"', () => {
  it("snap case: a 0.8 px common move with a recorded write and maxTop unchanged gives exactly 1 unexplained event", () => {
    const frames = [
      hf(0, 0, { top: 100, rows: rowsAt(100) }),
      hf(1, 16, { top: 100.8, rows: rowsAt(100.8) }),
      hf(2, 32, { top: 100.8, rows: rowsAt(100.8) }),
    ];
    const events = [write(1, 16, 100.8)];
    const a = analyseDevicePixels(frames, events, base({ dsf: 1.25 })).wholeList;
    expect(a.unexplained.total).toBe(1);
    expect(a.unexplained.devicePx).toBe(1);
    expect(a.unexplainedOnWriteFrames).toBe(1);
  });

  it("must not fire: the same 0.8 px common move is explained when scrollTop moved as far as maxTop", () => {
    const frames = [
      hf(0, 0, { top: 100, maxTop: 500, rows: rowsAt(100) }),
      hf(1, 16, { top: 100.8, maxTop: 500.8, rows: rowsAt(100.8) }),
    ];
    const a = analyseDevicePixels(
      frames,
      [write(1, 16, 100.8)],
      base({ dsf: 1.25 }),
    ).wholeList;
    expect(a.unexplained.total).toBe(0);
    expect(a.explained.total).toBe(1);
  });

  it("scrollTop 0.8 px short of the maxTop move is one unexplained event", () => {
    const frames = [
      hf(0, 0, { top: 100, maxTop: 500, rows: rowsAt(100) }),
      hf(1, 16, { top: 119.2, maxTop: 520, rows: rowsAt(119.2) }),
    ];
    expect(
      analyseDevicePixels(frames, [write(1, 16, 119.2)], base({ dsf: 1.25 })).wholeList
        .unexplained.total,
    ).toBe(1);
  });

  it("must not fire: legitimate follow growth (every row moves, top moves as far as maxTop) gives 0 unexplained", () => {
    const frames = [
      hf(0, 0, { top: 100, maxTop: 500, rows: rowsAt(100) }),
      hf(1, 16, { top: 120, maxTop: 520, rows: rowsAt(120) }),
    ];
    expect(
      analyseDevicePixels(frames, [write(1, 16, 120)], base({ dsf: 1.25 })).wholeList
        .unexplained.total,
    ).toBe(0);
  });

  it("a cluster with one outlier row still gives a whole-list event", () => {
    const frames = [
      hf(0, 0, {
        top: 100,
        rows: [
          ["r0", 0, 40],
          ["r1", 40, 40],
          ["r2", 80, 40],
          ["r3", 120, 40],
        ],
      }),
      hf(1, 16, {
        top: 100.8,
        rows: [
          ["r0", -0.8, 40],
          ["r1", 39.2, 40],
          ["r2", 79.2, 40],
          ["r3", 125, 40],
        ],
      }),
    ];
    const a = analyseDevicePixels(
      frames,
      [write(1, 16, 100.8)],
      base({ dsf: 1.25 }),
    ).wholeList;
    expect(a.unexplained.total).toBe(1);
  });

  it("must not fire: two outlier rows out of four leave no dominant cluster, so no event", () => {
    const frames = [
      hf(0, 0, {
        top: 100,
        rows: [
          ["r0", 0, 40],
          ["r1", 40, 40],
          ["r2", 80, 40],
          ["r3", 120, 40],
        ],
      }),
      hf(1, 16, {
        top: 100.8,
        rows: [
          ["r0", -0.8, 40],
          ["r1", 39.2, 40],
          ["r2", 85, 40],
          ["r3", 125, 40],
        ],
      }),
    ];
    const res = analyseDevicePixels(frames, [write(1, 16, 100.8)], base({ dsf: 1.25 }));
    expect(res.wholeList.unexplained.total).toBe(0);
    expect(res.eligibleFrames).toBe(1);
    expect(res.judgedShare).toBe(0);
    expect(res.inconclusive).toBe(true);
  });

  it("read mode: a held row whose content position is unchanged is explained", () => {
    const frames = [
      hf(0, 0, { top: 100, rows: rowsAt(100) }),
      hf(1, 16, { top: 110, rows: rowsAt(110) }),
    ];
    const res = analyseDevicePixels(
      frames,
      [],
      base({ mode: "read", heldKey: "r0", dsf: 1.25 }),
    );
    expect(res.wholeList.unexplained.total).toBe(0);
    expect(res.wholeList.explained.total).toBe(1);
    expect(res.scroll.backwardSteps).toBe(0);
  });

  it("must not fire: in read mode a whole-list move with scrollTop unchanged moves the held row's content", () => {
    const frames = [
      hf(0, 0, { top: 100, rows: rowsAt(100) }),
      hf(1, 16, { top: 100, rows: rowsAt(100, -10) }),
    ];
    expect(
      analyseDevicePixels(frames, [], base({ mode: "read", heldKey: "r0", dsf: 1.25 }))
        .wholeList.unexplained.total,
    ).toBe(1);
  });

  it("the end-of-reply swap frame is excluded and counted", () => {
    const frames = [
      hf(0, 0, { top: 100, rows: rowsAt(100) }),
      hf(1, 16, { top: 100.8, rows: rowsAt(100.8) }),
    ];
    const swap = analyseDevicePixels(frames, [], base({ dsf: 1.25, endReplyT: 16 }));
    expect(swap.excluded.swap).toBe(1);
    expect(swap.wholeList.unexplained.total).toBe(0);
  });

  it("must not fire: the same frame with no swap marker is counted", () => {
    const frames = [
      hf(0, 0, { top: 100, rows: rowsAt(100) }),
      hf(1, 16, { top: 100.8, rows: rowsAt(100.8) }),
    ];
    expect(
      analyseDevicePixels(frames, [], base({ dsf: 1.25 })).wholeList.unexplained.total,
    ).toBe(1);
  });

  it("clamping (maxTop falls with the scroll) is reported as clamped, not unexplained or unrecorded", () => {
    const frames = [
      hf(0, 0, { top: 500, maxTop: 500, rows: rowsAt(500) }),
      hf(1, 16, { top: 480, maxTop: 480, rows: rowsAt(480) }),
    ];
    const res = analyseDevicePixels(frames, [], base({ dsf: 1.25 }));
    expect(res.wholeList.clamped).toBe(1);
    expect(res.wholeList.unexplained.total).toBe(0);
    expect(res.scroll.unrecordedMoves).toBe(0);
  });

  it("must not fire: the same scroll with maxTop unchanged is unexplained, not clamping", () => {
    const frames = [
      hf(0, 0, { top: 500, maxTop: 500, rows: rowsAt(500) }),
      hf(1, 16, { top: 480, maxTop: 500, rows: rowsAt(480) }),
    ];
    const res = analyseDevicePixels(frames, [], base({ dsf: 1.25 }));
    expect(res.wholeList.clamped).toBe(0);
    expect(res.wholeList.unexplained.total).toBe(1);
  });
});

describe("check (b): content-space shift and the list-offset half", () => {
  it("a transform on the content block moves the rect half, not the m42 half", () => {
    const frames = [
      hf(0, 0, { top: 100, rows: rowsAt(100, 0, 0) }),
      hf(1, 16, { top: 100, rows: rowsAt(100, 0.5, 0) }),
    ];
    const c = analyseDevicePixels(frames, [], base({ dsf: 1.25 })).contentShift;
    expect(c.rectEvents).toBe(1);
    expect(c.listOffsetEvents).toBe(0);
  });

  it("must not fire: with nothing moved, neither half fires", () => {
    const frames = [
      hf(0, 0, { top: 100, rows: rowsAt(100, 0, 0) }),
      hf(1, 16, { top: 100, rows: rowsAt(100, 0, 0) }),
    ];
    const c = analyseDevicePixels(frames, [], base({ dsf: 1.25 })).contentShift;
    expect(c.rectEvents).toBe(0);
    expect(c.listOffsetEvents).toBe(0);
  });

  it("a transform on the rows' own wrapper moves both halves: a list-offset event", () => {
    const frames = [
      hf(0, 0, { top: 100, rows: rowsAt(100, 0, 0) }),
      hf(1, 16, { top: 100, rows: rowsAt(100, 0.5, 0.5) }),
    ];
    const c = analyseDevicePixels(frames, [], base({ dsf: 1.25 })).contentShift;
    expect(c.rectEvents).toBe(1);
    expect(c.listOffsetEvents).toBe(1);
  });

  it("must not fire: a translateY change below the m42 noise floor is not a list-offset event", () => {
    const frames = [
      hf(0, 0, { top: 100, rows: rowsAt(100, 0, 0) }),
      hf(1, 16, { top: 100, rows: rowsAt(100, 0, 0.01) }),
    ];
    expect(
      analyseDevicePixels(frames, [], base({ dsf: 1.25 })).contentShift
        .listOffsetEvents,
    ).toBe(0);
  });
});

describe("check (c): scroll with no content change, follow residual, backward steps", () => {
  const idleFrames = (dTop: number) => [
    hf(0, 0, { top: 100, rows: rowsAt(100) }),
    hf(1, 16, { top: 100 + dTop, rows: rowsAt(100 + dTop) }),
  ];

  it("idle: a scrollTop move with no height change and no input is an idle event", () => {
    const res = analyseDevicePixels(idleFrames(0.5), [], base({ dsf: 1.25 }));
    expect(res.scroll.idleEvents).toBe(1);
  });

  it("must not fire: an idle control with no scrollTop move gives 0 idle events", () => {
    expect(
      analyseDevicePixels(idleFrames(0), [], base({ dsf: 1.25 })).scroll.idleEvents,
    ).toBe(0);
  });

  it("the swap frame is excluded from the idle must-be-0", () => {
    expect(
      analyseDevicePixels(idleFrames(0.5), [], base({ dsf: 1.25, endReplyT: 16 }))
        .scroll.idleEvents,
    ).toBe(0);
  });

  it("follow residual: scrollTop 0.8 short of the follow target is recorded in the distribution", () => {
    const frames = [
      hf(0, 0, { top: 100, maxTop: 500, rows: rowsAt(100) }),
      hf(1, 16, { top: 120, maxTop: 520, rows: rowsAt(120) }),
      hf(2, 32, { top: 139.2, maxTop: 540, rows: rowsAt(139.2) }),
    ];
    const r = analyseDevicePixels(
      frames,
      [write(1, 16, 120), write(2, 32, 139.2)],
      base({ dsf: 1.25, followFloor: 0.3 }),
    ).scroll.followResidual;
    expect(r).not.toBeNull();
    expect(r?.maxAbs).toBeCloseTo(0.8);
    /* residuals are 0 and -0.8; minus the 0.3 floor the worst is |-0.8 - 0.3| */
    expect(r?.maxAbsMinusFloor).toBeCloseTo(1.1);
  });

  it("a backward step: scrollTop falls while maxTop did not", () => {
    const frames = [
      hf(0, 0, { top: 100, maxTop: 500, rows: rowsAt(100) }),
      hf(1, 16, { top: 95, maxTop: 500, rows: rowsAt(95) }),
    ];
    expect(
      analyseDevicePixels(frames, [write(1, 16, 95)], base({ dsf: 1.25 })).scroll
        .backwardSteps,
    ).toBe(1);
  });

  it("must not fire: a fall that is a clamp (maxTop fell too) is not a backward step", () => {
    const frames = [
      hf(0, 0, { top: 100, maxTop: 500, rows: rowsAt(100) }),
      hf(1, 16, { top: 95, maxTop: 495, rows: rowsAt(95) }),
    ];
    expect(
      analyseDevicePixels(frames, [write(1, 16, 95)], base({ dsf: 1.25 })).scroll
        .backwardSteps,
    ).toBe(0);
  });

  it("unrecorded movement: a top change with no write in its frame", () => {
    expect(
      analyseDevicePixels(idleFrames(0.5), [], base({ dsf: 1.25 })).scroll
        .unrecordedMoves,
    ).toBe(1);
  });

  it("must not fire: the same top change with a recorded write is not unrecorded", () => {
    expect(
      analyseDevicePixels(idleFrames(0.5), [write(1, 16, 100.5)], base({ dsf: 1.25 }))
        .scroll.unrecordedMoves,
    ).toBe(0);
  });
});

describe("check (d): write read-back and ping-pong", () => {
  const frames = [hf(0, 0, { top: 100, rows: rowsAt(100) })];

  it("a write read back 0.8 px short is snapped and big", () => {
    const w = write(0, 10, 100, { back: 99.2, back1: 99.2 });
    const res = analyseDevicePixels(frames, [w], base({ dsf: 1.25 })).writes;
    expect(res.snapped).toBe(1);
    expect(res.big).toBe(1);
    expect(res.maxAbsDiff).toBeCloseTo(0.8);
  });

  it("must not fire: a write read back exactly is not snapped", () => {
    const w = write(0, 10, 100, { back: 100, back1: 100 });
    const res = analyseDevicePixels(frames, [w], base({ dsf: 1.25 })).writes;
    expect(res.snapped).toBe(0);
    expect(res.big).toBe(0);
  });

  it('writes are counted by writer; the legacy "browser" caller is named unattributed', () => {
    const res = analyseDevicePixels(
      frames,
      [
        write(0, 10, 100, { caller: "browser" }),
        write(0, 20, 100, { writer: "scroll.ts" }),
      ],
      base({ dsf: 1.25 }),
    ).writes;
    expect(res.byWriter).toEqual({ unattributed: 1, "scroll.ts": 1 });
  });

  it("ping-pong: writes alternating up and down by 1 px in consecutive writes", () => {
    const res = analyseDevicePixels(
      frames,
      [write(0, 10, 100), write(0, 20, 101), write(0, 30, 100)],
      base({ dsf: 1.25 }),
    ).writes;
    expect(res.pingPong).toBe(1);
  });

  it("must not fire: writes that keep moving one way are not ping-pong", () => {
    const res = analyseDevicePixels(
      frames,
      [write(0, 10, 100), write(0, 20, 101), write(0, 30, 102)],
      base({ dsf: 1.25 }),
    ).writes;
    expect(res.pingPong).toBe(0);
  });
});

describe("check (e): row height flips", () => {
  const flipFrames = (liveH0: number | null, liveH1: number | null) => [
    hf(0, 0, {
      liveH: liveH0,
      rows: [
        ["a", 0, 100],
        ["b", 100, 100.4],
        ["c", 100.4, 40],
        ["d", 140.4, 40],
      ],
    }),
    hf(1, 16, {
      liveH: liveH1,
      rows: [
        ["a", 0, 100],
        ["b", 100, 101],
        ["c", 101, 40],
        ["d", 141, 40],
      ],
    }),
  ];

  it("a row that changed height by 0.6 with its own offset unchanged is a flip; the two rows below moved", () => {
    const res = analyseDevicePixels(
      flipFrames(null, null),
      [],
      base({ dsf: 1.25 }),
    ).rowFlips;
    expect(res.flips).toBe(1);
    expect(res.rowsBelowMoved).toBe(2);
  });

  it("must not fire: when the live row changed in the same frame, the height change is growth, not a flip", () => {
    const res = analyseDevicePixels(
      flipFrames(50, 55),
      [],
      base({ dsf: 1.25 }),
    ).rowFlips;
    expect(res.flips).toBe(0);
  });
});

describe("check (f): late-commit excursion", () => {
  /** footGap and liveH per frame, 16 ms apart */
  const footFrames = (gaps: number[], lives: number[]) =>
    gaps.map((g, k) => hf(k, k * 16, { footGap: g, liveH: lives[k], liveTop: 300 }));

  it("footGap leaves its median by 4 px for one frame and returns, with the live row grown: 1 excursion", () => {
    const n = footExcursionsOf(footFrames([40, 40, 36, 40], [60, 60, 64, 64]));
    expect(n).toBe(1);
  });

  it("must not fire: the same footGap dip with the live row not grown", () => {
    expect(footExcursionsOf(footFrames([40, 40, 36, 40], [60, 60, 60, 60]))).toBe(0);
  });

  it("must not fire: a dip that lasts two frames is not an excursion", () => {
    expect(footExcursionsOf(footFrames([40, 40, 36, 36], [60, 60, 64, 64]))).toBe(0);
  });
});

/** footExcursions through analyseDevicePixels, follow mode, the window open */
function footExcursionsOf(frames: Frame[]): number {
  return analyseDevicePixels(frames, [], base({ dsf: 1.25 })).footExcursions;
}

describe("check (g): shimmers", () => {
  it("an unexplained 0.8 px move undone within 300 ms is one shimmer", () => {
    const frames = [
      hf(0, 0, { top: 100, rows: rowsAt(100) }),
      hf(1, 16, { top: 100.8, rows: rowsAt(100.8) }),
      hf(2, 32, { top: 100, rows: rowsAt(100) }),
    ];
    const writes = [write(1, 16, 100.8), write(2, 32, 100)];
    expect(
      analyseDevicePixels(frames, writes, base({ dsf: 1.25 })).wholeList.shimmers,
    ).toBe(1);
  });

  it("must not fire: the move is not undone", () => {
    const frames = [
      hf(0, 0, { top: 100, rows: rowsAt(100) }),
      hf(1, 16, { top: 100.8, rows: rowsAt(100.8) }),
      hf(2, 32, { top: 100.8, rows: rowsAt(100.8) }),
    ];
    expect(
      analyseDevicePixels(frames, [write(1, 16, 100.8)], base({ dsf: 1.25 })).wholeList
        .shimmers,
    ).toBe(0);
  });

  it("must not fire: the undo comes after SHIMMER_MS", () => {
    const frames = [
      hf(0, 0, { top: 100, rows: rowsAt(100) }),
      hf(1, 16, { top: 100.8, rows: rowsAt(100.8) }),
      hf(2, 400, { top: 100, rows: rowsAt(100) }),
    ];
    const writes = [write(1, 16, 100.8), write(2, 400, 100)];
    expect(
      analyseDevicePixels(frames, writes, base({ dsf: 1.25 })).wholeList.shimmers,
    ).toBe(0);
  });

  it("countShimmers needs an unexplained event on each side, not two explained ones", () => {
    expect(
      countShimmers(
        [
          {
            i: 1,
            t: 0,
            m: -0.8,
            cls: "devicePx",
            explained: true,
            clamped: false,
            writeFrame: true,
          },
          {
            i: 2,
            t: 16,
            m: 0.8,
            cls: "devicePx",
            explained: true,
            clamped: false,
            writeFrame: true,
          },
        ],
        [],
      ),
    ).toBe(0);
  });
});

describe("device-pixel checks wired into analyseRun (older run-2 log shape)", () => {
  it("a run without the new fields gets a devicePixels block with null follow residual and no events", () => {
    const frames = [
      hf(0, 0, { top: 100, maxTop: undefined, rows: rowsAt(100) }),
      hf(1, 16, { top: 120, maxTop: undefined, rows: rowsAt(120) }),
    ];
    const res = analyseRun(frames, [], base());
    expect(res.devicePixels.dsf).toBe(1);
    expect(res.devicePixels.scroll.followResidual).toBeNull();
    expect(res.devicePixels.wholeList.noTarget).toBe(1);
  });

  it("the device-unit is taken from the run's DSF", () => {
    const res = analyseRun([hf(0, 0, { rows: rowsAt(0) })], [], base({ dsf: 2 }));
    expect(res.devicePixels.unitPx).toBe(0.5);
  });
});

describe("device-pixel checks: cluster helpers", () => {
  it("largestCluster picks the group within CLUSTER_SAME_PX", () => {
    const c = largestCluster([
      { key: "a", v: -0.8 },
      { key: "b", v: -0.79 },
      { key: "c", v: -0.8 },
      { key: "d", v: 3 },
    ]);
    expect(c.keys.sort()).toEqual(["a", "b", "c"]);
  });
});

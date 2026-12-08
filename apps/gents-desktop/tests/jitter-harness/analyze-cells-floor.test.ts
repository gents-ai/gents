/* The per-cell noise floor, measured from the cell's idle control (S2: nothing streams),
   and the dsf and followFloor inputs. Canned frames, Node-style, no browser. Each
   check has a must-fire case and a must-not-fire partner. */

import { describe, expect, it } from "vitest";

import {
  analyseDevicePixels,
  analyseRun,
  measureCellFloor,
  type DrawnRow,
  type Frame,
  type IdleControl,
  type Options,
} from "./analyze";

const base = (over: Partial<Options> = {}): Options => ({
  mode: "follow",
  windowStartT: 0,
  windowEndT: 100_000,
  build: "dev",
  rects: true,
  dsf: 1.25,
  ...over,
});

const hf = (i: number, t: number, over: Partial<Frame> = {}): Frame => ({
  i,
  t,
  dt: 16,
  liveH: null,
  liveTop: null,
  liveInView: false,
  liveLen: null,
  targetLen: 0,
  top: 100,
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

/** four rows of 40 px, all moved by `shift` (a content move) */
const rowsShifted = (shift: number): DrawnRow[] =>
  [0, 1, 2, 3].map((k) => [`r${k}`, k * 40 + shift, 40, 0]);

/** a two-frame run: rows move by `rowMove`, the scroll sits at `top`, the follow target goes from 500 to `maxTop1` */
const pair = (rowMove: number, top1: number, maxTop1: number): Frame[] => [
  hf(0, 0, { rows: rowsShifted(0) }),
  hf(1, 16, { rows: rowsShifted(rowMove), top: top1, maxTop: maxTop1 }),
];

/* ---------- measureCellFloor ---------- */

describe("device-pixel checks: the per-cell noise floor, measured from the idle control", () => {
  it("must fire: an idle common move of 0.3 px sets the pair noise floor to 0.3", () => {
    const idle: IdleControl[] = [
      { frames: pair(-0.3, 100, 500), events: [], options: base() },
    ];
    const floor = measureCellFloor(idle);
    expect(floor.pairNoiseFloor).toBeCloseTo(0.3);
    expect(floor.judgedPairs).toBe(1);
  });

  it("must not fire: an idle control with no move sets the pair noise floor to 0", () => {
    const idle: IdleControl[] = [
      { frames: pair(0, 100, 500), events: [], options: base() },
    ];
    expect(measureCellFloor(idle).pairNoiseFloor).toBe(0);
  });

  it("must fire: an idle maxTop move that scrollTop did not follow sets the follow floor", () => {
    const idle: IdleControl[] = [
      { frames: pair(0, 100, 500.3), events: [], options: base() },
    ];
    expect(measureCellFloor(idle).followFloor).toBeCloseTo(0.3);
  });

  it("must not fire: a follow that tracked maxTop exactly leaves the follow floor at 0", () => {
    const idle: IdleControl[] = [
      { frames: pair(0, 100.3, 500.3), events: [], options: base() },
    ];
    expect(measureCellFloor(idle).followFloor).toBe(0);
  });

  it("must not fire: a clamped pair (maxTop fell) is left out of the follow floor", () => {
    const idle: IdleControl[] = [
      { frames: pair(0, 100, 498), events: [], options: base() },
    ];
    expect(measureCellFloor(idle).followFloor).toBe(0);
  });

  it("must not fire: the follow floor is measured only in follow mode, never in read mode", () => {
    const idle: IdleControl[] = [
      {
        frames: pair(0, 100, 500.3),
        events: [],
        options: base({ mode: "read", heldKey: "r0" }),
      },
    ];
    expect(measureCellFloor(idle).followFloor).toBe(0);
  });

  it("the largest value over several idle runs is the floor (order does not matter)", () => {
    const small: IdleControl = {
      frames: pair(-0.1, 100, 500),
      events: [],
      options: base(),
    };
    const large: IdleControl = {
      frames: pair(-0.3, 100, 500),
      events: [],
      options: base(),
    };
    expect(measureCellFloor([small, large]).pairNoiseFloor).toBeCloseTo(0.3);
    expect(measureCellFloor([large, small]).pairNoiseFloor).toBeCloseTo(0.3);
  });
});

/* ---------- the floor applied to a stream run: counted apart, never dropped ---------- */

describe("device-pixel checks: whole-list events below the cell's floor are counted apart", () => {
  it("must fire: a 0.2 px unexplained move under a 0.3 px floor is reported as below floor, not unexplained", () => {
    const stream = pair(-0.2, 100, 500.2);
    const res = analyseDevicePixels(stream, [], base({ pairNoiseFloor: 0.3 }));
    expect(res.wholeList.unexplained.total).toBe(0);
    expect(res.wholeList.belowFloor).toEqual({ count: 1, maxAbs: 0.2 });
  });

  it("must not fire: with no floor the same 0.2 px move is an ordinary unexplained event", () => {
    const stream = pair(-0.2, 100, 500.2);
    const res = analyseDevicePixels(stream, [], base({ pairNoiseFloor: 0 }));
    expect(res.wholeList.unexplained.total).toBe(1);
    expect(res.wholeList.belowFloor.count).toBe(0);
  });

  it("must not fire: an unexplained 0.8 px move stays above a 0.3 px floor and is counted as unexplained", () => {
    const stream = pair(-0.8, 100, 500.8);
    const res = analyseDevicePixels(stream, [], base({ pairNoiseFloor: 0.3 }));
    expect(res.wholeList.unexplained.total).toBe(1);
    expect(res.wholeList.belowFloor.count).toBe(0);
  });

  it("nothing vanishes: the events counted above and below the floor add up to the events with no floor", () => {
    const stream = pair(-0.2, 100, 500.2);
    const none = analyseDevicePixels(stream, [], base({ pairNoiseFloor: 0 }));
    const cut = analyseDevicePixels(stream, [], base({ pairNoiseFloor: 0.3 }));
    expect(cut.wholeList.unexplained.total + cut.wholeList.belowFloor.count).toBe(
      none.wholeList.unexplained.total,
    );
  });
});

/* ---------- the followFloor input (check (c), follow residual) ---------- */

describe("device-pixel checks: the follow floor widens the explained test by the measured residual", () => {
  it("must fire: a residual of 0.3 px is explained when the cell's follow floor is 0.3", () => {
    const stream = pair(-0.3, 100, 500.3);
    const res = analyseDevicePixels(stream, [], base({ followFloor: 0.3 }));
    expect(res.wholeList.explained.total).toBe(1);
    expect(res.wholeList.unexplained.total).toBe(0);
  });

  it("must not fire: the same residual is unexplained when there is no follow floor", () => {
    const stream = pair(-0.3, 100, 500.3);
    const res = analyseDevicePixels(stream, [], base({ followFloor: 0 }));
    expect(res.wholeList.unexplained.total).toBe(1);
  });

  it("must not fire: a 0.5 px residual stays unexplained under a 0.3 px floor", () => {
    const stream = pair(-0.5, 100, 500.5);
    const res = analyseDevicePixels(stream, [], base({ followFloor: 0.3 }));
    expect(res.wholeList.unexplained.total).toBe(1);
  });
});

/* ---------- the inputs through analyseRun (the spec file's call) ---------- */

describe("device-pixel checks: the dsf, followFloor and pairNoiseFloor inputs reach the analysis", () => {
  it("must fire: the run's dsf sets the device unit, and the floors are echoed in the devicePixels block", () => {
    const res = analyseRun([hf(0, 0, { rows: rowsShifted(0) })], [], {
      ...base({ dsf: 1.25, followFloor: 0.2, pairNoiseFloor: 0.15 }),
    });
    expect(res.devicePixels.dsf).toBe(1.25);
    expect(res.devicePixels.unitPx).toBeCloseTo(0.8);
    expect(res.devicePixels.followFloor).toBe(0.2);
    expect(res.devicePixels.pairNoiseFloor).toBe(0.15);
  });

  it("must not fire: without the inputs the floors are 0 and DSF is 1 (run-2 defaults)", () => {
    const bare: Options = {
      mode: "follow",
      windowStartT: 0,
      windowEndT: 100_000,
      build: "dev",
      rects: true,
    };
    const res = analyseRun([hf(0, 0, { rows: rowsShifted(0) })], [], bare);
    expect(res.devicePixels.dsf).toBe(1);
    expect(res.devicePixels.followFloor).toBe(0);
    expect(res.devicePixels.pairNoiseFloor).toBe(0);
    expect(res.devicePixels.wholeList.belowFloor).toEqual({ count: 0, maxAbs: 0 });
  });
});

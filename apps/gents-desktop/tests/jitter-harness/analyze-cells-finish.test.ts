/* Device-pixel checks: the scrollbar-fade exclusion (a frame pair where the scroller's
   clientWidth changed, as when an overlay scrollbar appears or fades, is not judged).
   Canned frames, Node-style, no browser. Kept apart from analyze-cells.test.ts and
   analyze.test.ts. Every check has a must-fire case and a must-not-fire partner. */

import { describe, expect, it } from "vitest";

import {
  analyseDevicePixels,
  type DrawnRow,
  type Frame,
  type Options,
  type RunEvent,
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

/** a frame with the device-pixel fields filled; `top` and `maxTop` default to a steady view */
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

/** four rows of 40 px; `shift` moves them all (content moves, the scroll does not) */
const rowsShifted = (shift: number): DrawnRow[] =>
  [0, 1, 2, 3].map((k) => [`r${k}`, k * 40 + shift, 40, 0]);

/* ---------- the scrollbar-fade exclusion ---------- */

/** a whole-list move of -0.8 px with the follow target 0.8 px ahead: unexplained */
const snapFrames = (widths?: [number, number]): Frame[] => [
  hf(0, 0, {
    rows: rowsShifted(0),
    ...(widths ? { clientWidth: widths[0] } : {}),
  }),
  hf(1, 16, {
    rows: rowsShifted(-0.8),
    maxTop: 500.8,
    ...(widths ? { clientWidth: widths[1] } : {}),
  }),
];

describe("device-pixel checks: the scrollbar-fade exclusion", () => {
  it("must fire: a whole-list move in a frame where clientWidth changed is excluded and counted as scrollbar", () => {
    const res = analyseDevicePixels(snapFrames([800, 785]), [], base());
    expect(res.excluded.scrollbar).toBe(1);
    expect(res.wholeList.unexplained.total).toBe(0);
  });

  it("must not fire: the same move with clientWidth steady is not excluded and is one unexplained event", () => {
    const res = analyseDevicePixels(snapFrames([800, 800]), [], base());
    expect(res.excluded.scrollbar).toBeUndefined();
    expect(res.wholeList.unexplained.total).toBe(1);
    expect(res.wholeList.unexplained.devicePx).toBe(1);
  });

  it("must not fire: run-2 frames carry no clientWidth, so nothing is excluded as scrollbar", () => {
    const res = analyseDevicePixels(snapFrames(), [], base());
    expect(res.excluded.scrollbar).toBeUndefined();
    expect(res.wholeList.unexplained.total).toBe(1);
  });

  it("the exclusion does not hide input: an input frame keeps its own reason", () => {
    const events: RunEvent[] = [
      {
        type: "input",
        i: 1,
        t: 10,
        kind: "wheel",
        trusted: true,
        setup: false,
        deltaY: 40,
      },
    ];
    const res = analyseDevicePixels(snapFrames([800, 785]), events, base());
    expect(res.excluded.input).toBe(1);
    expect(res.excluded.scrollbar).toBeUndefined();
  });
});

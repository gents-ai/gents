/* The device unit from the inputs `zoom` (the app's page zoom) and `screenScale` (the
   display's own scale): u = 1 / (screenScale x zoom). Canned frames,
   Node-style, no browser. Each check has a must-fire case and a must-not-fire partner. */

import { describe, expect, it } from "vitest";

import {
  analyseDevicePixels,
  classifyMove,
  deviceUnit,
  type DrawnRow,
  type Frame,
  type Options,
} from "./analyze";

const base = (over: Partial<Options> = {}): Options => ({
  mode: "follow",
  windowStartT: 0,
  windowEndT: 100_000,
  build: "dev",
  rects: true,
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

const rowsShifted = (shift: number): DrawnRow[] =>
  [0, 1, 2, 3].map((k) => [`r${k}`, k * 40 + shift, 40, 0]);

/** the rows move by `rowMove` while scrollTop stays put and the target moves to `maxTop1`: an unexplained whole-list move of `rowMove` */
const unexplainedMove = (rowMove: number): Frame[] => [
  hf(0, 0, { rows: rowsShifted(0) }),
  hf(1, 16, { rows: rowsShifted(rowMove), maxTop: 500 - rowMove }),
];

describe("device-pixel checks: the device unit from screenScale and zoom", () => {
  it("must fire: u is 1/(screenScale x zoom): 0.8 at zoom 1.25, 0.909 at 1.1, 0.5 at the DSF 2 reference", () => {
    expect(deviceUnit(1, 1.25)).toBeCloseTo(0.8);
    expect(deviceUnit(1, 1.1)).toBeCloseTo(0.909, 3);
    expect(deviceUnit(2, 1)).toBeCloseTo(0.5);
  });

  it("must not fire: with zoom left at 1, u is 1/screenScale, as before zoom was an input", () => {
    expect(deviceUnit(1)).toBe(1);
    expect(deviceUnit(1.25)).toBeCloseTo(0.8);
  });

  it("must not fire: a zoom or a screen scale of 0 or less is refused, not judged", () => {
    expect(() => deviceUnit(1, 0)).toThrow();
    expect(() => deviceUnit(0)).toThrow();
    expect(() =>
      analyseDevicePixels(unexplainedMove(-0.7), [], base({ zoom: 0 })),
    ).toThrow();
  });

  it("the zoom changes the class of a 0.7 px move: one device pixel at zoom 1.25, sub-device-pixel at zoom 1", () => {
    expect(classifyMove(0.7, 1, 1.25)).toBe("devicePx");
    expect(classifyMove(0.7, 1, 1)).toBe("sub");
  });

  it("must fire: a 0.7 px unexplained whole-list move at zoom 1.25 is one device pixel", () => {
    const res = analyseDevicePixels(
      unexplainedMove(-0.7),
      [],
      base({ screenScale: 1, zoom: 1.25 }),
    );
    expect(res.wholeList.unexplained.devicePx).toBe(1);
    expect(res.wholeList.unexplained.sub).toBe(0);
  });

  it("must not fire: the same move at zoom 1 is sub-device-pixel, not one device pixel", () => {
    const res = analyseDevicePixels(
      unexplainedMove(-0.7),
      [],
      base({ screenScale: 1, zoom: 1 }),
    );
    expect(res.wholeList.unexplained.sub).toBe(1);
    expect(res.wholeList.unexplained.devicePx).toBe(0);
  });

  it("the dsf input (the page's measured devicePixelRatio) and the zoom input agree on a 1x screen", () => {
    const viaDsf = analyseDevicePixels(unexplainedMove(-0.7), [], base({ dsf: 1.25 }));
    const viaZoom = analyseDevicePixels(
      unexplainedMove(-0.7),
      [],
      base({ dsf: 1.25, screenScale: 1, zoom: 1.25 }),
    );
    expect(viaDsf.unitPx).toBe(viaZoom.unitPx);
    expect(viaDsf.wholeList.unexplained).toEqual(viaZoom.wholeList.unexplained);
  });

  it("the run's inputs are echoed: screenScale, zoom and the unit; the defaults read like the older run-2 logs (no zoom, no screen scale)", () => {
    const zoomed = analyseDevicePixels(
      unexplainedMove(0),
      [],
      base({ screenScale: 1, zoom: 1.25 }),
    );
    expect(zoomed).toMatchObject({ screenScale: 1, zoom: 1.25, unitPx: 0.8 });
    const dsfOnly = analyseDevicePixels(unexplainedMove(0), [], base({ dsf: 1.25 }));
    expect(dsfOnly).toMatchObject({ screenScale: 1.25, zoom: 1, unitPx: 0.8 });
    const bare = analyseDevicePixels(unexplainedMove(0), [], base());
    expect(bare).toMatchObject({ screenScale: 1, zoom: 1, unitPx: 1 });
  });

  it("the DSF 2 reference is screenScale 2 at zoom 1: a unit of 0.5, not a zoom", () => {
    const res = analyseDevicePixels(
      unexplainedMove(0),
      [],
      base({ dsf: 2, screenScale: 2, zoom: 1 }),
    );
    expect(res).toMatchObject({ screenScale: 2, zoom: 1, unitPx: 0.5 });
  });
});

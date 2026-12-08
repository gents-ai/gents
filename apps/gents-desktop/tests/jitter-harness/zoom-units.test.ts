/* Row positions and scrollTop in one unit under CSS zoom.
   Canned frames, no browser. The readings are what headless WebKit reports under
   documentElement.style.zoom 1.25: rect lengths zoomed, scrollTop not. A pure scroll must read as a pure scroll once the recorder's conversion is applied. */

import { describe, expect, it } from "vitest";

import {
  analyseDevicePixels,
  type DrawnRow,
  type Frame,
  type Options,
} from "./analyze";
import { effectiveZoom, layoutPx, rowsInLayoutPx } from "./zoom-units";

const ZOOM = 1.25;

const base = (over: Partial<Options> = {}): Options => ({
  /* read mode, holding row-3. Checks (a) whole-list move and (b) content-space shift are the analyser's;
     (a) is explained when the held row's content-space position (row top + scrollTop) is unchanged */
  mode: "read",
  heldKey: "row-3",
  windowStartT: 0,
  windowEndT: 100_000,
  build: "dev",
  rects: true,
  dsf: 1,
  screenScale: 1,
  zoom: ZOOM,
  ...over,
});

const frame = (i: number, top: number, rows: DrawnRow[]): Frame => ({
  i,
  t: i * 16,
  dt: 16,
  liveH: null,
  liveTop: null,
  liveInView: false,
  liveLen: null,
  targetLen: 0,
  top,
  height: 8000,
  clientHeight: 691,
  following: false,
  landing: false,
  hidden: 0,
  rows,
  rowCount: rows.length,
  dupHeads: 0,
  heldKey: null,
  heldY: null,
  mutLive: 0,
  mutOther: 0,
  streamed: 0,
  maxTop: 7309,
});

/* 8 rows of 90 layout px; the reader scrolls 40 layout px a frame (scrollTop 3000 -> 3240), nothing else changes */
const SCROLL_TOPS = [3000, 3040, 3080, 3120, 3160, 3200, 3240];
/** the rows as WebKit's getBoundingClientRect reports them under the zoom: layout px x zoom (unconverted) */
const zoomedRowsAt = (scrollTop: number): DrawnRow[] =>
  Array.from({ length: 8 }, (_, k): DrawnRow => [
    `row-${k}`,
    (2900 + k * 90 - scrollTop) * ZOOM,
    90 * ZOOM,
    0,
  ]);

const unconverted = (): Frame[] =>
  SCROLL_TOPS.map((top, i) => frame(i, top, zoomedRowsAt(top)));
const converted = (): Frame[] =>
  SCROLL_TOPS.map((top, i) => frame(i, top, rowsInLayoutPx(zoomedRowsAt(top), ZOOM)));

/** how far the rows moved on screen per px of scrollTop, between consecutive frames (1 = a pure scroll in one unit) */
const ratios = (frames: Frame[]) =>
  frames.slice(1).map((cur, k) => {
    const prev = frames[k];
    return -(cur.rows[0][1] - prev.rows[0][1]) / (cur.top - prev.top);
  });

describe("CSS zoom units", () => {
  it("control, the artefact the conversion removes: unconverted rects move 1.25 px per px of scrollTop and fire (a) and (b)", () => {
    for (const r of ratios(unconverted())) expect(r).toBeCloseTo(1.25, 6);
    const res = analyseDevicePixels(unconverted(), [], base());
    expect(res.wholeList.unexplained.large).toBe(SCROLL_TOPS.length - 1);
    expect(res.contentShift.rectEvents).toBeGreaterThan(0);
  });

  it("must not fire: a pure scroll under CSS zoom 1.25, converted, moves rows 1.000 px per px of scrollTop and fires no (a) or (b)", () => {
    for (const r of ratios(converted())) expect(r).toBeCloseTo(1, 9);
    const res = analyseDevicePixels(converted(), [], base());
    expect(res.wholeList.unexplained.total).toBe(0);
    expect(res.wholeList.unexplained.sub).toBe(0);
    expect(res.wholeList.unexplained.devicePx).toBe(0);
    expect(res.wholeList.unexplained.large).toBe(0);
    expect(res.contentShift.rectEvents).toBe(0);
  });

  it("must fire: a real 1 device px (0.8 layout px) whole-list move at zoom 1.25 still counts after the conversion", () => {
    const frames = converted();
    /* the last frame: every row 0.8 layout px lower with scrollTop unchanged from the frame before */
    const last = frames.length - 1;
    frames[last] = frame(
      last,
      frames[last - 1].top,
      frames[last - 1].rows.map(([key, top, h, m]): DrawnRow => [key, top + 0.8, h, m]),
    );
    const res = analyseDevicePixels(frames, [], base());
    expect(res.wholeList.unexplained.devicePx).toBe(1);
  });

  it("the conversion: a zoomed length over the zoom; the translateY (m42) is already in layout px and kept", () => {
    expect(layoutPx(62.5, 1.25)).toBe(50);
    expect(layoutPx(55, 1.1)).toBeCloseTo(50, 9);
    expect(layoutPx(50, 1)).toBe(50);
    expect(rowsInLayoutPx([["k", 250, 62.5, 3]], 1.25)).toEqual([["k", 200, 50, 3]]);
    expect(() => layoutPx(10, 0)).toThrow();
  });

  it("the zoom read: currentCSSZoom rounded to 1e-6 (WebKit gives a float32), else the root's computed zoom, else 1", () => {
    expect(effectiveZoom({ currentCSSZoom: 1.100000023841858 })).toBe(1.1);
    expect(effectiveZoom({ currentCSSZoom: 1.25, rootComputedZoom: "2" })).toBe(1.25);
    expect(effectiveZoom({ currentCSSZoom: null, rootComputedZoom: "1.25" })).toBe(
      1.25,
    );
    expect(effectiveZoom({ rootComputedZoom: "normal" })).toBe(1);
    expect(effectiveZoom({})).toBe(1);
  });
});

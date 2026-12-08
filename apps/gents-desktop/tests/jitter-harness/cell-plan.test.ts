import { describe, expect, it } from "vitest";
import {
  CSS_ARM_CAVEAT,
  customCell,
  floorKeyOf,
  fullPlan,
  headlineCells,
  makeCell,
  selectCells,
  smallPlan,
  viewportFor,
} from "./cell-plan";

/* The small matrix is 42 cells, counted by scenario. Pure: no browser. */

describe("cell plan: the small matrix", () => {
  const cells = smallPlan();

  it("has 42 cells, all with unique ids", () => {
    expect(cells).toHaveLength(42);
    expect(new Set(cells.map((c) => c.id)).size).toBe(42);
  });

  it("counts by scenario: S1 24, S2 6, S3 4, S4 4, S5 4", () => {
    const count = (s: string) => cells.filter((c) => c.scenario === s).length;
    expect(count("S1")).toBe(24);
    expect(count("S2")).toBe(6);
    expect(count("S3")).toBe(4);
    expect(count("S4")).toBe(4);
    expect(count("S5")).toBe(4);
  });

  it("S1 base chunk: 18 cells, S1 larger chunks: 6 cells, larger chunks only with reduced motion on", () => {
    const s1 = cells.filter((c) => c.scenario === "S1");
    expect(s1.filter((c) => c.chunk === "base")).toHaveLength(18);
    const big = s1.filter((c) => c.chunk === "big1" || c.chunk === "big2");
    expect(big).toHaveLength(6);
    expect(big.every((c) => c.rm)).toBe(true);
  });

  it("zoom 1 cells run once per RM setting, with no arm", () => {
    const control = cells.filter((c) => c.zoom === 1 && c.arm === "none");
    expect(control.length).toBeGreaterThan(0);
    expect(control.every((c) => c.dsf === 1 && c.cssZoom === 1)).toBe(true);
  });

  it("the DSF 2 reference is zoom 1, screen scale 2, viewport 1280x900; only S1 has it", () => {
    const ref = cells.filter((c) => c.arm === "dsf2");
    expect(ref).toHaveLength(4);
    expect(
      ref.every((c) => c.scenario === "S1" && c.screenScale === 2 && c.dsf === 2),
    ).toBe(true);
    expect(ref.every((c) => c.width === 1280 && c.height === 900)).toBe(true);
  });

  it("every non-reference cell is at screen scale 1 (a 1x display)", () => {
    expect(
      cells.filter((c) => c.arm !== "dsf2").every((c) => c.screenScale === 1),
    ).toBe(true);
  });

  it("the DSF arm sets the device pixel ratio to the zoom; the CSS arm (built by name only) sets DSF 1 and the CSS zoom", () => {
    const dsf = cells.find((c) => c.arm === "dsf" && c.zoom === 1.25)!;
    expect(dsf).toMatchObject({ dsf: 1.25, cssZoom: 1 });
    expect(dsf.caveat).toBeUndefined();
    const css = makeCell("S1", "mixed", 1.25, "css", "A", true, "base");
    expect(css).toMatchObject({ dsf: 1, cssZoom: 1.25, caveat: CSS_ARM_CAVEAT });
  });

  it("the S3, S4 and S5 cells use zoom 1.25 and 1 only (not 1.1)", () => {
    const others = cells.filter((c) => ["S3", "S4", "S5"].includes(c.scenario));
    expect(others.every((c) => c.zoom === 1.25 || c.zoom === 1)).toBe(true);
  });

  it("the headline cells are the reported setup: zoom 1.1 and 1.25, RM on, viewport A, the DSF arm (13 of them: S1 8, S2 2, S3 1, S4 1, S5 1)", () => {
    const headline = headlineCells(cells);
    expect(headline).toHaveLength(13);
    expect(headline.every((c) => c.arm === "dsf")).toBe(true);
    expect(headline.every((c) => c.rm && c.viewport === "A" && c.zoom !== 1)).toBe(
      true,
    );
  });
});

describe("cell plan: viewports", () => {
  it("viewport A is the screen divided by the zoom, floored", () => {
    expect(viewportFor(1.25, "A")).toEqual({ width: 1536, height: 864 });
    expect(viewportFor(1.1, "A")).toEqual({ width: 1745, height: 981 });
    expect(viewportFor(1, "A")).toEqual({ width: 1920, height: 1080 });
  });

  it("viewport B is the 2560x1440 screen at zoom 1.25, and the reference is 1280x900", () => {
    expect(viewportFor(1.25, "B")).toEqual({ width: 2048, height: 1152 });
    expect(viewportFor(1, "REF")).toEqual({ width: 1280, height: 900 });
  });
});

describe("cell plan: floor keys", () => {
  it("cells with the same arm, zoom, RM and viewport share a floor key", () => {
    const a = makeCell("S1", "mixed", 1.25, "css", "A", true, "base");
    const b = makeCell("S2", "none", 1.25, "css", "A", true, "none");
    expect(a.floorKey).toBe(b.floorKey);
    expect(a.floorKey).toBe(floorKeyOf("css", 1.25, true, "A"));
  });

  it("the cells with no idle control in the small matrix are exactly viewport B and the DSF 2 reference", () => {
    const controls = new Set(
      smallPlan()
        .filter((c) => c.scenario === "S2")
        .map((c) => c.floorKey),
    );
    const uncovered = [...new Set(smallPlan().map((c) => c.floorKey))].filter(
      (k) => !controls.has(k),
    );
    expect(uncovered.every((k) => k.endsWith("|B") || k.startsWith("dsf2|"))).toBe(
      true,
    );
    expect(uncovered.length).toBeGreaterThan(0);
  });
});

describe("cell plan: the full matrix and selection", () => {
  it("contains every small-matrix cell and more", () => {
    const full = fullPlan();
    const ids = new Set(full.map((c) => c.id));
    expect(full.length).toBeGreaterThan(42);
    expect(smallPlan().every((c) => ids.has(c.id))).toBe(true);
  });

  it("the headline subset selects the headline cells only", () => {
    expect(selectCells("small", "headline")).toHaveLength(13);
  });
});

describe("cell plan: the CSS-zoom arm is off by default", () => {
  it("no plan, matrix or subset contains a CSS-zoom cell", () => {
    for (const cells of [
      smallPlan(),
      fullPlan(),
      selectCells("small", "all"),
      selectCells("small", "headline"),
      selectCells("full", "all"),
      selectCells("full", "headline"),
    ]) {
      expect(cells.some((c) => c.arm === "css" || c.cssZoom !== 1)).toBe(false);
    }
  });

  it("selecting it by name labels the cell as not faithful for this app", () => {
    expect(CSS_ARM_CAVEAT).toBe(
      "not faithful for this app; the real app uses native page zoom",
    );
    expect(customCell({ zoom: "1.25", arm: "css" }).caveat).toBe(CSS_ARM_CAVEAT);
    expect(customCell({ zoom: "1.25", arm: "dsf" }).caveat).toBeUndefined();
    expect(customCell({ zoom: "1.25" }).arm).toBe("dsf");
  });

  it("named ids select those cells; an unknown id is an error", () => {
    const one = smallPlan()[0]!;
    expect(selectCells("small", "all", [one.id]).map((c) => c.id)).toEqual([one.id]);
    expect(() => selectCells("small", "all", ["no-such-cell"])).toThrow(
      /unknown cell id/,
    );
  });
});

describe("cell plan: the custom cell from the environment (JITTER_ARM, JITTER_ZOOM, JITTER_SCREEN, JITTER_SCREEN_SCALE, JITTER_VIEWPORT)", () => {
  it("zoom 1.25 with the DSF arm on the default 1920x1080 screen gives the floored viewport and DSF 1.25", () => {
    const c = customCell({ zoom: "1.25", arm: "dsf" });
    expect(c).toMatchObject({
      dsf: 1.25,
      cssZoom: 1,
      width: 1536,
      height: 864,
      screenScale: 1,
    });
  });

  it("JITTER_VIEWPORT overrides the viewport, and the CSS arm carries the zoom in the document", () => {
    const c = customCell({ zoom: "1.1", arm: "css", viewport: "1600x900" });
    expect(c).toMatchObject({
      width: 1600,
      height: 900,
      dsf: 1,
      cssZoom: 1.1,
      caveat: CSS_ARM_CAVEAT,
    });
  });

  it("refuses a bad setting rather than guessing", () => {
    expect(() => customCell({ zoom: "0" })).toThrow(/JITTER_ZOOM/);
    expect(() => customCell({ arm: "retina" })).toThrow(/JITTER_ARM/);
    expect(() => customCell({ screen: "big" })).toThrow(/JITTER_SCREEN/);
  });
});

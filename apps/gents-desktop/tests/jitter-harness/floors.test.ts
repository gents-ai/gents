import { describe, expect, it } from "vitest";

import { cellsFor, controlIdFor, floorLines, keyLines, listLines } from "./floors";
import { smallPlan } from "./cell-plan";

/* The cell list run.sh --list prints, and the noise floors measured from the idle controls (S2). Pure. */

describe("run.sh --list: the cell list", () => {
  it("prints 42 cells for the small matrix, then the counts by scenario", () => {
    const lines = listLines(cellsFor("small", "all"));
    expect(lines).toHaveLength(43);
    expect(lines.at(-1)).toBe("# total 42 S1 24 S2 6 S3 4 S4 4 S5 4");
  });

  it("prints the headline subset of 13 cells", () => {
    const lines = listLines(cellsFor("small", "headline"));
    expect(lines.at(-1)).toMatch(/^# total 13 /);
  });

  it("each cell line carries the id, scenario, arm, zoom, RM, viewport, chunk and floor key", () => {
    const first = listLines(cellsFor("small", "all"))[0]!.split("\t");
    expect(first).toHaveLength(8);
    expect(first[0]).toMatch(/^S[1-5]-/);
  });
});

describe("the floor keys and their idle controls", () => {
  it("a key with an S2 control names it; the keys of viewport B and the DSF 2 reference have none", () => {
    const lines = keyLines(smallPlan());
    const named = lines.filter((l) => !l.endsWith("\tnone"));
    const none = lines.filter((l) => l.endsWith("\tnone"));
    expect(named.length).toBeGreaterThan(0);
    expect(none.every((l) => l.includes("|B\t") || l.startsWith("dsf2|"))).toBe(true);
    expect(none.length).toBeGreaterThan(0);
  });

  it("controlIdFor returns an S2 cell's id for a key that has one", () => {
    const control = smallPlan().find((c) => c.scenario === "S2")!;
    expect(controlIdFor(control.floorKey)).toMatch(/^S2-/);
  });
});

describe("floor lines for one key", () => {
  const meta = (floorKey: string, scenario: string | null) =>
    JSON.stringify({
      type: "meta",
      floorKey,
      position: "P1",
      build: "dev",
      rects: true,
      devicePixelRatio: 1.25,
      zoom: 1.25,
      screenScale: 1,
      cell: scenario === null ? null : { scenario },
    });
  const mark = (name: string, t: number) =>
    JSON.stringify({ type: "mark", i: 0, t, name });

  it("with no idle run for the key the floors are 0 and the source says none", () => {
    const lines = floorLines([], "css|1.25|rmon|A");
    expect(lines).toContain("JITTER_FOLLOW_FLOOR=0");
    expect(lines).toContain("JITTER_PAIR_NOISE_FLOOR=0");
    expect(lines.at(-1)).toMatch(/^JITTER_FLOOR_SOURCE=none/);
  });

  it("runs with another key, or with a non-idle scenario, are not idle controls for this key", () => {
    const runs = [
      [
        meta("dsf|1.25|rmon|A", "S2"),
        mark("window-open", 0),
        mark("window-close", 10000),
      ],
      [
        meta("css|1.25|rmon|A", "S1"),
        mark("window-open", 0),
        mark("window-close", 10000),
      ],
    ];
    const lines = floorLines(runs, "css|1.25|rmon|A");
    expect(lines.at(-1)).toMatch(/^JITTER_FLOOR_SOURCE=none/);
  });

  it("an idle run of the key gives its floors and counts it as the source", () => {
    const runs = [
      [
        meta("css|1.25|rmon|A", "S2"),
        mark("window-open", 0),
        mark("window-close", 10000),
      ],
    ];
    const lines = floorLines(runs, "css|1.25|rmon|A");
    expect(lines).toContain("JITTER_FOLLOW_FLOOR=0");
    expect(lines.at(-1)).toMatch(/^JITTER_FLOOR_SOURCE=idle control, 1 run\(s\)/);
  });
});

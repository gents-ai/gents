/* The runner's pure helpers (no browser, no files): the cell listing, the floor keys, and the
   per-cell noise floors, measured from each floor key's idle control (the S2 cell: nothing
   streams, so any motion it records is noise). A floor key names the cells that share one floor.
   Scenarios: S1 streaming reply, S2 idle control, S3 wheel, S4 typing, S5 scrolled back.
   floors-cli.ts is the entry point run.sh bundles; this module is what the unit tests read. */

import {
  measureCellFloor,
  type Frame,
  type IdleControl,
  type Options,
  type RunEvent,
} from "./analyze";
import { fullPlan, selectCells, smallPlan, type Cell, type Subset } from "./cell-plan";

/** the cells for a matrix, subset and optional id list (the same selection the spec file makes) */
export function cellsFor(
  matrix: "small" | "full",
  subset: Subset,
  ids?: string[],
): Cell[] {
  return selectCells(matrix, subset, ids);
}

/** one TSV line per cell, and a "# total" line with the counts by scenario */
export function listLines(cells: Cell[]): string[] {
  const lines = cells.map((c) =>
    [
      c.id,
      c.scenario,
      c.arm,
      c.zoom,
      c.rm ? "rmon" : "rmoff",
      `${c.width}x${c.height}`,
      c.chunk,
      c.floorKey,
    ].join("\t"),
  );
  const by = (s: string) => cells.filter((c) => c.scenario === s).length;
  lines.push(
    `# total ${cells.length} S1 ${by("S1")} S2 ${by("S2")} S3 ${by("S3")} S4 ${by("S4")} S5 ${by("S5")}`,
  );
  return lines;
}

/** the S2 idle control for a floor key in the small or full plan (its id), or null when there is none */
export function controlIdFor(key: string): string | null {
  const control = [...smallPlan(), ...fullPlan()].find(
    (c) => c.scenario === "S2" && c.floorKey === key,
  );
  return control ? control.id : null;
}

/** each distinct floor key of the cells, with its idle control's id or "none" */
export function keyLines(cells: Cell[]): string[] {
  const seen = new Set<string>();
  const lines: string[] = [];
  for (const c of cells) {
    if (seen.has(c.floorKey)) continue;
    seen.add(c.floorKey);
    lines.push(`${c.floorKey}\t${controlIdFor(c.floorKey) ?? "none"}`);
  }
  return lines;
}

/** one run's jsonl lines (meta first, then frames and events) as the analyser's inputs. The options are rebuilt from the meta and the marks the way runCase passes them to analyseRun. */
export function idleFromRunLines(lines: string[]): {
  meta: Record<string, unknown>;
  control: IdleControl;
} {
  const meta = JSON.parse(lines[0]!) as Record<string, unknown>;
  const rest = lines
    .slice(1)
    .map((line) => JSON.parse(line) as Record<string, unknown>);
  const frames = rest.filter((x) => x.type === "frame") as unknown as Frame[];
  const events = rest.filter((x) => x.type !== "frame") as unknown as RunEvent[];
  const markT = (name: string) =>
    (
      events.find((e) => e.type === "mark" && (e as { name: string }).name === name) as
        { t: number } | undefined
    )?.t ?? 0;
  const options: Options = {
    mode: meta.position === "P1" ? "follow" : "read",
    windowStartT: markT("window-open"),
    windowEndT: markT("window-close"),
    build: (meta.build as "dev" | "preview") ?? "dev",
    rects: Boolean(meta.rects),
    dsf: Number(meta.devicePixelRatio) || 1,
    zoom: Number(meta.zoom) || 1,
    screenScale: Number(meta.screenScale) || 1,
    heldKey: (meta.heldKey as string | null) ?? null,
  };
  return { meta, control: { frames, events, options } };
}

/** the floors for one key from its idle-control runs (the S2 runs with meta.floorKey = key). With no idle run the floors are 0 and the source says so. The lines are the environment assignments run.sh passes to the matrix. */
export function floorLines(runs: string[][], key: string): string[] {
  const idle: IdleControl[] = [];
  for (const lines of runs) {
    if (lines.length === 0) continue;
    const { meta, control } = idleFromRunLines(lines);
    const cell = meta.cell as { scenario?: string } | null | undefined;
    if (meta.floorKey === key && cell?.scenario === "S2") idle.push(control);
  }
  if (idle.length === 0) {
    return [
      "JITTER_FOLLOW_FLOOR=0",
      "JITTER_PAIR_NOISE_FLOOR=0",
      `JITTER_FLOOR_SOURCE=none: no idle-control runs for ${key}; the floors are 0 and the cells say so`,
    ];
  }
  const floor = measureCellFloor(idle);
  return [
    `JITTER_FOLLOW_FLOOR=${floor.followFloor}`,
    `JITTER_PAIR_NOISE_FLOOR=${floor.pairNoiseFloor}`,
    `JITTER_FLOOR_SOURCE=idle control, ${idle.length} run(s), ${floor.judgedPairs} judged pair(s)`,
  ];
}

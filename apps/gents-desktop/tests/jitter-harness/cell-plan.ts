/* The matrix cells. Pure (no browser): the stream spec builds one Playwright
   describe per emulation group from these cells, and run.sh lists them (--list).

   Scenarios: S1 a streaming reply, S2 idle (no stream, no input; the control
   whose noise floors the other cells use), S3 wheel scrolling during a stream,
   S4 typing in the composer during a stream, S5 scrolled back while a reply
   streams.

   Zoom is the app's page zoom on a 1x screen (screenScale 1). It is emulated by arm:
   - `dsf`: deviceScaleFactor = zoom (the page reports devicePixelRatio = zoom);
   - `none`: zoom 1, the control, one run;
   - `dsf2`: the DSF 2 reference (screenScale 2, zoom 1, viewport 1280x900), to
     compare against a 2x display;
   - `css`: deviceScaleFactor 1 and documentElement.style.zoom = zoom. OFF by
     default: no plan, matrix or subset contains it. It is only built when
     asked for by name (JITTER_ARM=css) and every such cell carries
     CSS_ARM_CAVEAT, because CSS zoom is not faithful for this app (the real
     app uses native page zoom).
   The viewport is the screen divided by the zoom, floored: 1920x1080 at zoom 1 gives 1745x981 at
   1.1 and 1536x864 at 1.25. Viewport B (2560x1440 screen, 2048x1152 at 1.25) is one control. */

/** the label every CSS-zoom cell carries, in its meta and in the runner's output */
export const CSS_ARM_CAVEAT =
  "not faithful for this app; the real app uses native page zoom";

export type Scenario = "S1" | "S2" | "S3" | "S4" | "S5";
export type Arm = "css" | "dsf" | "none" | "dsf2";
export type Script = "prose" | "mixed" | "none";
export type ViewportKind = "A" | "B" | "REF";
export type ChunkArm = "base" | "big1" | "big2" | "none";

export type Cell = {
  /** the cell's name: the Playwright title suffix (jitter-cell <id>) and the run.sh subset key */
  id: string;
  scenario: Scenario;
  script: Script;
  zoom: number;
  arm: Arm;
  viewport: ViewportKind;
  rm: boolean;
  chunk: ChunkArm;
  /** the display's own scale: 1 on a 1x screen, 2 in the DSF 2 reference */
  screenScale: number;
  /** the emulated device pixel ratio (the arm's DSF) */
  dsf: number;
  /** the CSS zoom applied to the document (arm css only), else 1 */
  cssZoom: number;
  width: number;
  height: number;
  /** the idle control's key: cells with the same key share one control's floors */
  floorKey: string;
  /** set on CSS-zoom cells only: CSS_ARM_CAVEAT */
  caveat?: string;
};

/** the viewport for a zoom and a kind: A is the screen divided by the zoom (floored), B the 2560x1440 screen at zoom 1.25, REF the 1280x900 DSF 2 reference */
export function viewportFor(
  zoom: number,
  kind: ViewportKind,
): { width: number; height: number } {
  if (kind === "REF") return { width: 1280, height: 900 };
  if (kind === "B")
    return { width: Math.floor(2560 / zoom), height: Math.floor(1440 / zoom) };
  return { width: Math.floor(1920 / zoom), height: Math.floor(1080 / zoom) };
}

export function floorKeyOf(
  arm: Arm,
  zoom: number,
  rm: boolean,
  viewport: ViewportKind,
): string {
  return `${arm}|${zoom}|${rm ? "rmon" : "rmoff"}|${viewport}`;
}

export function makeCell(
  scenario: Scenario,
  script: Script,
  zoom: number,
  arm: Arm,
  viewport: ViewportKind,
  rm: boolean,
  chunk: ChunkArm,
): Cell {
  const size = viewportFor(zoom, viewport);
  const dsf = arm === "dsf" ? zoom : arm === "dsf2" ? 2 : 1;
  const id = [
    scenario,
    script,
    `z${zoom}`,
    arm,
    rm ? "rmon" : "rmoff",
    chunk,
    viewport,
  ].join("-");
  return {
    id,
    scenario,
    script,
    zoom,
    arm,
    viewport,
    rm,
    chunk,
    screenScale: arm === "dsf2" ? 2 : 1,
    dsf,
    cssZoom: arm === "css" ? zoom : 1,
    width: size.width,
    height: size.height,
    floorKey: floorKeyOf(arm, zoom, rm, viewport),
    ...(arm === "css" ? { caveat: CSS_ARM_CAVEAT } : {}),
  };
}

const BOTH = [true, false] as const;
const ZOOMS = [1.1, 1.25] as const;
/* the zoom arms the plans use; the CSS-zoom arm is deliberately absent (see the top of this file) */
const ARMS = ["dsf"] as const;

/** the 42-cell small matrix: S1 24, S2 6, S3 4, S4 4, S5 4 */
export function smallPlan(): Cell[] {
  const cells: Cell[] = [];
  /* S1 streaming, base chunk, prose and mixed scripts */
  for (const script of ["prose", "mixed"] as const) {
    for (const zoom of ZOOMS)
      for (const arm of ARMS)
        for (const rm of BOTH)
          cells.push(makeCell("S1", script, zoom, arm, "A", rm, "base"));
    for (const rm of BOTH)
      cells.push(makeCell("S1", script, 1, "none", "A", rm, "base"));
    for (const rm of BOTH)
      cells.push(makeCell("S1", script, 1, "dsf2", "REF", rm, "base"));
    for (const arm of ARMS)
      cells.push(makeCell("S1", script, 1.25, arm, "B", true, "base"));
  }
  /* S1 larger chunks, mixed script, reduced motion on (the reported setup) */
  for (const zoom of ZOOMS)
    for (const arm of ARMS)
      for (const chunk of ["big1", "big2"] as const)
        cells.push(makeCell("S1", "mixed", zoom, arm, "A", true, chunk));
  for (const chunk of ["big1", "big2"] as const)
    cells.push(makeCell("S1", "mixed", 1, "none", "A", true, chunk));
  /* S2 idle: no stream, no input */
  for (const zoom of ZOOMS)
    for (const arm of ARMS)
      for (const rm of BOTH)
        cells.push(makeCell("S2", "none", zoom, arm, "A", rm, "none"));
  for (const rm of BOTH) cells.push(makeCell("S2", "none", 1, "none", "A", rm, "none"));
  /* S3 wheel, S4 typing, S5 scrolled-back: zoom 1.25 and zoom 1, RM both */
  for (const scenario of ["S3", "S4", "S5"] as const) {
    const script: Script = scenario === "S5" ? "mixed" : "none";
    const chunk: ChunkArm = scenario === "S5" ? "base" : "none";
    for (const arm of ARMS)
      for (const rm of BOTH)
        cells.push(makeCell(scenario, script, 1.25, arm, "A", rm, chunk));
    for (const rm of BOTH)
      cells.push(makeCell(scenario, script, 1, "none", "A", rm, chunk));
  }
  return cells;
}

/** the full matrix: every scenario at every zoom, both scripts for S1, and all chunk arms; the small matrix is a subset. No CSS-zoom cells. */
export function fullPlan(): Cell[] {
  const cells = new Map<string, Cell>();
  for (const cell of smallPlan()) cells.set(cell.id, cell);
  for (const zoom of [1.1, 1.25, 1] as const) {
    const arms: Arm[] = zoom === 1 ? ["none"] : [...ARMS];
    for (const arm of arms) {
      for (const rm of BOTH) {
        for (const script of ["prose", "mixed"] as const) {
          for (const chunk of ["base", "big1", "big2"] as const) {
            if (chunk !== "base" && !rm) continue;
            const cell = makeCell("S1", script, zoom, arm, "A", rm, chunk);
            cells.set(cell.id, cell);
          }
        }
        for (const scenario of ["S2", "S3", "S4", "S5"] as const) {
          const script: Script = scenario === "S5" ? "mixed" : "none";
          const chunk: ChunkArm = scenario === "S5" ? "base" : "none";
          const cell = makeCell(scenario, script, zoom, arm, "A", rm, chunk);
          cells.set(cell.id, cell);
        }
      }
    }
  }
  return [...cells.values()];
}

/** the headline cells (the reported setup): zoom 1.1 and 1.25, reduced motion on, viewport A, the DSF arm; the S1 chunk axis is included */
export function headlineCells(cells: Cell[]): Cell[] {
  return cells.filter(
    (cell) => cell.rm && cell.viewport === "A" && cell.zoom !== 1 && cell.arm === "dsf",
  );
}

export type Subset = "all" | "headline";

/** the cells to run: the small or full plan, narrowed to a subset, or to named cell ids */
export function selectCells(
  matrix: "small" | "full",
  subset: Subset,
  ids?: string[],
): Cell[] {
  let cells = matrix === "full" ? fullPlan() : smallPlan();
  if (subset === "headline") cells = headlineCells(cells);
  if (ids && ids.length > 0) {
    const wanted = new Set(ids);
    const known = new Set(cells.map((c) => c.id));
    for (const id of wanted) {
      if (!known.has(id))
        throw new Error(`unknown cell id for this matrix and subset: ${id}`);
    }
    cells = cells.filter((c) => wanted.has(c.id));
  }
  return cells;
}

/** The environment's custom cell (JITTER_ARM, JITTER_ZOOM, JITTER_SCREEN, JITTER_SCREEN_SCALE, JITTER_VIEWPORT): one cell built from the settings, not from the plan. Its values go into meta like the plan's. The viewport is the screen over the zoom, floored, unless JITTER_VIEWPORT gives it ("WxH"). This is the only way to select the CSS-zoom arm (JITTER_ARM=css); such a cell carries CSS_ARM_CAVEAT. */
export function customCell(env: {
  arm?: string;
  zoom?: string;
  screen?: string;
  screenScale?: string;
  viewport?: string;
  scenario?: string;
  rm?: string;
  chunk?: string;
}): Cell {
  const zoom = env.zoom ? Number(env.zoom) : 1;
  if (!Number.isFinite(zoom) || zoom <= 0)
    throw new Error("JITTER_ZOOM must be a number above 0");
  const arm = (env.arm ?? (zoom === 1 ? "none" : "dsf")) as Arm;
  if (!["css", "dsf", "none", "dsf2"].includes(arm)) {
    throw new Error("JITTER_ARM must be css, dsf, none or dsf2");
  }
  const [screenW, screenH] = (env.screen ?? "1920x1080").split("x").map(Number) as [
    number,
    number,
  ];
  if (!(screenW > 0 && screenH > 0))
    throw new Error("JITTER_SCREEN must be WxH, device pixels");
  const screenScale = env.screenScale ? Number(env.screenScale) : 1;
  if (!(screenScale > 0))
    throw new Error("JITTER_SCREEN_SCALE must be a number above 0");
  let width = Math.floor(screenW / zoom);
  let height = Math.floor(screenH / zoom);
  if (env.viewport) {
    const [w, h] = env.viewport.split("x").map(Number) as [number, number];
    if (!(w > 0 && h > 0)) throw new Error("JITTER_VIEWPORT must be WxH, CSS px");
    width = Math.floor(w);
    height = Math.floor(h);
  }
  const scenario = (env.scenario ?? "S1") as Scenario;
  const script: Script = scenario === "S1" || scenario === "S5" ? "mixed" : "none";
  const chunk = (env.chunk ?? (scenario === "S1" ? "base" : "none")) as ChunkArm;
  const rm = env.rm !== "off";
  const dsf = arm === "dsf" ? zoom : arm === "dsf2" ? 2 : 1;
  const id = `custom-${scenario}-z${zoom}-${arm}-${rm ? "rmon" : "rmoff"}-${width}x${height}-ss${screenScale}`;
  return {
    id,
    scenario,
    script,
    zoom,
    arm,
    viewport: "A",
    rm,
    chunk,
    screenScale,
    dsf,
    cssZoom: arm === "css" ? zoom : 1,
    width,
    height,
    floorKey: `custom|${arm}|${zoom}|${rm ? "rmon" : "rmoff"}|${width}x${height}`,
    ...(arm === "css" ? { caveat: CSS_ARM_CAVEAT } : {}),
  };
}

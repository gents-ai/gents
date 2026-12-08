/* Pure analysis of one run's recording from the session-view jitter harness. No
   browser, no DOM: the Playwright spec records frames and events in the page, and
   this file turns them into bounces, signals and contrasts. Every rule here has a
   canned-log case in analyze.test.ts.

   Positions (where the view is while the reply streams):
     P1  following the reply at the bottom (follow mode);
     P2  scrolled up, the live row still in view (read mode, a held row);
     P3  scrolled further back, the live row out of view (read mode, a held row).
   Hypotheses the matrix tests (the summariser prints a verdict for each):
     H1  a live-row shrink (a structure change in the row) moves the anchor;
     H2  having the live row in view matters (P2 against P3);
     H3  an owner scroll write, or a browser scroll carry, moves a held view;
     H4  stalls: long frames cluster near bounces;
     H5  the live-to-saved swap at the end of a reply bounces or draws extra rows.
   Older recordings ("run-2 logs": the format from before the device-pixel fields
   were added) lack the optional fields below; they still parse and analyse. */

import {
  BOUNCE_WINDOWS_MS,
  LONG_FRAME_MEDIAN_FACTOR,
  LONG_FRAME_MIN_MS,
  N_PX,
  OWNER_WRITE_LIVE_MS,
  QUIET_MS,
  READ_LINE_PX,
  RETURN_FRACTION,
  SIGNAL_LOOKBACK_MS,
  SWAP_WINDOW_MS,
  TREND_MS,
  CLUSTER_SAME_PX,
  CLUSTER_SHARE,
  FOLLOW_TOL,
  FOOT_EXCURSION_PX,
  FOOT_WINDOW_MS,
  MIN_CLUSTER_ROWS,
  MIN_JUDGED_SHARE,
  N_NOISE_M42,
  N_NOISE_RECT,
  N_SUB,
  SHIMMER_MS,
  WRITE_BIG,
  WRITE_SNAP,
} from "./thresholds";

/** one row of the drawn transcript: key, offset from the scroller's top, height */
/** key, offset from the scroller's top, height, and (optional, so run-2 logs parse) the computed translateY */
export type DrawnRow = [key: string, offset: number, height: number, ty?: number];

export type Frame = {
  i: number;
  t: number;
  dt: number;
  liveH: number | null;
  liveTop: number | null;
  liveInView: boolean;
  /** textContent length of the live row (exact only on plain prose) */
  liveLen: number | null;
  /** the live row's textContent length, for the text-committed-per-frame measurement; the same value as liveLen. Older logs carry only liveLen. */
  liveChars?: number | null;
  /** (optional) the Thinking trigger on the reply row (live, saved or stand-in). null = not recorded (run-2 logs), no reply row drawn, or rects off */
  replyThinking?: boolean | null;
  /** (optional) the height of the same reply row, CSS px; null when no reply row is identified or rects are off */
  replyH?: number | null;
  /** (optional) the draw key of the reply row the probe identified this frame (latched, or switched to by its text); null when none */
  replyKey?: string | null;
  /** the live row's text at a height change, for naming what shrank */
  liveSnippet?: string;
  /** the full live text the test has sent so far, in characters */
  targetLen: number;
  top: number;
  height: number;
  clientHeight: number;
  /** (optional) the CSS zoom the recorder divided this frame's rect lengths by, so rows and scrollTop share layout px. Absent in older logs, whose rects are zoomed under the CSS-zoom arm */
  cssZoom?: number;
  following: boolean;
  landing: boolean;
  hidden: number;
  rows: DrawnRow[];
  rowCount: number;
  /** drawn rows sharing their first 80 characters with another drawn row */
  dupHeads: number;
  /** the held row (inferred), and its offset from the reading line */
  heldKey: string | null;
  heldY: number | null;
  mutLive: number;
  mutOther: number;
  streamed: number;
  /** (optional, device-pixel field) the scroller's largest scrollTop, scrollHeight - clientHeight */
  maxTop?: number;
  /** (optional, device-pixel field) clientHeight - (live row bottom); null when no live row */
  footGap?: number | null;
  clientWidth?: number;
};

export type WriteCaller = "landCarried" | "comeToRest" | "reconcile" | "browser";

export type RunEvent =
  | {
      type: "write";
      i: number;
      t: number;
      from: number;
      to: number;
      caller: WriteCaller;
      stack: string;
      /** (optional) the writer's name, "unattributed" when the stack named none */
      writer?: string;
      kind?: "setter" | "scrollTo" | "scrollBy" | "scrollIntoView";
      /** (optional) the value read straight back, and one frame later */
      back?: number;
      back1?: number;
    }
  | { type: "hidden"; i: number; t: number; value: number }
  | {
      type: "input";
      i: number;
      t: number;
      kind: string;
      trusted: boolean;
      setup: boolean;
      /** pointer movement; a zero-movement pointer or mouse event is layout, not a hand */
      movementX?: number;
      movementY?: number;
      deltaY?: number;
    }
  | { type: "scroll"; i: number; t: number; top: number }
  | {
      type: "store";
      i: number;
      t: number;
      sent: string;
      total: number;
      tokenKind: "token" | "cut" | "action";
    }
  | {
      type: "bridge";
      t: number;
      command: string;
      durationMs: number;
      outcome?: string;
      mode?: string;
      deliveredChars?: number;
    }
  | { type: "resize"; i: number; t: number; h: number }
  | { type: "commit"; t: number; phase: string; actualDurationMs: number }
  | { type: "mark"; i: number; t: number; name: string }
  | { type: "longtask"; t: number; duration: number };

export type Bounce = {
  window: number;
  startT: number;
  endT: number;
  startI: number;
  endI: number;
  firstPx: number;
  returnPx: number;
  sizePx: number;
  frames: number;
  signals: string[];
  shrinkAt?: string;
};

export type Reversal = { t: number; i: number; px: number; trendPx: number };

export type Options = {
  /** "follow" (P1, anchor re-picked) or "read" (P2/P3, held row) */
  mode: "follow" | "read";
  /** the window the verdicts read: the test's measured window */
  windowStartT: number;
  windowEndT: number;
  /** the time of endReply, if the run ends with a swap (H5) */
  endReplyT?: number;
  /** the held row's key in read mode (inferred, taken when input stopped) */
  heldKey?: string | null;
  /** the run's build: "dev" or "preview" (H4 is read per build) */
  build: "dev" | "preview";
  /** the probe's wall-time sampling: rect reads on or off (self-check 6 compares the two for probe overhead) */
  rects: boolean;
  /** the run's device pixel ratio (DSF); the CSS-zoom arm passes its zoom. Default 1. */
  dsf?: number;
  /** the measured maxTop residual floor of this cell's idle control, CSS px. Default 0. */
  followFloor?: number;
  /** the cell's pair noise floor, CSS px (measureCellFloor on its idle control). Whole-list events below max(N_SUB, floor) are counted apart, never dropped. Default 0. */
  pairNoiseFloor?: number;
  /** the page zoom the app applied (WKWebView pageZoom, or the CSS-zoom arm's zoom). Default 1. */
  zoom?: number;
  /** the display's own scale (1 on a 1x screen, 2 in the DSF 2 reference). Default: dsf, else 1. */
  screenScale?: number;
};

export type RunAnalysis = {
  frames: number;
  durationMs: number;
  medianDtMs: number;
  longFrames: number;
  anchorRepicks: number;
  /** anchor moves in the window, per the anchor rule for the mode */
  moves: number;
  bounces: Record<string, Bounce[]>;
  reversals: Reversal[];
  liveBounces: Record<string, Bounce[]>;
  liveBottomBounces: Record<string, Bounce[]>;
  liveShrinks: Array<{ t: number; px: number; shrinkAt: string }>;
  ownerWriteNoInput: number;
  browserWrite: number;
  inputsInWindow: number;
  layoutMoves: number;
  endSwap: {
    bounces: number;
    rowExceeds: boolean;
    dupHeads: number;
    expectedRows: number | null;
  };
  longFrameRate: { inBounceWindows: number; overall: number };
  tokensMerged: number;
  deltaAppend: number;
  inferred: string[];
  build: "dev" | "preview";
  rects: boolean;
  unexplained: number;
  failures: string[];
  /** the device-pixel checks (a) to (g); new fields only */
  devicePixels: DevicePixels;
};

const absMax = (a: number, b: number) => (Math.abs(a) >= Math.abs(b) ? a : b);

/* ---------- input ---------- */

/**
 * Layout, not a hand: a pointer or mouse move with zero movement. WebKit sends a
 * zero-movement `pointermove` together with the `mousemove` when layout shifts
 * under a still pointer (seen in earlier runs), so both are classified here.
 * Wheel, key, touch and down events are always input.
 */
export function isLayoutInput(e: Extract<RunEvent, { type: "input" }>): boolean {
  if (e.kind !== "mousemove" && e.kind !== "pointermove") return false;
  return (e.movementX ?? 0) === 0 && (e.movementY ?? 0) === 0;
}

export function inputTimes(events: RunEvent[], from: number, to: number): number[] {
  return events
    .filter(
      (e): e is Extract<RunEvent, { type: "input" }> =>
        e.type === "input" && !e.setup && !isLayoutInput(e) && e.t >= from && e.t <= to,
    )
    .map((e) => e.t);
}

/** true when input falls in [from, to] */
export function hasInput(times: number[], from: number, to: number): boolean {
  return times.some((t) => t >= from && t <= to);
}

/* ---------- moves and bounces ---------- */

export type Move = { i: number; t: number; dy: number; key?: string };

/**
 * The original definition (kept so numbers stay comparable): the value moves at
 * least N px one way, then within `windowMs` at least N px back the other way,
 * undoing at least RETURN_FRACTION of the first move, with no input in QUIET
 * before the first move through the end of the return.
 */
export function findBounces(
  moves: Move[],
  windowMs: number,
  input: number[],
): Bounce[] {
  const out: Bounce[] = [];
  let k = 0;
  while (k < moves.length) {
    const start = moves[k];
    if (Math.abs(start.dy) < N_PX) {
      k += 1;
      continue;
    }
    const dir = Math.sign(start.dy);
    let j = k;
    let first = 0;
    while (
      j < moves.length &&
      moves[j].t - start.t <= windowMs &&
      Math.sign(moves[j].dy) === dir
    ) {
      first += moves[j].dy;
      j += 1;
    }
    let ret = 0;
    let r = j;
    let endT = moves[j - 1].t;
    while (
      r < moves.length &&
      moves[r].t - start.t <= windowMs &&
      Math.sign(moves[r].dy) === -dir
    ) {
      ret += moves[r].dy;
      endT = moves[r].t;
      r += 1;
    }
    const quiet = hasInput(input, start.t - QUIET_MS, endT);
    if (
      Math.abs(first) >= N_PX &&
      Math.abs(ret) >= N_PX &&
      Math.abs(ret) >= RETURN_FRACTION * Math.abs(first) &&
      !quiet
    ) {
      out.push({
        window: windowMs,
        startT: start.t,
        endT,
        startI: start.i,
        endI: moves[Math.max(r - 1, j - 1)].i,
        firstPx: round(first),
        returnPx: round(ret),
        sizePx: round(absMax(first, ret)),
        frames: Math.max(r, j) - k,
        signals: [],
      });
      k = r;
    } else {
      k += 1;
    }
  }
  return out;
}

/**
 * The new class: any move of at least N px opposite to the net direction of the
 * preceding TREND_MS, with no input in QUIET, whatever the undo.
 */
export function findReversals(moves: Move[], input: number[]): Reversal[] {
  const out: Reversal[] = [];
  moves.forEach((m, index) => {
    if (Math.abs(m.dy) < N_PX) return;
    let trend = 0;
    for (let k = index - 1; k >= 0 && m.t - moves[k].t <= TREND_MS; k -= 1) {
      trend += moves[k].dy;
    }
    if (Math.abs(trend) < N_PX || Math.sign(trend) === Math.sign(m.dy)) return;
    if (hasInput(input, m.t - QUIET_MS, m.t)) return;
    out.push({ t: m.t, i: m.i, px: round(m.dy), trendPx: round(trend) });
  });
  return out;
}

const round = (n: number) => Math.round(n * 100) / 100;

/* ---------- anchor ---------- */

/**
 * Follow mode: the anchor is the drawn row nearest the viewport's middle. It is
 * kept while drawn and no closer row beats it by more than one row height
 * (hysteresis). A re-pick is counted. Movement is taken on the shared row.
 * Read mode: the held row, re-picked nearest the reading line if it leaves.
 */
export function anchorMoves(
  frames: Frame[],
  mode: "follow" | "read",
  heldKey: string | null,
): { moves: Move[]; repicks: number; keys: Array<string | null> } {
  const moves: Move[] = [];
  const keys: Array<string | null> = [];
  let repicks = 0;
  let current: string | null = mode === "read" ? heldKey : null;
  let prevOffsets = new Map<string, number>();
  frames.forEach((frame, index) => {
    const rows = frame.rows;
    const target = mode === "follow" ? frame.clientHeight / 2 : READ_LINE_PX;
    const distance = (row: DrawnRow) => Math.abs(row[1] + row[2] / 2 - target);
    const best = rows.reduce<DrawnRow | null>(
      (acc, row) => (acc === null || distance(row) < distance(acc) ? row : acc),
      null,
    );
    const currentRow =
      current === null ? undefined : rows.find((row) => row[0] === current);
    if (!currentRow) {
      if (current !== null) repicks += 1;
      current = best ? best[0] : null;
    } else if (
      best &&
      best[0] !== current &&
      distance(currentRow) > distance(best) + currentRow[2]
    ) {
      repicks += 1;
      current = best[0];
    }
    keys.push(current);
    const row = current === null ? undefined : rows.find((r) => r[0] === current);
    if (row && index > 0 && prevOffsets.has(row[0])) {
      const dy = row[1] - (prevOffsets.get(row[0]) ?? row[1]);
      moves.push({ i: frame.i, t: frame.t, dy, key: row[0] });
    }
    prevOffsets = new Map(rows.map((r) => [r[0], r[1]] as const));
  });
  return { moves, repicks, keys };
}

/* ---------- live row ---------- */

function liveMoves(
  frames: Frame[],
  pick: (f: Frame) => number | null,
  inView: (f: Frame) => boolean,
) {
  const moves: Move[] = [];
  for (let k = 1; k < frames.length; k += 1) {
    const a = pick(frames[k - 1]);
    const b = pick(frames[k]);
    if (a === null || b === null || !inView(frames[k])) continue;
    moves.push({ i: frames[k].i, t: frames[k].t, dy: b - a });
  }
  return moves;
}

/* ---------- long frames ---------- */

export function longFrameThreshold(frames: Frame[]): {
  median: number;
  threshold: number;
} {
  const dts = frames
    .slice(1)
    .map((f) => f.dt)
    .sort((a, b) => a - b);
  const median = dts.length ? dts[Math.floor(dts.length / 2)] : 0;
  return {
    median,
    threshold: Math.max(LONG_FRAME_MIN_MS, LONG_FRAME_MEDIAN_FACTOR * median),
  };
}

/* ---------- the run ---------- */

export function analyseRun(
  frames: Frame[],
  events: RunEvent[],
  options: Options,
): RunAnalysis {
  const input = inputTimes(events, Number.NEGATIVE_INFINITY, Number.POSITIVE_INFINITY);
  const { median, threshold } = longFrameThreshold(frames);
  /* keyed by frame.i, the same index the moves and bounces carry */
  const longIdx = new Set<number>();
  frames.forEach((f, index) => {
    if (index > 0 && f.dt > threshold) longIdx.add(f.i);
  });
  const inWindow = (t: number) => t >= options.windowStartT && t <= options.windowEndT;
  const windowFrames = frames.filter((f) => inWindow(f.t));

  const anchor = anchorMoves(windowFrames, options.mode, options.heldKey ?? null);
  const moves = anchor.moves;
  const bounces: Record<string, Bounce[]> = {};
  for (const w of BOUNCE_WINDOWS_MS) bounces[String(w)] = findBounces(moves, w, input);
  const reversals = findReversals(moves, input);

  const liveHMoves = liveMoves(
    windowFrames,
    (f) => f.liveH,
    (f) => f.liveInView,
  );
  const liveBottom = liveMoves(
    windowFrames,
    (f) =>
      f.liveTop === null || f.liveH === null
        ? null
        : f.liveTop + f.liveH - f.clientHeight,
    (f) => f.liveInView,
  );
  const liveBounces: Record<string, Bounce[]> = {};
  const liveBottomBounces: Record<string, Bounce[]> = {};
  for (const w of BOUNCE_WINDOWS_MS) {
    liveBounces[String(w)] = findBounces(liveHMoves, w, input);
    liveBottomBounces[String(w)] = findBounces(liveBottom, w, input);
  }

  // live-row shrinks, named by the first differing characters (H1)
  const liveShrinks: RunAnalysis["liveShrinks"] = [];
  /* the snippet is the row's tail; `lastTail` carries the last one seen forward */
  let lastTail = "";
  for (let k = 1; k < frames.length; k += 1) {
    const f = frames[k];
    const before = lastTail;
    if (f.liveSnippet !== undefined) lastTail = f.liveSnippet;
    if (
      f.liveH !== null &&
      frames[k - 1].liveH !== null &&
      f.liveH <= (frames[k - 1].liveH ?? 0) - N_PX &&
      inWindow(f.t)
    ) {
      liveShrinks.push({
        t: f.t,
        px: round((frames[k - 1].liveH ?? 0) - f.liveH),
        shrinkAt: diffAt(before, lastTail, {
          before: frames[k - 1].liveLen,
          after: f.liveLen,
        }),
      });
    }
  }

  // owner writes with no input, read mode only (H3)
  const writes = events.filter(
    (e): e is Extract<RunEvent, { type: "write" }> =>
      e.type === "write" && inWindow(e.t),
  );
  let ownerWriteNoInput = 0;
  let browserWrite = 0;
  if (options.mode === "read") {
    /* the times the live row grew by N px or more, for the 150 ms rule */
    const growth: number[] = [];
    for (let k = 1; k < frames.length; k += 1) {
      const grew = (frames[k].liveH ?? 0) - (frames[k - 1].liveH ?? 0);
      if (grew >= N_PX) growth.push(frames[k].t);
    }
    for (const w of writes) {
      if (w.caller === "browser" || Math.abs(w.to - w.from) < N_PX) continue;
      const liveRecent = growth.some((t) => t <= w.t && t >= w.t - OWNER_WRITE_LIVE_MS);
      if (!liveRecent && !hasInput(input, w.t - QUIET_MS, w.t + QUIET_MS))
        ownerWriteNoInput += 1;
    }
    for (let k = 1; k < frames.length; k += 1) {
      const f = frames[k];
      if (!inWindow(f.t)) continue;
      const moved = Math.abs(f.top - frames[k - 1].top);
      if (moved >= N_PX && !writes.some((w) => w.i === f.i)) browserWrite += 1;
    }
  }

  // H4: long frames near bounces against the whole run
  const bounceAll = [...bounces["200"], ...bounces["1000"]];
  const inBounce = (idx: number) =>
    bounceAll.some((b) => idx >= b.startI - 1 && idx <= b.endI + 1);
  const longInBounce = [...longIdx].filter((idx) => inBounce(idx)).length;
  const bounceSec =
    bounceAll.reduce((s, b) => s + Math.max(1, b.endT - b.startT), 0) / 1000;
  const runSec = Math.max(1, (frames.at(-1)?.t ?? 0) - (frames[0]?.t ?? 0)) / 1000;
  const longFrameRate = {
    inBounceWindows: bounceSec > 0 ? round(longInBounce / bounceSec) : 0,
    overall: round(longIdx.size / runSec),
  };

  // H5: swap bounces and duplicate or extra rows
  let endSwap: RunAnalysis["endSwap"] = {
    bounces: 0,
    rowExceeds: false,
    dupHeads: 0,
    expectedRows: null,
  };
  if (options.endReplyT !== undefined) {
    const at = options.endReplyT;
    const after = frames.filter((f) => f.t >= at && f.t <= at + SWAP_WINDOW_MS);
    const expectedFrame =
      frames.find((f) => f.t >= at + SWAP_WINDOW_MS) ?? frames.at(-1);
    const expectedRows = expectedFrame?.rowCount ?? null;
    const rowExceeds =
      expectedRows !== null && after.some((f) => f.rowCount > expectedRows);
    const dupHeads = after.reduce((s, f) => Math.max(s, f.dupHeads), 0);
    const swapBounces = bounceAll.filter(
      (b) => b.startT >= at && b.startT <= at + SWAP_WINDOW_MS,
    );
    endSwap = { bounces: swapBounces.length, rowExceeds, dupHeads, expectedRows };
  }

  // tokens merged by coalescing: released tokens minus delta states delivered
  const tokensReleased = events.filter(
    (e) => e.type === "store" && e.tokenKind === "token",
  ).length;
  const deltaAppend = events.filter(
    (e): e is Extract<RunEvent, { type: "bridge" }> =>
      e.type === "bridge" && e.outcome === "delta" && e.mode === "append",
  ).length;
  const deliveredStates = events.filter(
    (e): e is Extract<RunEvent, { type: "bridge" }> =>
      e.type === "bridge" && e.outcome === "delta",
  ).length;
  const tokensMerged = Math.max(0, tokensReleased - deliveredStates);

  // signal labelling for each bounce at its own window
  const signalsFor = (b: Bounce): string[] => {
    const signals: string[] = [];
    const shrink = liveShrinks.find(
      (s) => s.t >= b.startT - SIGNAL_LOOKBACK_MS && s.t <= b.endT,
    );
    if (shrink) {
      signals.push("liveShrink");
      b.shrinkAt = shrink.shrinkAt;
    }
    if (
      options.mode === "read" &&
      writes.some(
        (w) =>
          w.caller !== "browser" &&
          w.t >= b.startT - SIGNAL_LOOKBACK_MS &&
          w.t <= b.endT,
      )
    ) {
      signals.push("ownerWrite");
    }
    if (
      longIdx.size &&
      [...longIdx].some((idx) => idx >= b.startI - 1 && idx <= b.endI + 1)
    ) {
      signals.push("longFrame");
    }
    return signals;
  };
  for (const list of Object.values(bounces))
    for (const b of list) b.signals = signalsFor(b);
  for (const list of Object.values(liveBounces))
    for (const b of list) b.signals = ["liveRow"];

  const unexplained = bounces["1000"].filter((b) => b.signals.length === 0).length;
  const failures: string[] = [];
  const longs = [...longIdx].length;
  const inferred = [
    "mode (follow/read) beyond data-following",
    "held row",
    "exact revealed length outside plain prose",
    "component render counts",
  ];
  return {
    frames: frames.length,
    durationMs: round((frames.at(-1)?.t ?? 0) - (frames[0]?.t ?? 0)),
    medianDtMs: round(median),
    longFrames: longs,
    anchorRepicks: anchor.repicks,
    moves: moves.length,
    bounces,
    reversals,
    liveBounces,
    liveBottomBounces,
    liveShrinks,
    ownerWriteNoInput,
    browserWrite,
    inputsInWindow: input.filter((t) => inWindow(t)).length,
    layoutMoves: events.filter(
      (e): e is Extract<RunEvent, { type: "input" }> =>
        e.type === "input" && isLayoutInput(e) && inWindow(e.t),
    ).length,
    endSwap,
    longFrameRate,
    tokensMerged,
    deltaAppend,
    inferred,
    build: options.build,
    rects: options.rects,
    unexplained,
    failures,
    devicePixels: analyseDevicePixels(frames, events, options),
  };
}

/** the first characters where two live snippets differ, with a little context */
export function diffAt(
  before: string,
  after: string,
  lengths?: { before: number | null; after: number | null },
): string {
  /* the change is at the END of the row (as earlier runs showed): show the tails */
  const tail = (s: string) => JSON.stringify(s.slice(-60));
  const len = lengths
    ? ` (len ${lengths.before ?? "?"} -> ${lengths.after ?? "?"})`
    : "";
  return `before tail: ${tail(before)} | after tail: ${tail(after)}${len}`;
}

/* ---------- reveal versus delivery (self-check 3: the reveal is off with reduced motion on, on with it off) ---------- */

export type GrowthReport = {
  /** frames in the window where the live row got longer */
  growthFrames: number;
  /** growth with a delivery, store update or reasoning/tool mark in the 2 frames before */
  deliveryDriven: number;
  /** growth with none of those: the reveal loop typing out text */
  revealDriven: number;
  /** worst frames from a delivery to the row's steady length (3 frames unchanged), or null */
  maxSettleFrames: number | null;
  /** deliveries that reached a steady length inside the run */
  settledDeliveries: number;
};

/** when each delivery is complete: a delta or full read ends at start + duration; a store update or a marked action is its own time */
function deliveryTimes(events: RunEvent[]): number[] {
  const out: number[] = [];
  for (const e of events) {
    if (e.type === "bridge" && e.outcome === "delta") out.push(e.t + e.durationMs);
    if (
      e.type === "bridge" &&
      (e.command === "fetchSessionSnapshot" || e.command === "fetchSessionRows")
    ) {
      out.push(e.t + e.durationMs);
    }
    if (e.type === "store") out.push(e.t);
    if (e.type === "mark" && (e.name === "reasoning" || e.name.startsWith("tool-")))
      out.push(e.t);
  }
  return out.sort((a, b) => a - b);
}

export function growthClasses(
  frames: Frame[],
  events: RunEvent[],
  fromT: number,
  toT: number,
): GrowthReport {
  const deliveries = deliveryTimes(events);
  const inRange = (t: number) => t >= fromT && t <= toT;
  let growthFrames = 0;
  let deliveryDriven = 0;
  let revealDriven = 0;
  for (let k = 1; k < frames.length; k += 1) {
    const f = frames[k];
    const p = frames[k - 1];
    if (!inRange(f.t) || f.liveLen === null || p.liveLen === null) continue;
    if (f.liveLen <= p.liveLen) continue;
    growthFrames += 1;
    const from = frames[Math.max(0, k - 2)].t;
    if (deliveries.some((d) => d >= from && d <= f.t)) deliveryDriven += 1;
    else revealDriven += 1;
  }

  let maxSettle: number | null = null;
  let settled = 0;
  for (const d of deliveries) {
    if (!inRange(d)) continue;
    const k0 = frames.findIndex((f) => f.t >= d);
    if (k0 < 0) continue;
    let found = -1;
    for (let j = k0; j + 2 < frames.length; j += 1) {
      const a = frames[j].liveLen;
      if (a !== null && a === frames[j + 1].liveLen && a === frames[j + 2].liveLen) {
        found = j;
        break;
      }
    }
    if (found < 0) continue;
    settled += 1;
    const span = found - k0;
    maxSettle = maxSettle === null ? span : Math.max(maxSettle, span);
  }
  return {
    growthFrames,
    deliveryDriven,
    revealDriven,
    maxSettleFrames: maxSettle,
    settledDeliveries: settled,
  };
}

/** reduced motion ON: the reveal is off (no reveal-driven growth) and the row settles within 2 frames of each delivery */
export function revealPassOn(report: GrowthReport, rmMatches: boolean): boolean {
  return rmMatches && report.revealDriven <= 1 && (report.maxSettleFrames ?? 0) <= 2;
}

/** reduced motion OFF: the media query did not match and the reveal typed out at least 10 frames of growth */
export function revealPassOff(report: GrowthReport, rmMatches: boolean): boolean {
  return !rmMatches && report.revealDriven >= 10;
}

/* ---------- device-pixel checks ----------
   None of these feeds the bounce outputs above, so run-2 numbers are unchanged
   (N_PX = 2 stays with the old lists). Pure: no DOM. The checks, per frame pair:
     (a) whole-list moves: the stable rows move together by an amount the scroll does not explain;
     (b) content-space shift: stable rows above the live row move in content space, or by their own translateY;
     (c) scroll with no content change: idle scroll, follow residual, backward steps, unrecorded moves;
     (d) scroll writes: the read-back differs from the value written (snapped), and 1-2 px ping-pong;
     (e) row height flips: a row's own height changes with its offset unchanged while the live row is still;
     (f) late-commit excursion: the gap below the live row leaves its running median for one frame;
     (g) shimmers: an unexplained whole-list move undone within SHIMMER_MS;
     (h) whole-image pixel shift between captured frames (pixel.ts; analysis only). */

/** one device pixel in CSS px: u = 1 / (screenScale x zoom). With zoom 1 this is 1 / screenScale. */
export const deviceUnit = (screenScale: number, zoom = 1): number => {
  if (!(screenScale > 0) || !(zoom > 0)) {
    throw new Error("deviceUnit: screenScale and zoom must be above 0");
  }
  return 1 / (screenScale * zoom);
};

export type MoveClass = "noise" | "below" | "sub" | "devicePx" | "large";

/** check (a), move size: below N_NOISE_RECT is noise; N_NOISE_RECT to below N_SUB is not counted; N_SUB to below 0.75 u is sub-device-pixel (small, but not invisible); 0.75 u to 1.25 u is one device pixel; above is large */
export function classifyMove(abs: number, screenScale: number, zoom = 1): MoveClass {
  const u = deviceUnit(screenScale, zoom);
  if (abs < N_NOISE_RECT) return "noise";
  if (abs < N_SUB) return "below";
  if (abs < 0.75 * u) return "sub";
  if (abs <= 1.25 * u) return "devicePx";
  return "large";
}

export type Valued = { key: string; v: number };

/** the largest set of values within CLUSTER_SAME_PX of each other (check (a)) */
export function largestCluster(values: Valued[]): { keys: string[]; centre: number } {
  const sorted = [...values].sort((a, b) => a.v - b.v);
  let best: Valued[] = [];
  let start = 0;
  for (let end = 0; end < sorted.length; end += 1) {
    while (sorted[end].v - sorted[start].v > CLUSTER_SAME_PX) start += 1;
    if (end - start + 1 > best.length) best = sorted.slice(start, end + 1);
  }
  const centre = best.length ? best.reduce((s, b) => s + b.v, 0) / best.length : 0;
  return { keys: best.map((b) => b.key), centre };
}

/** the judged rule: the largest cluster has MIN_CLUSTER_ROWS rows and CLUSTER_SHARE of the shared stable rows; otherwise the frame is unjudged */
export function judgeWholeList(values: Valued[]): {
  judged: boolean;
  centre: number;
  size: number;
  shared: number;
} {
  const shared = values.length;
  if (shared < MIN_CLUSTER_ROWS) return { judged: false, centre: 0, size: 0, shared };
  const c = largestCluster(values);
  const size = c.keys.length;
  return {
    judged: size >= MIN_CLUSTER_ROWS && size / shared >= CLUSTER_SHARE,
    centre: c.centre,
    size,
    shared,
  };
}

type Stable = {
  key: string;
  offPrev: number;
  offCur: number;
  hPrev: number;
  hCur: number;
  tyPrev?: number;
  tyCur?: number;
};

/** rows drawn in both frames whose own height did not change ("stable" rows) */
function sharedStable(prev: Frame, cur: Frame): Stable[] {
  const before = new Map(prev.rows.map((r) => [r[0], r] as const));
  const out: Stable[] = [];
  for (const r of cur.rows) {
    const p = before.get(r[0]);
    if (!p || Math.abs(r[2] - p[2]) >= N_NOISE_RECT) continue;
    out.push({
      key: r[0],
      offPrev: p[1],
      offCur: r[1],
      hPrev: p[2],
      hCur: r[2],
      tyPrev: p[3],
      tyCur: r[3],
    });
  }
  return out;
}

export type PairSkip =
  "window" | "input" | "landing" | "hidden" | "swap" | "scrollbar" | null;

type Pair = { prev: Frame; cur: Frame; skip: PairSkip };

/** each consecutive frame pair with its exclusion reason: input within QUIET_MS, landing, a changed hidden margin, the end-of-reply swap frame and the QUIET_MS after it */
export function framePairs(
  frames: Frame[],
  events: RunEvent[],
  options: Options,
): Pair[] {
  const input = inputTimes(events, Number.NEGATIVE_INFINITY, Number.POSITIVE_INFINITY);
  const swapAt = options.endReplyT;
  const out: Pair[] = [];
  for (let k = 1; k < frames.length; k += 1) {
    const prev = frames[k - 1];
    const cur = frames[k];
    let skip: PairSkip = null;
    if (cur.t < options.windowStartT || cur.t > options.windowEndT) skip = "window";
    else if (hasInput(input, cur.t - QUIET_MS, cur.t)) skip = "input";
    else if (cur.landing || prev.landing) skip = "landing";
    else if (cur.hidden !== prev.hidden) skip = "hidden";
    else if (swapAt !== undefined && cur.t >= swapAt && cur.t <= swapAt + QUIET_MS)
      skip = "swap";
    else if (
      cur.clientWidth !== undefined &&
      prev.clientWidth !== undefined &&
      cur.clientWidth !== prev.clientWidth
    )
      skip = "scrollbar";
    out.push({ prev, cur, skip });
  }
  return out;
}

/** follow residual r = dTop - dMaxTop (check (c)); null when maxTop was not recorded */
export function followResidual(prev: Frame, cur: Frame): number | null {
  if (prev.maxTop === undefined || cur.maxTop === undefined) return null;
  return cur.top - prev.top - (cur.maxTop - prev.maxTop);
}

/** check (a): explained by what the scroll should have been. Follow: scrollTop moved as far as the follow target (maxTop). Read: the held row's content-space position unchanged. Null when the target cannot be read. */
export function explainedBy(
  prev: Frame,
  cur: Frame,
  mode: "follow" | "read",
  heldKey: string | null,
  floor: number,
): boolean | null {
  if (mode === "follow") {
    const r = followResidual(prev, cur);
    if (r === null) return null;
    return Math.abs(r) <= FOLLOW_TOL + floor;
  }
  const key = heldKey ?? cur.heldKey;
  if (!key) return null;
  const a = prev.rows.find((row) => row[0] === key);
  const b = cur.rows.find((row) => row[0] === key);
  if (!a || !b) return null;
  return Math.abs(b[1] + cur.top - (a[1] + prev.top)) <= N_NOISE_RECT;
}

export type WholeEvent = {
  i: number;
  t: number;
  /** the cluster's centre: the common move of the rows, CSS px */
  m: number;
  cls: MoveClass;
  explained: boolean | null;
  /** maxTop fell by N_SUB or more: clamping, reported apart */
  clamped: boolean;
  writeFrame: boolean;
};

/** (a): every judged frame pair whose common move is at least N_SUB */
function wholeEvents(
  pairs: Pair[],
  options: Options,
  writeFrames: Set<number>,
): { judged: number; events: WholeEvent[] } {
  const scale = options.screenScale ?? options.dsf ?? 1;
  const zoom = options.zoom ?? 1;
  const floor = options.followFloor ?? 0;
  let judged = 0;
  const events: WholeEvent[] = [];
  for (const { prev, cur, skip } of pairs) {
    if (skip !== null) continue;
    const stable = sharedStable(prev, cur);
    const j = judgeWholeList(
      stable.map((s) => ({ key: s.key, v: s.offCur - s.offPrev })),
    );
    if (!j.judged) continue;
    judged += 1;
    const cls = classifyMove(Math.abs(j.centre), scale, zoom);
    if (cls === "noise" || cls === "below") continue;
    const clamped =
      cur.maxTop !== undefined &&
      prev.maxTop !== undefined &&
      cur.maxTop - prev.maxTop <= -N_SUB;
    events.push({
      i: cur.i,
      t: cur.t,
      m: j.centre,
      cls,
      explained: explainedBy(prev, cur, options.mode, options.heldKey ?? null, floor),
      clamped,
      writeFrame: writeFrames.has(cur.i),
    });
  }
  return { judged, events };
}

/** (g): an unexplained whole-list move undone (net below N_SUB) within SHIMMER_MS with no input between */
export function countShimmers(events: WholeEvent[], input: number[]): number {
  const list = events
    .filter((e) => e.explained === false && !e.clamped)
    .sort((a, b) => a.t - b.t);
  let n = 0;
  for (let a = 0; a < list.length; a += 1) {
    let acc = list[a].m;
    for (
      let b = a + 1;
      b < list.length && list[b].t - list[a].t <= SHIMMER_MS;
      b += 1
    ) {
      if (hasInput(input, list[a].t, list[b].t)) break;
      acc += list[b].m;
      if (Math.abs(acc) < N_SUB) {
        n += 1;
        a = b;
        break;
      }
    }
  }
  return n;
}

/** (b): stable rows above the live row, content-space change (rect half) and the rows' own translateY (m42 half, list-offset attribution) */
function contentShift(pairs: Pair[]): {
  rectEvents: number;
  listOffsetEvents: number | null;
} {
  let rect = 0;
  let m42 = 0;
  let m42Known = false;
  for (const { prev, cur, skip } of pairs) {
    if (skip !== null) continue;
    const above = sharedStable(prev, cur).filter(
      (s) => cur.liveTop === null || s.offCur + s.hCur <= cur.liveTop,
    );
    const contentJudge = judgeWholeList(
      above.map((s) => ({
        key: s.key,
        v: s.offCur + cur.top - (s.offPrev + prev.top),
      })),
    );
    if (contentJudge.judged && Math.abs(contentJudge.centre) >= N_SUB) rect += 1;
    if (
      above.length &&
      above.every((s) => s.tyPrev !== undefined && s.tyCur !== undefined)
    ) {
      m42Known = true;
      const tyJudge = judgeWholeList(
        above.map((s) => ({ key: s.key, v: (s.tyCur ?? 0) - (s.tyPrev ?? 0) })),
      );
      if (tyJudge.judged && Math.abs(tyJudge.centre) >= N_NOISE_M42) m42 += 1;
    }
  }
  return { rectEvents: rect, listOffsetEvents: m42Known ? m42 : null };
}

/** (c): idle scroll (no height change, no input, top moved), follow residual, backward steps, unrecorded movement */
function scrollChecks(
  pairs: Pair[],
  mode: "follow" | "read",
  writeFrames: Set<number>,
  floor: number,
): DevicePixels["scroll"] {
  let idle = 0;
  let backward = 0;
  let unrecorded = 0;
  const residuals: number[] = [];
  for (const { prev, cur, skip } of pairs) {
    if (skip !== null) continue;
    const dTop = cur.top - prev.top;
    if (
      cur.height === prev.height &&
      cur.clientHeight === prev.clientHeight &&
      Math.abs(dTop) >= N_SUB
    ) {
      idle += 1;
    }
    const dMax =
      cur.maxTop !== undefined && prev.maxTop !== undefined
        ? cur.maxTop - prev.maxTop
        : null;
    const clamped = dMax !== null && dMax <= -N_SUB;
    if (Math.abs(dTop) >= N_SUB && !writeFrames.has(cur.i) && !clamped) unrecorded += 1;
    if (mode !== "follow") continue;
    const r = followResidual(prev, cur);
    if (r === null || dMax === null) continue;
    if (!clamped) residuals.push(r);
    if (dTop <= -N_SUB && dMax >= 0) backward += 1;
  }
  const sorted = [...residuals].sort((a, b) => a - b);
  const at = (p: number) =>
    sorted.length
      ? sorted[Math.min(sorted.length - 1, Math.floor(p * sorted.length))]
      : null;
  return {
    idleEvents: idle,
    followResidual: sorted.length
      ? {
          n: sorted.length,
          median: round(at(0.5) ?? 0),
          p05: round(at(0.05) ?? 0),
          p95: round(at(0.95) ?? 0),
          maxAbs: round(Math.max(...sorted.map(Math.abs))),
          maxAbsMinusFloor: round(Math.max(...sorted.map((r) => Math.abs(r - floor)))),
        }
      : null,
    backwardSteps: backward,
    unrecordedMoves: unrecorded,
  };
}

/** (e): a row whose own height changed by N_SUB or more with its own offset unchanged, in a frame where the live row did not change; the rows below that moved by the same amount */
function rowFlips(pairs: Pair[]): { flips: number; rowsBelowMoved: number } {
  let flips = 0;
  let below = 0;
  for (const { prev, cur, skip } of pairs) {
    if (skip !== null || cur.liveH !== prev.liveH) continue;
    const before = new Map(prev.rows.map((r) => [r[0], r] as const));
    for (const r of cur.rows) {
      const p = before.get(r[0]);
      if (!p) continue;
      const dh = r[2] - p[2];
      if (Math.abs(dh) < N_SUB || Math.abs(r[1] - p[1]) >= N_NOISE_RECT) continue;
      flips += 1;
      for (const s of cur.rows) {
        const q = before.get(s[0]);
        if (!q || s[1] <= r[1]) continue;
        if (Math.abs(s[1] - q[1] - dh) < N_SUB) below += 1;
      }
    }
  }
  return { flips, rowsBelowMoved: below };
}

const medianOf = (xs: number[]): number => {
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.floor(s.length / 2)];
};

/** (f): footGap leaves its running median (FOOT_WINDOW_MS) by FOOT_EXCURSION_PX for one frame, comes back the next, and the live row grew in that frame. Follow mode only. */
export function footExcursions(frames: Frame[], options: Options): number {
  if (options.mode !== "follow") return 0;
  const gap = (f: Frame): number | null =>
    f.footGap !== undefined
      ? f.footGap
      : f.liveTop !== null && f.liveH !== null
        ? f.clientHeight - (f.liveTop + f.liveH)
        : null;
  let n = 0;
  for (let k = 1; k + 1 < frames.length; k += 1) {
    const f = frames[k];
    if (f.t < options.windowStartT || f.t > options.windowEndT) continue;
    const g = gap(f);
    const gNext = gap(frames[k + 1]);
    if (g === null || gNext === null) continue;
    const past = frames
      .slice(0, k)
      .filter((p) => p.t >= f.t - FOOT_WINDOW_MS)
      .map(gap)
      .filter((x): x is number => x !== null);
    if (!past.length) continue;
    const med = medianOf(past);
    const grew =
      f.liveH !== null &&
      frames[k - 1].liveH !== null &&
      f.liveH > (frames[k - 1].liveH ?? 0);
    if (
      Math.abs(g - med) >= FOOT_EXCURSION_PX &&
      Math.abs(gNext - med) < FOOT_EXCURSION_PX &&
      grew
    ) {
      n += 1;
    }
  }
  return n;
}

/** write read-back and ping-pong (d); writes in the window only */
function writeChecks(events: RunEvent[], options: Options): DevicePixels["writes"] {
  const writes = events
    .filter((e): e is Extract<RunEvent, { type: "write" }> => e.type === "write")
    .filter((e) => e.t >= options.windowStartT && e.t <= options.windowEndT)
    .sort((a, b) => a.t - b.t);
  const byWriter: Record<string, number> = {};
  for (const w of writes) {
    const name = w.writer ?? (w.caller === "browser" ? "unattributed" : w.caller);
    byWriter[name] = (byWriter[name] ?? 0) + 1;
  }
  const diffs = writes
    .filter((w) => w.back !== undefined)
    .map((w) => (w.back ?? w.to) - w.to);
  let pingPong = 0;
  for (let k = 2; k < writes.length; k += 1) {
    const a = writes[k - 2].to;
    const b = writes[k - 1].to;
    const c = writes[k].to;
    const up1 = b - a;
    const up2 = c - b;
    if (
      Math.sign(up1) !== 0 &&
      Math.sign(up2) !== 0 &&
      Math.sign(up1) !== Math.sign(up2) &&
      Math.abs(up1) >= 1 &&
      Math.abs(up1) <= 2 &&
      Math.abs(up2) >= 1 &&
      Math.abs(up2) <= 2
    ) {
      pingPong += 1;
    }
  }
  const deliveries = events.filter(
    (e) =>
      e.type === "store" && e.t >= options.windowStartT && e.t <= options.windowEndT,
  ).length;
  return {
    total: writes.length,
    byWriter,
    withReadback: diffs.length,
    snapped: diffs.filter((d) => Math.abs(d) >= WRITE_SNAP).length,
    big: diffs.filter((d) => Math.abs(d) >= WRITE_BIG).length,
    maxAbsDiff: diffs.length ? round(Math.max(...diffs.map(Math.abs))) : null,
    pingPong,
    perDelivery: deliveries ? round(writes.length / deliveries) : null,
  };
}

export type DevicePixels = {
  dsf: number;
  screenScale: number;
  zoom: number;
  unitPx: number;
  followFloor: number;
  pairNoiseFloor: number;
  eligibleFrames: number;
  excluded: Record<string, number>;
  /** whole-list judged share of eligible frames */
  judgedShare: number | null;
  inconclusive: boolean;
  wholeList: {
    unexplained: { sub: number; devicePx: number; large: number; total: number };
    explained: { sub: number; devicePx: number; large: number; total: number };
    noTarget: number;
    clamped: number;
    unexplainedPerSec: number;
    explainedPerSec: number;
    unexplainedOnWriteFrames: number;
    unexplainedWriteShare: number | null;
    shimmers: number;
    shimmersPerSec: number;
    /** whole-list moves at or above N_SUB but below the cell's pair noise floor: count and largest size, CSS px */
    belowFloor: { count: number; maxAbs: number };
  };
  contentShift: { rectEvents: number; listOffsetEvents: number | null };
  scroll: {
    idleEvents: number;
    followResidual: {
      n: number;
      median: number;
      p05: number;
      p95: number;
      maxAbs: number;
      maxAbsMinusFloor: number;
    } | null;
    backwardSteps: number;
    unrecordedMoves: number;
  };
  writes: {
    total: number;
    byWriter: Record<string, number>;
    withReadback: number;
    snapped: number;
    big: number;
    maxAbsDiff: number | null;
    pingPong: number;
    perDelivery: number | null;
  };
  rowFlips: { flips: number; rowsBelowMoved: number };
  footExcursions: number;
  /** text committed per frame in this run's window; a measurement, not a check */
  chunk: ChunkGrowth;
};

/** the device-pixel analysis of one run. Every number is per run; the summariser makes the cell tables. */
export function analyseDevicePixels(
  frames: Frame[],
  events: RunEvent[],
  options: Options,
): DevicePixels {
  const dsf = options.dsf ?? 1;
  const scale = options.screenScale ?? options.dsf ?? 1;
  const zoom = options.zoom ?? 1;
  const floor = options.followFloor ?? 0;
  const pairs = framePairs(frames, events, options);
  const eligible = pairs.filter((p) => p.skip === null);
  const excluded: Record<string, number> = {};
  for (const p of pairs) {
    if (p.skip !== null) excluded[p.skip] = (excluded[p.skip] ?? 0) + 1;
  }
  const writeFrames = new Set(
    events
      .filter((e): e is Extract<RunEvent, { type: "write" }> => e.type === "write")
      .map((e) => e.i),
  );
  const wholeAll = wholeEvents(pairs, options, writeFrames);
  /* an event counts only above max(N_SUB, the cell's floor); the rest is reported, not dropped */
  const cut = Math.max(N_SUB, options.pairNoiseFloor ?? 0);
  const belowList = wholeAll.events.filter((e) => Math.abs(e.m) < cut);
  const whole = {
    judged: wholeAll.judged,
    events: wholeAll.events.filter((e) => Math.abs(e.m) >= cut),
  };
  const input = inputTimes(events, Number.NEGATIVE_INFINITY, Number.POSITIVE_INFINITY);
  const durSec = Math.max(1, (options.windowEndT - options.windowStartT) / 1000);
  const unexp = whole.events.filter((e) => e.explained === false && !e.clamped);
  const expl = whole.events.filter((e) => e.explained === true);
  const count = (list: WholeEvent[]) => ({
    sub: list.filter((e) => e.cls === "sub").length,
    devicePx: list.filter((e) => e.cls === "devicePx").length,
    large: list.filter((e) => e.cls === "large").length,
    total: list.length,
  });
  const judgedShare = eligible.length ? whole.judged / eligible.length : null;
  const shimmers = countShimmers(whole.events, input);
  return {
    dsf,
    screenScale: scale,
    zoom,
    unitPx: round(deviceUnit(scale, zoom)),
    followFloor: floor,
    pairNoiseFloor: round(options.pairNoiseFloor ?? 0),
    eligibleFrames: eligible.length,
    excluded,
    judgedShare: judgedShare === null ? null : round(judgedShare),
    inconclusive: judgedShare === null || judgedShare < MIN_JUDGED_SHARE,
    wholeList: {
      unexplained: count(unexp),
      explained: count(expl),
      noTarget: whole.events.filter((e) => e.explained === null).length,
      clamped: whole.events.filter((e) => e.clamped).length,
      unexplainedPerSec: round(unexp.length / durSec),
      explainedPerSec: round(expl.length / durSec),
      unexplainedOnWriteFrames: unexp.filter((e) => e.writeFrame).length,
      unexplainedWriteShare: unexp.length
        ? round(unexp.filter((e) => e.writeFrame).length / unexp.length)
        : null,
      shimmers,
      shimmersPerSec: round(shimmers / durSec),
      belowFloor: {
        count: belowList.length,
        maxAbs: belowList.length
          ? round(Math.max(...belowList.map((e) => Math.abs(e.m))))
          : 0,
      },
    },
    contentShift: contentShift(pairs),
    scroll: scrollChecks(pairs, options.mode, writeFrames, floor),
    writes: writeChecks(events, options),
    rowFlips: rowFlips(pairs),
    footExcursions: footExcursions(frames, options),
    chunk: chunkGrowth(frames, options),
  };
}

/* ---------- text committed per frame, by chunk arm (characters per token) ---------- */

/** what the app committed per frame in a stream cell; a measurement, not a pass/fail check */
export type ChunkGrowth = {
  /** consecutive frame pairs in the window with a live row in both frames */
  pairs: number;
  /** live-row characters gained per frame, signed (a retraction is negative) */
  charsPerFrame: { median: number; p90: number; max: number } | null;
  /** share of those frames on which the live row grew */
  shareGrowing: number | null;
  /** deliveries the bridge made per frame: the change in `streamed` */
  deliveriesPerFrame: { mean: number; max: number } | null;
  /** characters the bridge sent per frame: the change in `targetLen` */
  sentPerFrame: { median: number; p90: number; max: number } | null;
};

/** nearest-rank quantile of a sorted, non-empty list */
const nearestRank = (sorted: number[], q: number): number =>
  sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil(q * sorted.length) - 1))];

const spread = (xs: number[]) => {
  if (!xs.length) return null;
  const sorted = [...xs].sort((a, b) => a - b);
  return {
    median: round(nearestRank(sorted, 0.5)),
    p90: round(nearestRank(sorted, 0.9)),
    max: round(sorted[sorted.length - 1]),
  };
};

/** the per-frame growth of the live row and of the deliveries, over the run's window. The row's length is `liveChars`, or `liveLen` on older logs (the same value). Frames without a live row are skipped. */
export function chunkGrowth(frames: Frame[], options: Options): ChunkGrowth {
  const inWindow = (f: Frame) =>
    f.t >= options.windowStartT && f.t <= options.windowEndT;
  const chars = (f: Frame): number | null => f.liveChars ?? f.liveLen ?? null;
  const grow: number[] = [];
  const deliveries: number[] = [];
  const sent: number[] = [];
  for (let k = 1; k < frames.length; k += 1) {
    const prev = frames[k - 1];
    const cur = frames[k];
    if (!inWindow(cur)) continue;
    const a = chars(prev);
    const b = chars(cur);
    if (a === null || b === null) continue;
    grow.push(b - a);
    deliveries.push(cur.streamed - prev.streamed);
    sent.push(cur.targetLen - prev.targetLen);
  }
  const growing = grow.filter((g) => g > 0).length;
  return {
    pairs: grow.length,
    charsPerFrame: spread(grow),
    shareGrowing: grow.length ? round(growing / grow.length) : null,
    deliveriesPerFrame: deliveries.length
      ? {
          mean: round(deliveries.reduce((n, d) => n + d, 0) / deliveries.length),
          max: round(Math.max(...deliveries)),
        }
      : null,
    sentPerFrame: spread(sent),
  };
}

/* ---------- self-check SC11: the reveal is off with reduced motion on ---------- */

/** SC11 over one run. `pass` is null unless the run is RM on, its script is exact (plain prose), and at least one frame was judged. */
export type Sc11 = {
  /** the page's matchMedia read for prefers-reduced-motion: reduce */
  rmMatches: boolean;
  /** the script's live-row text equals the characters sent (plain prose only; markup makes textContent shorter) */
  exact: boolean;
  /** characters of the fixture's label subtracted from the live row's length (FIXTURE_LIVE_MARKER) */
  markerChars: number;
  /** frames in the window, after the first send, that carry a live row */
  judged: number;
  /** frames whose live row shows more characters than the bridge had sent */
  ahead: number;
  /** longest run of frames whose live row trails the characters sent in the previous frame */
  maxTrailRun: number;
  pass: boolean | null;
};

/** SC11: with reduced motion on, the live row never shows text that was not sent, and it trails the sends by at most one frame (React batching). Reveal-driven typing shows as a long trail run. */
export function sc11Check(
  frames: Frame[],
  rmMatches: boolean,
  range: { windowStartT: number; windowEndT: number },
  exact: boolean,
  markerChars = 0,
): Sc11 {
  const inWindow = (f: Frame) => f.t >= range.windowStartT && f.t <= range.windowEndT;
  /* the reply's own characters: the live row's length less the fixture's label, never below 0 */
  const chars = (f: Frame): number | null => {
    const raw = f.liveChars ?? f.liveLen ?? null;
    return raw === null ? null : Math.max(0, raw - markerChars);
  };
  let judged = 0;
  let ahead = 0;
  let run = 0;
  let maxTrailRun = 0;
  for (let k = 0; k < frames.length; k += 1) {
    const f = frames[k];
    /* before the first send the live row holds a fixed marker, not reply text: not judged */
    const c = inWindow(f) && f.targetLen > 0 ? chars(f) : null;
    if (c === null) {
      run = 0;
      continue;
    }
    judged += 1;
    if (c > f.targetLen) ahead += 1;
    const trailing = k > 0 && c < frames[k - 1].targetLen;
    run = trailing ? run + 1 : 0;
    maxTrailRun = Math.max(maxTrailRun, run);
  }
  const pass =
    rmMatches && exact && judged > 0 ? ahead === 0 && maxTrailRun <= 1 : null;
  return { rmMatches, exact, markerChars, judged, ahead, maxTrailRun, pass };
}

/* ---------- the per-cell noise floor, measured from the cell's idle control ---------- */

/** one idle-control run of a cell, in the same shape as a stream run */
export type IdleControl = { frames: Frame[]; events: RunEvent[]; options: Options };

/** a cell's floors, measured from its idle control(s); the largest over the runs, printed with the cell */
export type CellFloor = {
  /** the largest common-mode move of a judged frame pair in the idle control, CSS px */
  pairNoiseFloor: number;
  /** the largest follow residual in the idle control, follow mode only, clamped pairs left out, CSS px */
  followFloor: number;
  /** judged frame pairs measured */
  judgedPairs: number;
};

/** measure the floors from idle control runs. Pure: takes the runs the probe logged, so a cell's floor is never taken from its own stream. */
export function measureCellFloor(idle: IdleControl[]): CellFloor {
  let pairNoiseFloor = 0;
  let followFloor = 0;
  let judgedPairs = 0;
  for (const run of idle) {
    for (const { prev, cur, skip } of framePairs(run.frames, run.events, run.options)) {
      if (skip !== null) continue;
      const judge = judgeWholeList(
        sharedStable(prev, cur).map((s) => ({ key: s.key, v: s.offCur - s.offPrev })),
      );
      if (judge.judged) {
        judgedPairs += 1;
        pairNoiseFloor = Math.max(pairNoiseFloor, Math.abs(judge.centre));
      }
      const clamped =
        prev.maxTop !== undefined &&
        cur.maxTop !== undefined &&
        cur.maxTop - prev.maxTop <= -N_SUB;
      const r = followResidual(prev, cur);
      if (run.options.mode === "follow" && r !== null && !clamped) {
        followFloor = Math.max(followFloor, Math.abs(r));
      }
    }
  }
  /* rounded to 1e-4 CSS px: float noise (1e-14) must not print as a floor */
  const clean = (x: number) => Math.round(x * 1e4) / 1e4;
  return {
    pairNoiseFloor: clean(pairNoiseFloor),
    followFloor: clean(followFloor),
    judgedPairs,
  };
}

/* ---------- rest hold: the Thinking line held through the end-of-reply swap ---------- */

/** the window after endReply in which the held row must keep its Thinking line */
export const REST_HOLD_MS = 2500;

export type RestHold = {
  /** the endReply mark's time, or null when the run has none (the run is invalid) */
  endReplyT: number | null;
  /** any frame before endReply shows the Thinking line; null = not recorded; false = recorded, never shown */
  thinkingBefore: boolean | null;
  /** every frame in [endReply, endReply + REST_HOLD_MS] identifies the reply row and shows the line; false if any frame does not; null if any frame has no identified reply row, or none is recorded */
  thinkingHeld: boolean | null;
  /** reply-row shrinks of N_PX or more after endReply, to the end of the run. Counted only between consecutive frames that both identify the reply row; null when the run ends with no identified reply row (not 0) */
  liveShrinksAfter: number | null;
  /** owner (non-browser) writes that move scrollTop up by N_PX or more in [endReply, endReply + REST_HOLD_MS] */
  upwardWrites: number;
  /** the gate: thinkingBefore and thinkingHeld are true, and both counts are 0. A null is never a pass. */
  pass: boolean;
  /** why the gate fails; empty when it passes. A run with thinkingBefore !== true is invalid. */
  reasons: string[];
};

/** the rest-hold gate. Frames without the replyThinking field (run-2 logs) analyse as "not recorded" and never pass. Adds beside analyseRun; it does not change its output. */
export function analyseRestHold(frames: Frame[], events: RunEvent[]): RestHold {
  const mark = events.find(
    (e): e is Extract<RunEvent, { type: "mark" }> =>
      e.type === "mark" && e.name === "endReply",
  );
  const endReplyT = mark ? mark.t : null;
  if (endReplyT === null) {
    return {
      endReplyT: null,
      thinkingBefore: null,
      thinkingHeld: null,
      liveShrinksAfter: null,
      upwardWrites: 0,
      pass: false,
      reasons: ["no endReply mark: the run is invalid"],
    };
  }
  /* true if any value is true; null if none is recorded; false otherwise */
  const triBefore = (values: Array<boolean | null>): boolean | null => {
    if (values.some((v) => v === true)) return true;
    if (values.every((v) => v === null)) return null;
    return false;
  };
  const before = frames
    .filter((f) => f.t < endReplyT)
    .map((f) => f.replyThinking ?? null);
  const thinkingBefore = triBefore(before);

  /* the line is measured on the reply row whatever its type (live, saved or stand-in). A frame with no
     identified reply row is null, so the window cannot pass on frames that show nothing. */
  const heldValues = frames
    .filter((f) => f.t >= endReplyT && f.t <= endReplyT + REST_HOLD_MS)
    .map((f) => f.replyThinking ?? null);
  let thinkingHeld: boolean | null = null;
  if (heldValues.some((v) => v === false)) thinkingHeld = false;
  else if (heldValues.length > 0 && heldValues.every((v) => v === true))
    thinkingHeld = true;

  /* the same reply-row identity as replyThinking. A frame with no identified reply row
     contributes nothing (neither side of a pair). If the run ends with no identified reply row,
     the count is null, not 0. */
  let liveShrinksAfter: number | null = 0;
  for (let k = 1; k < frames.length; k += 1) {
    const f = frames[k];
    const prev = frames[k - 1];
    if (f.t < endReplyT || f.replyH == null || prev.replyH == null) continue;
    if (f.replyH <= prev.replyH - N_PX) liveShrinksAfter += 1;
  }
  const lastAfter = frames.filter((f) => f.t >= endReplyT).at(-1);
  if (!lastAfter || lastAfter.replyH == null) liveShrinksAfter = null;

  const upwardWrites = events.filter(
    (e) =>
      e.type === "write" &&
      e.caller !== "browser" &&
      e.t >= endReplyT &&
      e.t <= endReplyT + REST_HOLD_MS &&
      e.from - e.to >= N_PX,
  ).length;

  const reasons: string[] = [];
  if (thinkingBefore !== true)
    reasons.push(
      `thinkingBefore is ${thinkingBefore} (the run is invalid, not a pass)`,
    );
  if (thinkingHeld !== true) reasons.push(`thinkingHeld is ${thinkingHeld}`);
  if (liveShrinksAfter === null)
    reasons.push("liveShrinksAfter is null (the run ends with no reply row)");
  else if (liveShrinksAfter > 0)
    reasons.push(`${liveShrinksAfter} reply-row shrink(s) after endReply`);
  if (upwardWrites > 0)
    reasons.push(`${upwardWrites} upward owner write(s) after endReply`);
  return {
    endReplyT,
    thinkingBefore,
    thinkingHeld,
    liveShrinksAfter,
    upwardWrites,
    pass: reasons.length === 0,
    reasons,
  };
}

/* ---------- the rest landing, per write. Report only; not gated. ---------- */

export type RestLanding = {
  t: number;
  caller: WriteCaller;
  /** the margin carried into the landing (the frame before the write), CSS px */
  carriedPx: number;
  /** largest |change in offset| of any row drawn in both frames, CSS px */
  maxRowPx: number;
  /** the held row's change in offset, CSS px; null when it is not drawn in both frames */
  heldPx: number | null;
  /** change in scroll height across the landing, CSS px */
  scrollHeightPx: number;
  /** maxRowPx in device pixels at the run's device pixel ratio */
  maxRowDevicePx: number;
  /** maxRowDevicePx <= 1: no drawn row moved by more than one device pixel */
  withinOneDevicePx: boolean;
  /** the write's target offset, CSS px */
  to: number;
  /** the scroll offset one frame after the write (the write's back1); null when the log has none */
  back1: number | null;
  /** back1 differs from to by 1 px or more: the landing did not take */
  notTook: boolean | null;
  /** largest move of the scroll offset over the 30 frames after the landing, CSS px; null when fewer than 30 frames follow */
  motion30Px: number | null;
};

const LANDING_CALLERS: WriteCaller[] = ["comeToRest", "landCarried"];

/** For each landing write (caller comeToRest or landCarried) whose frame takes the margin to 0: the previous and current frame, compared. No frame exclusion. dsf defaults to 1. */
export function restLandings(
  frames: Frame[],
  events: RunEvent[],
  options: { dsf?: number } = {},
): RestLanding[] {
  const dsf = options.dsf ?? 1;
  const out: RestLanding[] = [];
  for (const e of events) {
    if (e.type !== "write" || !LANDING_CALLERS.includes(e.caller)) continue;
    const idx = frames.findIndex((f) => f.i === e.i);
    if (idx < 1) continue;
    const prev = frames[idx - 1];
    const cur = frames[idx];
    if (prev.hidden === 0 || cur.hidden !== 0) continue;
    const prevOffset = new Map<string, number>();
    for (const [key, offset] of prev.rows) prevOffset.set(key, offset);
    let maxRowPx = 0;
    let heldPx: number | null = null;
    for (const [key, offset] of cur.rows) {
      const before = prevOffset.get(key);
      if (before === undefined) continue;
      const delta = offset - before;
      maxRowPx = Math.max(maxRowPx, Math.abs(delta));
      if (cur.heldKey !== null && key === cur.heldKey) heldPx = delta;
    }
    const maxRowDevicePx = maxRowPx * dsf;
    const back1 = typeof e.back1 === "number" ? e.back1 : null;
    let motion30Px: number | null = null;
    if (idx + 30 < frames.length) {
      let max = 0;
      for (let k = idx + 1; k <= idx + 30; k += 1) {
        max = Math.max(max, Math.abs(frames[k].top - frames[k - 1].top));
      }
      motion30Px = max;
    }
    out.push({
      t: e.t,
      caller: e.caller,
      carriedPx: Math.abs(prev.hidden),
      maxRowPx,
      heldPx,
      scrollHeightPx: cur.height - prev.height,
      maxRowDevicePx,
      withinOneDevicePx: maxRowDevicePx <= 1 + 1e-9,
      to: e.to,
      back1,
      notTook: back1 === null ? null : Math.abs(back1 - e.to) >= 1,
      motion30Px,
    });
  }
  return out;
}

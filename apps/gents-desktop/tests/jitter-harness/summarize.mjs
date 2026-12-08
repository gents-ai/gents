// The jitter harness summariser: reads runs/*.analysis.json and selfchecks.json under the
// run folder and writes summary.json and summary.md. summary.md starts with the
// "Limits of this evidence" block. Run: node tests/jitter-harness/summarize.mjs <folder>
//
// Labels used below (see analyze.ts for the full definitions):
//   P1 / P2 / P3  positions: following the reply at the bottom / scrolled up with the live
//                 row in view / scrolled further back with the live row out of view;
//   H1 to H5      hypotheses; each verdict line in summary.md names what it tests;
//   variants a-c  how the reply ends (the live-to-saved swap) in a matrix run;
//   S1 to S5      cell-plan scenarios: S1 streaming reply, S2 idle control, S3 wheel,
//                 S4 typing, S5 scrolled back;
//   (a) to (h)    the device-pixel checks, defined in analyze.ts.

import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const dir = process.argv[2];
if (!dir || !existsSync(dir)) {
  console.error("usage: node tests/jitter-harness/summarize.mjs <JITTER_OUT folder>");
  process.exit(2);
}

const LIMITS = [
  "## Limits of this evidence",
  "",
  "- Harness bounces show only that the app's render and scroll code *can* bounce under these conditions. Absence of bounces here does not clear the real app.",
  "- This is Playwright's WebKit, headless, with synthetic wheel input. It is not the app's WKWebView, and its timing differs from the real app on a Mac.",
  "- The confirming test for any positive finding is the same scenario in the real app, run by hand (`test:ui:native:local`). A screen recording of a real bouncing session is the best evidence.",
  "- Inferred, not measured: owner mode beyond follow/not-follow, the held row, exact revealed length outside plain prose, component render counts.",
  '- The emitter (Tauri events) is not modelled; the bursts and pauses are a seeded guess. The "tokens merged by coalescing" count shows how far the cut points were merged away.',
  "- Build column: `dev` is the Vite dev server (React development build). H4 (stalls) is only indicative on dev; see the verdict text.",
  "",
];

// ---------- self-checks ----------
const selfFile = join(dir, "selfchecks.json");
const selfchecks = existsSync(selfFile)
  ? JSON.parse(readFileSync(selfFile, "utf8"))
  : {};
const selfLines = Object.entries(selfchecks).map(
  ([name, entry]) => `- ${entry.passed ? "PASS" : "FAIL"} ${name}`,
);
const selfPassed =
  Object.keys(selfchecks).length > 0 &&
  Object.values(selfchecks).every((e) => e.passed);

// ---------- runs ----------
const runsDir = join(dir, "runs");
const runs = existsSync(runsDir)
  ? readdirSync(runsDir)
      .filter((f) => f.endsWith(".analysis.json"))
      .map((f) => JSON.parse(readFileSync(join(runsDir, f), "utf8")))
  : [];
const matrix = runs.filter((r) => r.meta?.label === "matrix");
const cellKey = (r) =>
  `${r.meta.position} | ${r.meta.reducedMotion ? "on" : "off"} | ${r.meta.browser} | ${r.meta.build}`;

const median = (xs) => {
  if (!xs.length) return null;
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.floor(s.length / 2)];
};

const cells = new Map();
for (const r of matrix) {
  const key = cellKey(r);
  if (!cells.has(key)) cells.set(key, []);
  cells.get(key).push(r);
}

const rows = [];
for (const [key, list] of [...cells.entries()].sort()) {
  const b200 = list.map((r) => r.analysis.bounces["200"].length);
  const b1000 = list.map((r) => r.analysis.bounces["1000"].length);
  const sizes = list.flatMap((r) => r.analysis.bounces["1000"].map((b) => b.sizePx));
  const frames = list.flatMap((r) => r.analysis.bounces["1000"].map((b) => b.frames));
  const sig = (name) =>
    list.reduce(
      (n, r) =>
        n + r.analysis.bounces["1000"].filter((b) => b.signals.includes(name)).length,
      0,
    );
  rows.push({
    cell: key,
    runs: list.length,
    perRun200: b200.join(","),
    total1000: b1000.reduce((a, b) => a + b, 0),
    reversals: list.reduce((n, r) => n + r.analysis.reversals.length, 0),
    medianSize: median(sizes),
    maxSize: sizes.length ? Math.max(...sizes) : null,
    framesPerBounce: median(frames),
    sigH1: sig("liveShrink"),
    sigH3: sig("ownerWrite"),
    sigH4: sig("longFrame"),
    unexplained: list.reduce((n, r) => n + r.analysis.unexplained, 0),
    tokensMerged: list.reduce((n, r) => n + r.analysis.tokensMerged, 0),
    inputsInWindow: list.reduce((n, r) => n + r.analysis.inputsInWindow, 0),
    repicks: list.reduce((n, r) => n + r.analysis.anchorRepicks, 0),
  });
}

// ---------- contrasts ----------
const perRunAvg = (list, pick) =>
  list.length ? list.reduce((n, r) => n + pick(r), 0) / list.length : null;
const sel = (pos, rm) =>
  matrix.filter((r) => r.meta.position === pos && r.meta.reducedMotion === rm);
/* the prose control (self-check 1b): the gate is reduced motion ON; OFF is a finding, not a failure */
const control = runs.filter(
  (r) => r.meta.label === "sc1b" && r.meta.reducedMotion === true,
);
const controlOff = runs.filter(
  (r) => r.meta.label === "sc1b" && r.meta.reducedMotion === false,
);
const contrasts = {};
for (const rm of [false, true]) {
  const tag = rm ? "on" : "off";
  contrasts[`H1 P1 anchor bounces with liveShrink (rm ${tag})`] = perRunAvg(
    sel("P1", rm),
    (r) =>
      r.analysis.bounces["1000"].filter((b) => b.signals.includes("liveShrink")).length,
  );
  contrasts[`H2 P2 minus P3 bounces@200 per run (rm ${tag})`] =
    (perRunAvg(sel("P2", rm), (r) => r.analysis.bounces["200"].length) ?? 0) -
    (perRunAvg(sel("P3", rm), (r) => r.analysis.bounces["200"].length) ?? 0);
  contrasts[`H3 read-mode owner-write bounces per run (rm ${tag})`] = perRunAvg(
    [...sel("P2", rm), ...sel("P3", rm)],
    (r) =>
      r.analysis.bounces["1000"].filter((b) => b.signals.includes("ownerWrite")).length,
  );
  contrasts[
    `H4 long-frame rate in bounce windows minus overall, per second (rm ${tag}, build ${matrix[0]?.meta.build ?? "dev"})`
  ] = perRunAvg(
    sel("P1", rm),
    (r) => r.analysis.longFrameRate.inBounceWindows - r.analysis.longFrameRate.overall,
  );
}
contrasts["control: prose-only bounces@1000 per run (1b, rm on: the gate)"] = perRunAvg(
  control,
  (r) => r.analysis.bounces["1000"].length,
);
/* finding, not gate: the reveal retraction shows up in reduced-motion-off prose runs */
contrasts["finding: prose-only runs with a live-row shrink, rm off (1b)"] =
  `${controlOff.filter((r) => r.analysis.liveShrinks.length > 0).length} of ${controlOff.length}`;

/* self-check 6: overhead, rect reads on vs off, per position (fresh page per run) */
const overhead = ["P1", "P2", "P3"].map((position) => {
  const on = runs.filter(
    (r) =>
      r.meta.label === "sc6" && r.meta.position === position && r.meta.rects === true,
  );
  const off = runs.filter(
    (r) =>
      r.meta.label === "sc6" && r.meta.position === position && r.meta.rects === false,
  );
  return {
    position,
    longFramesRects: on[0]?.analysis.longFrames ?? null,
    longFramesNoRects: off[0]?.analysis.longFrames ?? null,
    note:
      on[0] && off[0]
        ? off[0].analysis.longFrames > 2 * on[0].analysis.longFrames + 2
          ? "rect reads may be the cost: check the probe before reading H4"
          : "no sign that rect reads cost frames"
        : "a run is missing",
  };
});
const findings = [
  ...Object.entries(selfchecks)
    .filter(([, entry]) => entry.detail?.finding)
    .map(([name, entry]) => `- ${name}: ${entry.detail.finding}`),
  /* a 1b run with the live row in view in too few frames proves nothing about it */
  ...Object.entries(selfchecks)
    .filter(([, entry]) => entry.detail?.vacuous)
    .map(
      ([name, entry]) =>
        `- VACUOUS ${name}: the live row was in view in ${entry.detail.liveFramesInView} frame(s); this pass proves nothing`,
    ),
];

const verdicts = [];
const H1 = contrasts["H1 P1 anchor bounces with liveShrink (rm off)"];
const H1ctl =
  contrasts["control: prose-only bounces@1000 per run (1b, rm on: the gate)"];
const h1Count = sel("P1", false).reduce(
  (n, r) =>
    n +
    r.analysis.bounces["1000"].filter((b) => b.signals.includes("liveShrink")).length,
  0,
);
verdicts.push(
  `H1 (structure shrinks the anchor): ${
    H1 === null
      ? "not tested"
      : H1 > 0 && H1ctl === 0
        ? `weak positive: ${h1Count} liveShrink bounce(s) in P1 rm-off runs; the prose control (rm on) is clean`
        : H1 === 0
          ? "ruled out here (no liveShrink bounces)"
          : "not separated (the prose control also bounces)"
  }`,
);
verdicts.push(
  `H2 (live row in view matters): ${contrasts["H2 P2 minus P3 bounces@200 per run (rm off)"] > 0 ? "supported (P2 bounces more)" : "not supported (no positive contrast)"}`,
);
verdicts.push(
  `H3 (owner write / browser carry): ${contrasts["H3 read-mode owner-write bounces per run (rm off)"] > 0 ? "supported in read mode" : "not testable here: P2/P3 had no bounces to attribute, so no read-mode verdict"}`,
);
const h4 =
  contrasts[
    `H4 long-frame rate in bounce windows minus overall, per second (rm off, build ${matrix[0]?.meta.build ?? "dev"})`
  ];
verdicts.push(
  `H4 (stalls): ${(matrix[0]?.meta.build ?? "dev") === "dev" ? "dev build only: indicative, no verdict about the release app" : "measured on the preview build"}; contrast ${h4 === null ? "n/a" : h4.toFixed(3)}`,
);
const swaps = {};
for (const variant of ["a", "b", "c"]) {
  const list = matrix.filter((r) => r.meta.variant === variant);
  swaps[variant] = {
    runs: list.length,
    bounces: list.reduce((n, r) => n + r.analysis.endSwap.bounces, 0),
    duplicateRows: list.reduce(
      (n, r) => n + (r.analysis.endSwap.dupHeads > 0 ? 1 : 0),
      0,
    ),
    extraRows: list.reduce((n, r) => n + (r.analysis.endSwap.rowExceeds ? 1 : 0), 0),
  };
}
verdicts.push(
  `H5 (live-to-saved swap): a=${swaps.a.bounces} swap bounces; b (if it happens)=${swaps.b.bounces}; c=${swaps.c.bounces}`,
);

const invalid = runs.filter(
  (r) => r.meta.rmMatches !== undefined && r.meta.rmMatches !== r.meta.reducedMotion,
);

// ---------- device-pixel tables (appended after the bounce output) ----------
const dpCells = new Map();
for (const r of matrix.filter((x) => x.analysis.devicePixels)) {
  const k = cellKey(r);
  if (!dpCells.has(k)) dpCells.set(k, []);
  dpCells.get(k).push(r.analysis.devicePixels);
}
const avgOf = (list, pick) =>
  list.length ? list.reduce((n, h) => n + (pick(h) ?? 0), 0) / list.length : null;
const fmt = (x, digits = 3) =>
  x === null || x === undefined ? "-" : Number(x).toFixed(digits);
const dpRows = [...dpCells.entries()].sort().map(([k, list]) => ({
  cell: k,
  runs: list.length,
  judged: avgOf(list, (h) => h.judgedShare),
  inconclusive: list.filter((h) => h.inconclusive).length,
  unexp: `${list.reduce((n, h) => n + h.wholeList.unexplained.sub, 0)}/${list.reduce((n, h) => n + h.wholeList.unexplained.devicePx, 0)}/${list.reduce((n, h) => n + h.wholeList.unexplained.large, 0)}`,
  unexpRate: avgOf(list, (h) => h.wholeList.unexplainedPerSec),
  explRate: avgOf(list, (h) => h.wholeList.explainedPerSec),
  shimmerRate: avgOf(list, (h) => h.wholeList.shimmersPerSec),
  writeShare: avgOf(list, (h) => h.wholeList.unexplainedWriteShare),
  residual: avgOf(list, (h) => h.scroll.followResidual?.median ?? null),
  backward: list.reduce((n, h) => n + h.scroll.backwardSteps, 0),
  idle: list.reduce((n, h) => n + h.scroll.idleEvents, 0),
  snapped: list.reduce((n, h) => n + h.writes.snapped, 0),
  flips: list.reduce((n, h) => n + h.rowFlips.flips, 0),
  foot: list.reduce((n, h) => n + h.footExcursions, 0),
}));
const dpSection = [
  "## Device-pixel checks per cell",
  "",
  dpRows.length
    ? "Per cell: unexplained whole-list events by size (sub-device-pixel / one device pixel / large, counts over the cell's runs), rates per second (mean per run), judged share, shimmers, share of unexplained events on write frames, follow residual median, backward steps, idle events (must be 0 in S2, the idle control), writes snapped, row flips, foot excursions. Inconclusive = judged share below MIN_JUDGED_SHARE."
    : "_No run in this folder carries the device-pixel fields. Older run-2 logs do not; runs recorded with the device-pixel probe fill them._",
  "",
  ...(dpRows.length
    ? [
        "| Cell | Runs | Judged share | Inconclusive runs | Unexplained sub/devPx/large | Unexplained per s | Explained per s | Shimmers per s | Unexplained on write frames | Follow residual median | Backward steps | Idle events | Writes snapped | Row flips | Foot excursions |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|",
        ...dpRows.map(
          (r) =>
            `| ${r.cell.replace(/ \| /g, " | ")} | ${r.runs} | ${fmt(r.judged)} | ${r.inconclusive} | ${r.unexp} | ${fmt(r.unexpRate)} | ${fmt(r.explRate)} | ${fmt(r.shimmerRate)} | ${fmt(r.writeShare)} | ${fmt(r.residual)} | ${r.backward} | ${r.idle} | ${r.snapped} | ${r.flips} | ${r.foot} |`,
        ),
      ]
    : []),
  "",
];

// ---------- text committed per frame, by chunk arm ----------
const chunkCells = new Map();
for (const r of matrix.filter((x) => x.analysis.devicePixels?.chunk)) {
  const k = `${cellKey(r)} | chunk ${r.meta.chunk ?? "base"}`;
  if (!chunkCells.has(k)) chunkCells.set(k, []);
  chunkCells.get(k).push(r.analysis.devicePixels.chunk);
}
const chunkRows = [...chunkCells.entries()].sort().map(([k, list]) => {
  const grown = list.filter((c) => c.charsPerFrame);
  const delivered = list.filter((c) => c.sentPerFrame);
  const dels = list.filter((c) => c.deliveriesPerFrame);
  return {
    cell: k,
    runs: list.length,
    pairs: list.reduce((n, c) => n + c.pairs, 0),
    median: avgOf(grown, (c) => c.charsPerFrame.median),
    p90: avgOf(grown, (c) => c.charsPerFrame.p90),
    max: grown.length ? Math.max(...grown.map((c) => c.charsPerFrame.max)) : null,
    growing: avgOf(grown, (c) => c.shareGrowing),
    deliveries: avgOf(dels, (c) => c.deliveriesPerFrame.mean),
    deliveriesMax: dels.length
      ? Math.max(...dels.map((c) => c.deliveriesPerFrame.max))
      : null,
    sentMedian: avgOf(delivered, (c) => c.sentPerFrame.median),
    sentP90: avgOf(delivered, (c) => c.sentPerFrame.p90),
    sentMax: delivered.length
      ? Math.max(...delivered.map((c) => c.sentPerFrame.max))
      : null,
  };
});
const chunkSection = [
  "## Text committed per frame, by chunk arm",
  "",
  chunkRows.length
    ? "Per cell and chunk arm: characters the live row gained per frame (median, 90th percentile, maximum, averaged over the cell's runs except the maximum), the share of frames on which it grew, deliveries per frame (mean and maximum), and characters the bridge sent per frame. A measurement, not a pass or fail: it says how large a lump the app commits in one frame. It does not say what the real daemon sends."
    : "_No run in this folder carries chunk growth. Runs recorded with the device-pixel probe fill it._",
  "",
  ...(chunkRows.length
    ? [
        "| Cell | Runs | Frame pairs | Chars per frame median | p90 | max | Share growing | Deliveries per frame mean | max | Sent per frame median | p90 | max |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|",
        ...chunkRows.map(
          (r) =>
            `| ${r.cell.replace(/ \| /g, " | ")} | ${r.runs} | ${r.pairs} | ${fmt(r.median, 1)} | ${fmt(r.p90, 1)} | ${fmt(r.max, 1)} | ${fmt(r.growing)} | ${fmt(r.deliveries, 2)} | ${fmt(r.deliveriesMax, 0)} | ${fmt(r.sentMedian, 1)} | ${fmt(r.sentP90, 1)} | ${fmt(r.sentMax, 1)} |`,
        ),
      ]
    : []),
  "",
];

// ---------- one line per plan cell (meta.cell.cellId), checks (a) to (h) ----------
// The tables above key on position | RM | browser | build and read label "matrix" only, so plan
// cells (label = cell id) need a line of their own. Each line names its emulation: "emulation not
// shown faithful (SC8 fail)" when its SC8 group (self-check 8: fractional scrollTop writes read
// back) failed and run.sh ran it under JITTER_ALLOW_UNFAITHFUL=1.
const cellRunsById = new Map();
for (const r of runs.filter((x) => x.meta?.cell?.cellId && x.analysis?.devicePixels)) {
  const id = r.meta.cell.cellId;
  if (!cellRunsById.has(id)) cellRunsById.set(id, []);
  cellRunsById.get(id).push(r);
}
const sumOf = (list, pick) =>
  list.reduce((n, r) => n + (pick(r.analysis.devicePixels) ?? 0), 0);
const cellRows = [...cellRunsById.entries()].sort().map(([id, list]) => {
  const h = (pick) => sumOf(list, pick);
  const residuals = list
    .map((r) => r.analysis.devicePixels.scroll.followResidual)
    .filter((x) => x);
  const emulation = [
    ...new Set(list.map((r) => r.meta.cell.emulation ?? "faithful or not checked")),
  ].join("; ");
  return {
    id,
    runs: list.length,
    emulation,
    inconclusive: list.filter((r) => r.analysis.devicePixels.inconclusive).length,
    a: `${h((x) => x.wholeList.unexplained.sub)}/${h((x) => x.wholeList.unexplained.devicePx)}/${h((x) => x.wholeList.unexplained.large)}`,
    aTotal: h((x) => x.wholeList.unexplained.total),
    b: `${h((x) => x.contentShift.rectEvents)}/${list.some((r) => r.analysis.devicePixels.contentShift.listOffsetEvents === null) ? "-" : h((x) => x.contentShift.listOffsetEvents)}`,
    cIdle: h((x) => x.scroll.idleEvents),
    cBackward: h((x) => x.scroll.backwardSteps),
    cUnrecorded: h((x) => x.scroll.unrecordedMoves),
    cResidualMax: residuals.length
      ? Math.max(...residuals.map((x) => x.maxAbsMinusFloor))
      : null,
    d: `${h((x) => x.writes.total)}/${h((x) => x.writes.snapped)}/${h((x) => x.writes.big)}/${h((x) => x.writes.pingPong)}`,
    e: h((x) => x.rowFlips.flips),
    f: h((x) => x.footExcursions),
    g: h((x) => x.wholeList.shimmers),
    /* text committed per frame (a measurement): chars the live row gained per frame, averaged over runs (max: the largest) */
    chunkArm: list[0].meta.cell.chunk ?? "none",
    chunk: (() => {
      const grown = list
        .map((r) => r.analysis.devicePixels.chunk)
        .filter((c) => c && c.charsPerFrame);
      if (!grown.length) return null;
      const avg = (pick) => grown.reduce((n, c) => n + pick(c), 0) / grown.length;
      return {
        median: avg((c) => c.charsPerFrame.median),
        p90: avg((c) => c.charsPerFrame.p90),
        max: Math.max(...grown.map((c) => c.charsPerFrame.max)),
        growing: avg((c) => c.shareGrowing),
      };
    })(),
  };
});
const cellSection = [
  "## Checks (a) to (h) per plan cell",
  "",
  cellRows.length
    ? "Sums over the cell's runs. (a) unexplained whole-list events sub/devPx/large; (b) content-shift rect events / list-offset (m42) events; (c) idle events (must be 0 in S2, the idle control), backward steps, unrecorded moves, largest |follow residual| minus floor; (d) writes total/snapped/big/ping-pong; (e) row flips; (f) foot excursions; (g) shimmers; (h) not run (the capture is not built; pixel.ts is analysis only)."
    : "_No plan cell ran in this folder._",
  "",
  ...(cellRows.length
    ? [
        "| Cell | Runs | Emulation | Inconclusive | (a) sub/devPx/large | (b) rect/m42 | (c) idle | (c) backward | (c) unrecorded | (c) max residual | (d) writes/snapped/big/pingpong | (e) flips | (f) foot | (g) shimmers | (h) | Chunk arm | Chars/frame median | p90 | max | Share growing |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|",
        ...cellRows.map(
          (r) =>
            `| ${r.id} | ${r.runs} | ${r.emulation} | ${r.inconclusive} | ${r.a} | ${r.b} | ${r.cIdle} | ${r.cBackward} | ${r.cUnrecorded} | ${fmt(r.cResidualMax)} | ${r.d} | ${r.e} | ${r.f} | ${r.g} | not run | ${r.chunkArm} | ${fmt(r.chunk?.median, 1)} | ${fmt(r.chunk?.p90, 1)} | ${fmt(r.chunk?.max, 1)} | ${fmt(r.chunk?.growing)} |`,
        ),
      ]
    : []),
  "",
];

// ---------- write ----------
const summary = {
  folder: dir,
  selfChecksPassed: selfPassed,
  selfchecks,
  runs: runs.length,
  matrixRuns: matrix.length,
  invalidRunsReduced: invalid.map((r) => r.name),
  rows,
  contrasts,
  verdicts,
  swaps,
  cells: cellRows,
};
writeFileSync(join(dir, "summary.json"), JSON.stringify(summary, null, 2));

const md = [
  ...LIMITS,
  "## Self-checks",
  "",
  selfLines.length ? selfLines.join("\n") : "_none recorded_",
  selfPassed ? "" : "\n**Self-checks not passed: the matrix below is not trusted.**\n",
  "",
  "## Summary by cell",
  "",
  "| Position | RM | Browser | Build | Runs | Bounces@200 (per run) | Bounces@1,000 | Reversals | Median size (px) | Max size | Frames/bounce | H1 | H3 | H4 | Unexplained | Tokens merged | Input in window | Anchor re-picks |",
  "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|",
  ...rows.map(
    (r) =>
      `| ${r.cell.replace(/ \| /g, " | ")} | ${r.runs} | ${r.perRun200} | ${r.total1000} | ${r.reversals} | ${r.medianSize ?? "-"} | ${r.maxSize ?? "-"} | ${r.framesPerBounce ?? "-"} | ${r.sigH1} | ${r.sigH3} | ${r.sigH4} | ${r.unexplained} | ${r.tokensMerged} | ${r.inputsInWindow} | ${r.repicks} |`,
  ),
  "",
  "## Contrasts",
  "",
  ...Object.entries(contrasts).map(
    ([k, v]) =>
      `- ${k}: ${v === null ? "not tested" : typeof v === "string" ? v : Number(v).toFixed(3)}`,
  ),
  "",
  "## Findings recorded by the gate (not failures)",
  "",
  ...(findings.length ? findings : ["- none"]),
  "",
  "## Overhead (self-check 6): long frames with rect reads on vs off",
  "",
  ...overhead.map(
    (o) =>
      `- ${o.position}: rects on ${o.longFramesRects ?? "-"}, rects off ${o.longFramesNoRects ?? "-"}: ${o.note}`,
  ),
  "",
  "## Verdicts (advisory; the table and logs are the evidence)",
  "",
  ...verdicts.map((v) => `- ${v}`),
  "",
  invalid.length
    ? `Invalid runs (reduced motion not applied as set): ${invalid.map((r) => r.name).join(", ")}`
    : "No invalid runs.",
  "",
  "For H1 also list every live-row height decrease with its first differing characters: see each run's `liveShrinks` in its analysis file.",
  "",
  ...dpSection,
  ...chunkSection,
  ...cellSection,
].join("\n");
writeFileSync(join(dir, "summary.md"), md);

console.log(`summary: ${join(dir, "summary.md")}`);
console.log(
  `self-checks: ${selfPassed ? "all passed" : "NOT all passed"} (${selfLines.length} recorded)`,
);
for (const line of selfLines) console.log(line);

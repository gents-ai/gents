/* The jitter harness: a streaming-realistic jitter matrix for the session view.
   Test side only: the app is not changed. The recorder and the
   driver live in tests/jitter-harness/; the analysis is pure (analyze.ts).

   Titles start with "jitter-matrix"; the self-checks contain "self-check" (run.sh
   selects them with --grep). Each run writes runs/*.jsonl and
   runs/*.analysis.json under $JITTER_OUT; the verdicts are made by summarize.mjs.

   Chromium runs only when JITTER_BROWSERS=all (not the app's engine).

   Names used below:
   - positions: P1 the reader follows the foot (follow mode); P2 the reader has
     wheeled just off the foot, with the live row partly in view; P3 the reader
     is in the middle of the history, far from the live row.
   - variants: how the streamed reply ends (endReply). a: the live row is
     dropped and the saved reply arrives at once; b: as a, through the
     savedText path (the saved row keeps its own key, large-reply); c: the live
     row is dropped with no saved reply, which arrives 400 ms later; d: the
     saved reply first shows as a loading stand-in keyed by its request; e: as
     d, but the live row is kept while the saved reply loads (the settling
     pair). "none": no stream, or no end step.
   - self-checks 1, 1b, 2, 3, 4 and 6: calibration runs of the harness itself
     (see each one below); the matrix refuses to start without them. SC7, SC8,
     SC8b and SC10 are the self-checks of each emulation group (emulation took
     effect, scroll snapping grid, fractional layout, headed versus headless;
     run.sh lists them); SC11 is read from every run (the reveal is off with
     reduced motion on).
   - scenarios S1 to S5: the cell plan's scenarios (cell-plan.ts). */

import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";

import { customCell, selectCells, type Cell } from "../jitter-harness/cell-plan";
import { join } from "node:path";

import {
  expect,
  framesDrawn,
  gotoHarness,
  test,
  type Page,
  type TestInfo,
} from "./desktopTest";
import {
  analyseRestHold,
  analyseRun,
  growthClasses,
  revealPassOff,
  revealPassOn,
  sc11Check,
  type Frame,
  type RunAnalysis,
  type RunEvent,
} from "../jitter-harness/analyze";
import {
  VIEWPORT,
  bridgeEvents,
  installRecorder,
  markEvent,
  readRecording,
  setSetup,
  startDriver,
  waitDriverDone,
} from "../jitter-harness/probe";
import {
  HOLD_SCRIPT_ID,
  MIXED_SCRIPT_ID,
  PROSE_SCRIPT_ID,
  holdPlan,
  parseChunkArm,
  scriptFor,
  type Send,
} from "../jitter-harness/script";
import {
  LIVE_VIEW_MIN_FRAMES,
  N_PX,
  NOTCH_FRAME_GAP,
  NOTCH_PX,
  REST_MS,
  REST_QUIET_FRAMES,
  SWAP_WINDOW_MS,
  THRESHOLDS,
  WINDOW_MS,
} from "../jitter-harness/thresholds";

/* Opt-in: these are long measurement runs for the jitter harness, not
   regression tests, so the normal Playwright suite skips them. run.sh and
   run-matrix.sh set JITTER_RUN=1; to run this file directly, set it yourself. */
test.skip(
  process.env.JITTER_RUN !== "1",
  "jitter harness measurement run, not a regression test: opt-in with JITTER_RUN=1 (run.sh sets it)",
);

type Position = "P1" | "P2" | "P3";
type Variant = "none" | "a" | "b" | "c" | "d" | "e";

type Case = {
  position: Position;
  rm: boolean;
  variant: Variant;
  script: string;
  stream: boolean;
  rects: boolean;
  park: boolean;
  repeat: number;
  seed: number;
  label: string;
  /* the matrix cell this run is, when it comes from the plan or the environment */
  cell?: Cell;
};

const outDir = () =>
  process.env.JITTER_OUT ??
  join(process.cwd(), "test-results", "jitter-matrix", "adhoc");
const build = () => (process.env.JITTER_BUILD === "preview" ? "preview" : "dev");

/** a number above 0 from the environment, or undefined when unset (JITTER_ZOOM, JITTER_SCREEN_SCALE) */
function positiveFromEnv(name: string): number | undefined {
  const raw = process.env[name];
  if (raw === undefined || raw === "") return undefined;
  const value = Number(raw);
  if (!Number.isFinite(value) || value <= 0) {
    throw new Error(`${name} must be a number above 0`);
  }
  return value;
}

/** a floor from the environment, in CSS px; 0 when unset. The cell's floors are measured from its idle control (measureCellFloor), then passed in here. */
function floorFromEnv(name: string): number {
  const raw = process.env[name];
  if (raw === undefined || raw === "") return 0;
  const value = Number(raw);
  if (!Number.isFinite(value) || value < 0) {
    throw new Error(`${name} must be a number of CSS px, 0 or more`);
  }
  return value;
}

function selectBrowser(testInfo: TestInfo) {
  const name = testInfo.project.name;
  test.skip(
    !(
      name === "webkit-desktop" ||
      (name === "chromium-desktop" && process.env.JITTER_BROWSERS === "all")
    ),
    "the jitter matrix runs WebKit (and Chromium with JITTER_BROWSERS=all)",
  );
}

/* passed: true or false; null for a check that is not run or is informational (SC8b, SC10). run.sh refuses only on false. */
function recordSelfCheck(name: string, passed: boolean | null, detail: unknown) {
  mkdirSync(outDir(), { recursive: true });
  const file = join(outDir(), "selfchecks.json");
  const current = existsSync(file)
    ? (JSON.parse(readFileSync(file, "utf8")) as Record<string, unknown>)
    : {};
  current[name] = { passed, detail };
  writeFileSync(file, JSON.stringify(current, null, 2));
}

/* ---------- page helpers ---------- */

async function openSession(page: Page) {
  await gotoHarness(page, "mobile-performance");
  /* a pointer left over the transcript from an earlier run
     turns follow mode off on the next load; move it to the corner first */
  await page.mouse.move(0, 0);
  await page.evaluate(
    (items) => window.__GENTS_MOBILE_PERFORMANCE__!.setMixedHistory(items),
    600,
  );
  await page.locator('[data-testid="session-session-large"]').click();
  await page.getByTestId("transcript-panel").getByText("stream-start").last().waitFor();
  await expect(page.locator(VIEWPORT)).toHaveAttribute("data-following", "true");
}

async function sleep(page: Page, ms: number) {
  await page.evaluate(
    (ms) => new Promise<void>((resolve) => setTimeout(resolve, ms)),
    ms,
  );
}

async function pageMeta(page: Page) {
  return page.evaluate(() => ({
    userAgent: navigator.userAgent,
    rmMatches: matchMedia("(prefers-reduced-motion: reduce)").matches,
    viewport: { width: window.innerWidth, height: window.innerHeight },
    devicePixelRatio: window.devicePixelRatio,
  }));
}

/** the frames-based rest the spike used: 30 still frames, then REST_MS */
async function waitForRest(page: Page) {
  await page.evaluate(
    ({ quiet }) =>
      new Promise<void>((resolve, reject) => {
        const rec = (
          window as unknown as { __jitterProbe: { frames: Array<{ top: number }> } }
        ).__jitterProbe;
        const start = rec.frames.length;
        const step = () => {
          const f = rec.frames;
          let still = 0;
          for (let i = f.length - 1; i > 0 && f[i].top === f[i - 1].top; i -= 1)
            still += 1;
          if (still >= quiet) resolve();
          else if (f.length - start > 900)
            reject(new Error("the view never came to rest"));
          else requestAnimationFrame(step);
        };
        requestAnimationFrame(step);
      }),
    { quiet: REST_QUIET_FRAMES },
  );
  await sleep(page, REST_MS);
}

async function heldKeyNow(page: Page): Promise<string | null> {
  return page.evaluate(
    () =>
      (
        window as unknown as {
          __jitterProbe: { frames: Array<{ heldKey: string | null }> };
        }
      ).__jitterProbe.frames.at(-1)?.heldKey ?? null,
  );
}

/* ---------- the settling pair (variant e): how often one request's reply is drawn ---------- */

/** one sample of the rows that carry the reply's text or its Thinking line, after endReply */
type PairSample = {
  phase: string;
  msAfterEnd: number;
  /* rows whose own text, all whitespace removed, contains the needle (the live row's first 60 characters, whitespace removed) */
  replyTextRows: number;
  /* rows whose own text contains the whole latched live text by the probe's rule (whitespace normalised, not removed) */
  replyTextRowsProbeRule: number;
  /* Thinking trigger elements ("Thinking · N words", leaf-most match) inside the rows that carry the reply text */
  thinkingInReplyRows: number;
  /* Thinking trigger elements in the whole scroller (history rows included) */
  thinkingInScroller: number;
  liveRows: number;
  rows: Array<{
    key: string;
    live: boolean;
    text: boolean;
    textProbeRule: boolean;
    thinking: number;
    inView: boolean;
    top: number;
    h: number;
    ownHead: string;
  }>;
  screenshot: string | null;
};

/** the live row's own text now (the probe's ownText rule), whitespace normalised; "" when no live row */
async function liveOwnText(page: Page): Promise<string> {
  return page.evaluate((vp) => {
    const scroller = document.querySelector<HTMLElement>(vp);
    const live = scroller?.querySelector<HTMLElement>('[data-testid="live-assistant"]');
    if (!live) return "";
    const NON =
      'button, [data-find-part^="reasoning:"], time, [role=status], [role=alert]';
    const walker = document.createTreeWalker(live, NodeFilter.SHOW_TEXT);
    let out = "";
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const hit = (node as Text).parentElement?.closest(NON);
      if (hit && live.contains(hit)) continue;
      out += (node as Text).data;
    }
    return out.replace(/\s+/g, " ").trim();
  }, VIEWPORT);
}

async function samplePair(
  page: Page,
  latched: string,
  phase: string,
  endT: number,
  shot: string | null,
): Promise<PairSample> {
  const read = await page.evaluate(
    ({ vp, latched }) => {
      const scroller = document.querySelector<HTMLElement>(vp)!;
      const sRect = scroller.getBoundingClientRect();
      const NON =
        'button, [data-find-part^="reasoning:"], time, [role=status], [role=alert]';
      const THINK = /Thinking\s*·\s*\d+\s+words?/;
      const own = (root: HTMLElement) => {
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
        let out = "";
        for (let node = walker.nextNode(); node; node = walker.nextNode()) {
          const hit = (node as Text).parentElement?.closest(NON);
          if (hit && root.contains(hit)) continue;
          out += (node as Text).data;
        }
        return out;
      };
      /* leaf-most elements whose text is the Thinking trigger */
      const thinkingIn = (root: HTMLElement) =>
        Array.from(root.querySelectorAll<HTMLElement>("*")).filter(
          (el) =>
            THINK.test(el.textContent ?? "") &&
            !Array.from(el.children).some((child) =>
              THINK.test(child.textContent ?? ""),
            ),
        ).length;
      const squash = (s: string) => s.replace(/\s+/g, "");
      const needle = squash(latched).slice(0, 60);
      const rowEls = Array.from(
        scroller.querySelectorAll<HTMLElement>("[data-row-key]"),
      );
      const lives = Array.from(
        scroller.querySelectorAll<HTMLElement>('[data-testid="live-assistant"]'),
      );
      const units: Array<{ el: HTMLElement; key: string }> = [
        ...rowEls.map((el) => ({ el, key: el.dataset.rowKey ?? "" })),
        ...lives
          .filter((el) => !el.closest("[data-row-key]"))
          .map((el) => ({ el, key: "(live row outside the list)" })),
      ];
      const rows = units
        .map(({ el, key }) => {
          const rect = el.getBoundingClientRect();
          const ownText = own(el);
          const text = needle.length >= 20 && squash(ownText).includes(needle);
          const textProbeRule =
            latched.length >= 20 &&
            ownText.replace(/\s+/g, " ").trim().includes(latched);
          return {
            key,
            live:
              el.matches('[data-testid="live-assistant"]') ||
              !!el.querySelector('[data-testid="live-assistant"]'),
            text,
            textProbeRule,
            thinking: thinkingIn(el),
            inView: rect.bottom > sRect.top && rect.top < sRect.bottom,
            top: rect.top - sRect.top,
            h: rect.height,
            ownHead: ownText.replace(/\s+/g, " ").trim().slice(0, 120),
          };
        })
        .filter((row) => row.text || row.textProbeRule || row.live);
      return {
        replyTextRows: rows.filter((row) => row.text).length,
        replyTextRowsProbeRule: rows.filter((row) => row.textProbeRule).length,
        thinkingInReplyRows: rows
          .filter((row) => row.text)
          .reduce((sum, row) => sum + row.thinking, 0),
        thinkingInScroller: thinkingIn(scroller),
        liveRows: lives.length,
        rows,
        now: performance.now(),
      };
    },
    { vp: VIEWPORT, latched },
  );
  if (shot) await page.screenshot({ path: shot });
  const { now, ...rest } = read;
  return { phase, msAfterEnd: Math.round(now - endT), ...rest, screenshot: shot };
}

/** wheel up in discrete notches until the position is reached (P2 or P3) */
/** how the wheel reached a position: the notches, and the view before the first notch */
type Positioning = {
  position: "P2" | "P3";
  notches: number;
  start: { liveTopShare: number | null; following: string | null; viewH: number };
  end: { liveTopShare: number | null; following: string | null; scrollTop: number };
  /* the older P2 rule (liveTop >= 70% of clientHeight, rect px against layout px, no following check) held before any notch */
  oldRuleMetAtStart: boolean | null;
};

async function wheelToPosition(
  page: Page,
  position: "P2" | "P3",
): Promise<Positioning> {
  const viewport = page.locator(VIEWPORT);
  await page.getByTestId("transcript-panel").hover();
  let notches = 0;
  const read = () =>
    viewport.evaluate((scroller) => {
      const live = scroller.querySelector<HTMLElement>(
        '[data-testid="live-assistant"]',
      );
      const box = scroller.getBoundingClientRect();
      return {
        /* both in rect px, so the share is right under CSS zoom (rect px are zoomed, clientHeight is not) */
        liveTop: live ? live.getBoundingClientRect().top - box.top : null,
        viewH: box.height,
        clientHeight: scroller.clientHeight,
        following: scroller.getAttribute("data-following"),
        scrollTop: scroller.scrollTop,
        middle: (scroller.scrollHeight - scroller.clientHeight) / 2,
      };
    });
  const first = await read();
  let state = first;
  for (;;) {
    /* P2: the live row's top at 70% of the view or lower, so it is partly in view
       at the foot, AND the reader has left the foot (following off). (A live row 30% down the view
       cannot be reached from the foot, so P2 uses this reading.) Without the
       following check, a view whose live row already
       starts below 70% at the foot (a tall view: zoom 1 at 1920x1080, or the css arm,
       whose rect px were compared with layout px) counted as P2 with no notch, and
       the view stayed following. P3: the middle of the history. */
    const reached =
      position === "P2"
        ? state.liveTop !== null &&
          state.liveTop >= 0.7 * state.viewH &&
          state.following === "false"
        : state.scrollTop <= state.middle;
    if (reached) break;
    if (notches >= 400)
      throw new Error(
        `${position} not reached after ${notches} notches (live row top ${state.liveTop} of ${state.viewH} rect px, following ${state.following})`,
      );
    await page.mouse.wheel(0, -NOTCH_PX);
    await framesDrawn(page, NOTCH_FRAME_GAP);
    notches += 1;
    state = await read();
  }
  await expect(viewport).toHaveAttribute("data-following", "false");
  const share = (s: typeof first) => (s.liveTop === null ? null : s.liveTop / s.viewH);
  return {
    position,
    notches,
    start: {
      liveTopShare: share(first),
      following: first.following,
      viewH: first.viewH,
    },
    end: {
      liveTopShare: share(state),
      following: state.following,
      scrollTop: state.scrollTop,
    },
    oldRuleMetAtStart:
      first.liveTop === null ? null : first.liveTop >= 0.7 * first.clientHeight,
  };
}

/* ---------- one run ---------- */

type RunResult = {
  analysis: RunAnalysis;
  meta: Record<string, unknown>;
  events: RunEvent[];
  frames: Frame[];
};

function runId(c: Case, browser: string) {
  const variant = c.stream ? c.variant : "control";
  const tag = c.label && c.label !== "matrix" ? `${c.label}__` : "";
  return `${tag}${c.position}__rm-${c.rm ? "on" : "off"}__${browser}__${build()}__${variant}__r${c.repeat}${c.rects ? "" : "__norects"}`;
}

async function runCase(page: Page, testInfo: TestInfo, c: Case): Promise<RunResult> {
  const browser = testInfo.project.name.startsWith("webkit") ? "webkit" : "chromium";
  await page.emulateMedia({ reducedMotion: c.rm ? "reduce" : "no-preference" });
  await openSession(page);
  /* css arm: the app's page zoom as CSS zoom on the document (the arm's emulation) */
  if (c.cell && c.cell.cssZoom !== 1) {
    const zoom = c.cell.cssZoom;
    await page.evaluate((z) => {
      document.documentElement.style.zoom = String(z);
    }, zoom);
  }
  await installRecorder(page, c.rects);
  const meta = await pageMeta(page);
  /* the recorder divides rects by the zoom it measures; it must be the zoom the cell set */
  await framesDrawn(page, 2);
  const measuredZoom = await page.evaluate(
    () =>
      (
        window as unknown as { __jitterProbe: { frames: Array<{ cssZoom?: number }> } }
      ).__jitterProbe.frames.at(-1)?.cssZoom ?? null,
  );
  const wantZoom = c.cell?.cssZoom ?? 1;
  if (measuredZoom !== null && Math.abs(measuredZoom - wantZoom) > 1e-6)
    throw new Error(
      `recorder zoom ${measuredZoom} is not the cell's cssZoom ${wantZoom}`,
    );
  let positioning: Positioning | null = null;
  if (c.position !== "P1") positioning = await wheelToPosition(page, c.position);
  if (c.park) await page.mouse.move(4, 4);
  await waitForRest(page);
  const heldKey = c.position === "P1" ? null : await heldKeyNow(page);
  await setSetup(page, false);
  /* variant d: the live row is keyed as a loading reply's stand-in, live-assistant-<requestId> */
  /* variant e: the same request-keyed live row as d, so keepLiveReplies acts on it */
  if (c.stream && (c.variant === "d" || c.variant === "e")) {
    await page.evaluate(
      (requestId) => window.__GENTS_MOBILE_PERFORMANCE__!.beginReply({ requestId }),
      `rest-hold-${c.variant}`,
    );
  }
  await markEvent(page, "window-open");

  const script = scriptFor(c.script);
  /* one chunk arm per run (base, big1, big2); the matrix runner sets it */
  const chunk = c.cell
    ? parseChunkArm(c.cell.chunk === "none" ? undefined : c.cell.chunk)
    : parseChunkArm(process.env.JITTER_CHUNK);
  let sends: Send[] = [];
  if (c.stream) {
    sends = c.script === HOLD_SCRIPT_ID ? holdPlan() : script.sends(c.seed, chunk);
    const actions: Record<string, string> = {};
    if (c.script === HOLD_SCRIPT_ID) {
      actions["2"] = "cut:setext";
      actions["5"] = "cut:link";
      actions["8"] = "cut:table";
    } else {
      actions[String(Math.min(6, sends.length - 1))] = "reasoning";
      actions[String(Math.floor(sends.length * 0.4))] = "tool-running";
      actions[String(Math.floor(sends.length * 0.6))] = "tool-done";
    }
    const total = sends.reduce((sum, s) => sum + s.waitMs, 0);
    await startDriver(page, sends, actions);
    await waitDriverDone(page, total + 60_000);
  }

  /* what a non-stream cell's scenario read (S2 idle, S3 wheel, S4 typing) */
  let scenarioMeta: Record<string, unknown> = {};
  /* the settling-pair samples (variant e always; variant b with JITTER_PAIR_SAMPLES=1, as a diagnosis of its row switch) */
  const pairSampling =
    c.stream &&
    (c.variant === "e" ||
      (c.variant === "b" && process.env.JITTER_PAIR_SAMPLES === "1"));
  let settlingPair: { latched: string; samples: PairSample[] } | null = null;
  if (c.stream && c.variant !== "none") {
    const latched = pairSampling ? await liveOwnText(page) : "";
    await markEvent(page, "endReply");
    const endPerf = pairSampling ? await page.evaluate(() => performance.now()) : 0;
    /* the saved reply's text is the live text exactly (endReply without savedText saves the live
       row's content as it stood, paragraph breaks included). It was script.text with \n\n collapsed to \n,
       which drew paragraphs as soft breaks: a different, shorter reply (variant d's 425 px shrink) whose
       own text never contained the live text (variant b never switched rows). Variant c always saved the
       live text (its second endReply passes no savedText). */
    const savedText: string | undefined = undefined;
    await page.evaluate(
      ({ variant, savedText }) => {
        const h = window.__GENTS_MOBILE_PERFORMANCE__!;
        if (variant === "a") h.endReply({ live: "drop", saved: true, completed: true });
        if (variant === "b")
          h.endReply({ live: "drop", saved: true, completed: true, savedText });
        if (variant === "c")
          h.endReply({ live: "drop", saved: false, completed: true });
        if (variant === "d")
          h.endReply({
            live: "drop",
            saved: true,
            completed: true,
            savedText,
            loading: true,
          });
        /* variant e: as d, but the live row is kept while the saved reply for the same request loads */
        if (variant === "e")
          h.endReply({
            live: "keep",
            saved: true,
            completed: true,
            savedText,
            loading: true,
          });
      },
      { variant: c.variant, savedText },
    );
    if (c.variant === "c") {
      await sleep(page, 400);
      await markEvent(page, "endReply-saved");
      await page.evaluate(() =>
        window.__GENTS_MOBILE_PERFORMANCE__!.endReply({
          live: "keep",
          saved: true,
          completed: true,
        }),
      );
    }
    if (pairSampling) {
      /* sample times after endReply: the loading stand-in (HARNESS_LOADING_MS is 400), the ready reply, later, and the end of the window */
      const plan: Array<[string, number]> =
        c.variant === "e"
          ? [
              ["loading", 150],
              ["ready", 800],
              ["later", 2500],
              ["end", SWAP_WINDOW_MS - 100],
            ]
          : [
              ["early", 150],
              ["mid", 1500],
              ["held", 2800],
              ["after-live-gone", SWAP_WINDOW_MS - 100],
            ];
      const shots = join(outDir(), "screens");
      mkdirSync(shots, { recursive: true });
      const samples: PairSample[] = [];
      const base = `${runId(c, testInfo.project.name.startsWith("webkit") ? "webkit" : "chromium")}`;
      for (const [phase, at] of plan) {
        const nowMs = await page.evaluate(() => performance.now());
        const wait = Math.max(0, Math.round(endPerf + at - nowMs));
        if (wait > 0) await sleep(page, wait);
        samples.push(
          await samplePair(
            page,
            latched,
            phase,
            endPerf,
            join(shots, `${base}__${phase}.png`),
          ),
        );
      }
      const nowMs = await page.evaluate(() => performance.now());
      const rest = Math.round(endPerf + SWAP_WINDOW_MS - nowMs);
      if (rest > 0) await sleep(page, rest);
      settlingPair = { latched, samples };
    } else {
      await sleep(page, SWAP_WINDOW_MS);
    }
  } else if (c.cell && c.cell.scenario !== "S1" && c.cell.scenario !== "S5") {
    scenarioMeta = await scenarioBody(page, c.cell);
  } else {
    await sleep(page, WINDOW_MS);
  }
  await markEvent(page, "window-close");

  const recording = await readRecording(page);
  const bridge = await bridgeEvents(page);
  const events = [...recording.events, ...bridge].sort((a, b) => a.t - b.t);
  const mark = (name: string) =>
    events.find((e) => e.type === "mark" && e.name === name);
  const openT = mark("window-open")?.t ?? 0;
  const closeT = mark("window-close")?.t ?? 0;
  const endT = mark("endReply")?.t;
  /* the device pixel ratio the page reports (the CSS-zoom arm is not built; its zoom would go here) */
  const dsf = Number(meta.devicePixelRatio) || 1;
  const floors = {
    followFloor: floorFromEnv("JITTER_FOLLOW_FLOOR"),
    pairNoiseFloor: floorFromEnv("JITTER_PAIR_NOISE_FLOOR"),
  };
  /* the app's page zoom (1 when unset) and the display's own scale. Unset, the
     screen scale is the page's DSF (as in earlier runs). Set JITTER_SCREEN_SCALE=1 for the 1x display. */
  const zoom = c.cell?.zoom ?? positiveFromEnv("JITTER_ZOOM") ?? 1;
  const screenScale =
    c.cell?.screenScale ?? positiveFromEnv("JITTER_SCREEN_SCALE") ?? dsf;
  const analysis = analyseRun(recording.frames, events, {
    mode: c.position === "P1" ? "follow" : "read",
    windowStartT: openT,
    windowEndT: closeT,
    endReplyT: endT,
    heldKey,
    build: build() as "dev" | "preview",
    rects: c.rects,
    dsf,
    zoom,
    screenScale,
    ...floors,
  });

  /* the rest-hold check: the non-hold script with variants b, c and d only; the hold script streams no reasoning */
  const restHold =
    c.stream && c.script !== HOLD_SCRIPT_ID && ["b", "c", "d"].includes(c.variant)
      ? analyseRestHold(recording.frames, events)
      : null;
  const fullMeta = {
    type: "meta",
    restHold,
    browser,
    project: testInfo.project.name,
    label: c.label,
    userAgent: meta.userAgent,
    rmMatches: meta.rmMatches,
    viewport: meta.viewport,
    devicePixelRatio: meta.devicePixelRatio,
    build: build(),
    seed: c.seed,
    scriptId: c.stream ? c.script : "control-no-stream",
    variant: c.stream ? c.variant : "none",
    position: c.position,
    reducedMotion: c.rm,
    park: c.park,
    rects: c.rects,
    repeat: c.repeat,
    gitCommit: process.env.JITTER_COMMIT ?? "unknown",
    heldKey,
    thresholds: THRESHOLDS,
    sends: sends.length,
    chunk: c.stream ? chunk : "none",
    /* the cell and its settings; source says whether it came from the plan or the environment */
    cell: c.cell
      ? {
          cellId: c.cell.id,
          scenario: c.cell.scenario,
          arm: c.cell.arm,
          zoom: c.cell.zoom,
          screenScale: c.cell.screenScale,
          dsf: c.cell.dsf,
          cssZoom: c.cell.cssZoom,
          viewport: { width: c.cell.width, height: c.cell.height },
          viewportKind: c.cell.viewport,
          chunk: c.cell.chunk,
          floorKey: c.cell.floorKey,
          source: c.cell.id.startsWith("custom-") ? "env" : "plan",
          /* the CSS-zoom arm (selected by name only) is labelled as not faithful for this app;
             run.sh exports the SC8-failed groups when JITTER_ALLOW_UNFAITHFUL=1 let the cells run */
          emulation: c.cell.caveat
            ? `CSS zoom: ${c.cell.caveat}`
            : unfaithfulGroups().has(
                  `dsf${c.cell.dsf}|${c.cell.width}x${c.cell.height}`,
                )
              ? "emulation not shown faithful (SC8 fail)"
              : null,
        }
      : null,
    floorKey: c.cell?.floorKey ?? null,
    scenarioMeta,
    /* the recorder's measured zoom, and how the wheel reached P2/P3 (null at P1; S2 records its own in scenarioMeta) */
    recorderZoom: measuredZoom,
    positioning,
    /* the settling-pair samples (variant e, or b with JITTER_PAIR_SAMPLES=1); null otherwise */
    settlingPair,
    dsf,
    zoom,
    screenScale,
    ...floors,
  };
  const dir = join(outDir(), "runs");
  mkdirSync(dir, { recursive: true });
  const name = runId(c, browser);
  const lines = [
    JSON.stringify(fullMeta),
    ...[...recording.frames, ...events]
      .sort((a, b) => (a as { t: number }).t - (b as { t: number }).t)
      .map((line) => JSON.stringify(line)),
  ];
  writeFileSync(join(dir, `${name}.jsonl`), lines.join("\n") + "\n");
  /* SC11 (self-check: the reveal is off with reduced motion on): with reduced motion on, the live row shows what was sent. Exact only on the
     plain-prose script: the mixed script's rendered text is shorter than the markdown sent. */
  const sc11 = sc11Check(
    recording.frames,
    meta.rmMatches === true,
    { windowStartT: openT, windowEndT: closeT },
    c.script === PROSE_SCRIPT_ID,
    /* liveChars is the reply's own text (the fixture label is left out by the probe), so no marker to subtract */
    0,
  );
  writeFileSync(
    join(dir, `${name}.analysis.json`),
    JSON.stringify({ name, meta: fullMeta, analysis, sc11 }, null, 2),
  );
  return { analysis, meta: fullMeta, events, frames: recording.frames };
}

function baseCase(over: Partial<Case>): Case {
  return {
    position: "P1",
    rm: false,
    variant: "a",
    script: MIXED_SCRIPT_ID,
    stream: true,
    rects: true,
    park: false,
    repeat: 0,
    seed: 1,
    label: "matrix",
    ...over,
  };
}

/* ---------- the matrix ---------- */

test.describe("jitter-matrix matrix", () => {
  const variantsFor = (position: Position): Variant[] =>
    position === "P3" ? ["a"] : ["a", "b", "c", "d"];

  for (const position of ["P1", "P2", "P3"] as const) {
    for (const rm of [false, true]) {
      for (const variant of variantsFor(position)) {
        test(`jitter-matrix ${position} rm-${rm ? "on" : "off"} swap-${variant}`, async ({
          page,
        }, testInfo) => {
          selectBrowser(testInfo);
          test.setTimeout(420_000);
          const repeat = testInfo.repeatEachIndex;
          await runCase(
            page,
            testInfo,
            baseCase({
              position,
              rm,
              variant,
              repeat,
              seed: 1 + repeat,
              park: repeat === 4,
              label: "matrix",
            }),
          );
        });
      }
    }
  }
});

/* ---------- the settling pair (variant e), test-only; not part of the rest-hold check or the cell matrix ---------- */

test.describe("jitter-settle settling pair", () => {
  for (const position of ["P1", "P2"] as const) {
    for (const rm of [false, true]) {
      test(`jitter-settle settling pair ${position} rm-${rm ? "on" : "off"} swap-e`, async ({
        page,
      }, testInfo) => {
        selectBrowser(testInfo);
        test.setTimeout(420_000);
        const repeat = testInfo.repeatEachIndex;
        await runCase(
          page,
          testInfo,
          baseCase({
            position,
            rm,
            variant: "e",
            repeat,
            seed: 1 + repeat,
            label: "settling",
          }),
        );
      });
    }
  }
});

/* ---------- self-checks (run first; the matrix refuses to start without them) ---------- */

/** the window's open and close times, from the marks runCase writes */
function windowT(result: RunResult): { openT: number; closeT: number } {
  const at = (name: string) =>
    result.events.find((e) => e.type === "mark" && e.name === name)?.t ?? 0;
  return { openT: at("window-open"), closeT: at("window-close") };
}

/* self-check 1: a stream-free view must not move (the control for every check) */
for (const position of ["P1", "P2", "P3"] as const) {
  for (const rm of [false, true]) {
    test(`jitter-matrix self-check 1: control, no stream, ${position} rm-${rm ? "on" : "off"}`, async ({
      page,
    }, testInfo) => {
      selectBrowser(testInfo);
      test.setTimeout(300_000);
      const result = await runCase(
        page,
        testInfo,
        baseCase({ position, rm, stream: false, label: "sc1" }),
      );
      const a = result.analysis;
      const { openT } = windowT(result);
      const hiddenChanges = result.events.filter(
        (e) => e.type === "hidden" && e.t >= openT,
      ).length;
      const detail = {
        bounces200: a.bounces["200"].length,
        bounces1000: a.bounces["1000"].length,
        ownerWriteNoInput: a.ownerWriteNoInput,
        hiddenChanges,
        inputsInWindow: a.inputsInWindow,
      };
      const passed =
        detail.bounces200 === 0 &&
        detail.bounces1000 === 0 &&
        detail.ownerWriteNoInput === 0 &&
        detail.hiddenChanges === 0 &&
        detail.inputsInWindow === 0;
      recordSelfCheck(`1-control-${position}-rm-${rm ? "on" : "off"}`, passed, detail);
      expect(passed, JSON.stringify(detail)).toBe(true);
    });
  }
}

/* self-check 1b: prose only. GATE: reduced motion ON (the reveal is off, so the
   harness itself must be clean). Reduced motion OFF is recorded as a finding, not
   a gate: the reveal loop retracts a half-typed last word. */
for (const position of ["P1", "P2", "P3"] as const) {
  for (const rm of [false, true]) {
    test(`jitter-matrix self-check 1b: control, prose only, ${position} rm-${rm ? "on" : "off"}`, async ({
      page,
    }, testInfo) => {
      selectBrowser(testInfo);
      test.setTimeout(300_000);
      const result = await runCase(
        page,
        testInfo,
        baseCase({ position, rm, script: PROSE_SCRIPT_ID, seed: 7, label: "sc1b" }),
      );
      const a = result.analysis;
      const { openT } = windowT(result);
      const liveFramesInView = result.frames.filter(
        (f) => f.t >= openT && f.liveInView,
      ).length;
      const detail = {
        bounces200: a.bounces["200"].length,
        bounces1000: a.bounces["1000"].length,
        liveShrinks: a.liveShrinks.length,
        /* a run with the live row in view in too few frames proves nothing about it */
        liveFramesInView,
        vacuous: liveFramesInView < LIVE_VIEW_MIN_FRAMES,
        shrinks: a.liveShrinks.slice(0, 5),
      };
      if (rm) {
        const passed = detail.bounces1000 === 0 && detail.liveShrinks === 0;
        recordSelfCheck(`1b-prose-${position}-rm-on`, passed, detail);
        expect(passed, JSON.stringify(detail)).toBe(true);
      } else {
        recordSelfCheck(`1b-prose-${position}-rm-off`, true, {
          ...detail,
          finding:
            detail.liveShrinks > 0
              ? "reveal retraction: the live row shrinks while the reveal retracts a half-typed word"
              : "no retraction in this run",
          gate: false,
        });
      }
    });
  }
}

/* self-check 2: seeded hold. The hold starts only once each cut is DRAWN, so the
   gate is "every cut was drawn"; the shrink per cut is reported, not gated
   (hypothesis H1, that a shrinking structure moves the anchor, is not tested
   by this check). Run with reduced motion off and on. */
for (const rm of [false, true]) {
  test(`jitter-matrix self-check 2: seeded hold, cut states drawn, rm ${rm ? "on" : "off"}`, async ({
    page,
  }, testInfo) => {
    selectBrowser(testInfo);
    test.setTimeout(300_000);
    const result = await runCase(
      page,
      testInfo,
      baseCase({
        position: "P1",
        rm,
        script: HOLD_SCRIPT_ID,
        variant: "none",
        seed: 3,
        label: `sc2-${rm ? "rm-on" : "rm-off"}`,
      }),
    );
    const report = ["setext", "link", "table"].map((name) => {
      const drawnMark = result.events.find(
        (e) => e.type === "mark" && e.name === `drawn:${name}`,
      );
      const timedOut = result.events.some(
        (e) => e.type === "mark" && e.name === `drawn-timeout:${name}`,
      );
      /* shrink: the row just before the cut is drawn, against the row 300 ms later
         (the following text is drawn by then) */
      let shrinkPx: number | null = null;
      if (drawnMark) {
        const before = result.frames
          .filter((f) => f.t < drawnMark.t && f.liveH !== null)
          .at(-1);
        const after = result.frames.find(
          (f) => f.t >= drawnMark.t + 300 && f.liveH !== null,
        );
        if (before?.liveH != null && after?.liveH != null) {
          shrinkPx = Math.round((before.liveH - after.liveH) * 100) / 100;
        }
      }
      return {
        cut: name,
        drawn: drawnMark !== undefined && !timedOut,
        shrinkPx,
        shrank: shrinkPx !== null && shrinkPx >= N_PX,
      };
    });
    const allDrawn = report.every((r) => r.drawn);
    const detail = { report, anyShrank: report.some((r) => r.shrank) };
    recordSelfCheck(`2-seeded-hold-rm-${rm ? "on" : "off"}`, allDrawn, detail);
    expect(allDrawn, JSON.stringify(detail)).toBe(true);
  });
}

/* self-check 3: reduced motion took effect, and the growth rule holds. One test per
   setting, each with its own page. The rule counts reveal-driven growth frames
   (analyze.ts growthClasses); it does not compare exact lengths. */
for (const rm of [false, true]) {
  test(`jitter-matrix self-check 3: reduced motion ${rm ? "on" : "off"} takes effect before StreamText mounts`, async ({
    page,
  }, testInfo) => {
    selectBrowser(testInfo);
    test.setTimeout(300_000);
    const result = await runCase(
      page,
      testInfo,
      baseCase({
        position: "P1",
        rm,
        script: PROSE_SCRIPT_ID,
        seed: 11,
        label: `sc3-${rm ? "rm-on" : "rm-off"}`,
      }),
    );
    const { openT, closeT } = windowT(result);
    const report = growthClasses(result.frames, result.events, openT, closeT);
    const mediaMatched = result.meta.rmMatches === true;
    const passed = rm
      ? revealPassOn(report, mediaMatched)
      : revealPassOff(report, mediaMatched);
    const detail = { mediaMatched, ...report };
    recordSelfCheck(`3-reduced-motion-${rm ? "on" : "off"}`, passed, detail);
    expect(passed, JSON.stringify(detail)).toBe(true);
  });
}

/* self-check 4: the real read path ran. Only full reads INSIDE the window count
   (the session-open reads are outside it: they can be under 1,500 ms apart). */
test("jitter-matrix self-check 4: the real read path ran", async ({
  page,
}, testInfo) => {
  selectBrowser(testInfo);
  test.setTimeout(300_000);
  const result = await runCase(
    page,
    testInfo,
    baseCase({ position: "P1", rm: false, seed: 5, label: "sc4" }),
  );
  const { openT, closeT } = windowT(result);
  const inWindow = (t: number) => t >= openT && t <= closeT;
  const appendDeltas = result.events.filter(
    (e) =>
      e.type === "bridge" &&
      e.command === "fetchSessionLiveDelta" &&
      e.outcome === "delta" &&
      e.mode === "append" &&
      inWindow(e.t),
  ).length;
  const fulls = result.events
    .filter(
      (e) =>
        e.type === "bridge" &&
        (e.command === "fetchSessionSnapshot" || e.command === "fetchSessionRows") &&
        inWindow(e.t),
    )
    .map((e) => e.t);
  /* forced full reads (liveTool, endReply) are expected; the rest are the controller's
     own timed reads, which should be spaced at least 1,500 ms apart */
  const forced = result.events
    .filter(
      (e) => e.type === "mark" && (e.name.startsWith("tool-") || e.name === "endReply"),
    )
    .map((e) => e.t);
  const unforced = fulls.filter((t) => !forced.some((f) => Math.abs(f - t) < 300));
  const gaps = unforced.slice(1).map((t, k) => t - unforced[k]);
  const minGap = gaps.length ? Math.min(...gaps) : null;
  const detail = {
    appendDeltas,
    fullReadsInWindow: fulls.length,
    unforcedFullReads: unforced.length,
    minGapMs: minGap,
    /* the 1,500 ms rule is only exercised with two or more timed reads in the window */
    gapRuleExercised: unforced.length >= 2,
  };
  const passed = appendDeltas >= 1 && (minGap === null || minGap >= 1500);
  recordSelfCheck("4-real-read-path", passed, detail);
  expect(passed, JSON.stringify(detail)).toBe(true);
});

/* self-check 6: overhead. One test per (position, rect reads), each with a fresh
   page (a shared page failed on its fourth run). The
   comparison is made in summarize.mjs from the per-run analysis files. */
for (const position of ["P1", "P2", "P3"] as const) {
  for (const rects of [true, false]) {
    test(`jitter-matrix self-check 6: overhead ${position}, rect reads ${rects ? "on" : "off"}`, async ({
      page,
    }, testInfo) => {
      selectBrowser(testInfo);
      test.setTimeout(300_000);
      const result = await runCase(
        page,
        testInfo,
        baseCase({ position, rm: false, seed: 9, repeat: 0, rects, label: "sc6" }),
      );
      recordSelfCheck(`6-overhead-${position}-${rects ? "rects" : "norects"}`, true, {
        longFrames: result.analysis.longFrames,
        frames: result.analysis.frames,
        medianDtMs: result.analysis.medianDtMs,
      });
    });
  }
}

/* ---------- the cell matrix: one test per cell of the plan (cell-plan.ts), after its group's self-checks ---------- */

/** the idle scenario's wall time at each position (S2: 10 s) */
const IDLE_CONTROL_MS = 10_000;

/** what a non-stream scenario does during its window (the stream scenarios S1 and S5 are handled in runCase) */
async function scenarioBody(page: Page, cell: Cell): Promise<Record<string, unknown>> {
  if (cell.scenario === "S2") {
    await sleep(page, IDLE_CONTROL_MS);
    const positioning = await wheelToPosition(page, "P2");
    await sleep(page, IDLE_CONTROL_MS);
    return { idle: "10 s at P1, then the wheel to P2, then 10 s at P2", positioning };
  }
  if (cell.scenario === "S3") {
    await page.getByTestId("transcript-panel").hover();
    for (let k = 0; k < 8; k += 1) {
      await page.mouse.wheel(0, -NOTCH_PX);
      await framesDrawn(page, NOTCH_FRAME_GAP);
    }
    for (let k = 0; k < 8; k += 1) {
      await page.mouse.wheel(0, NOTCH_PX);
      await framesDrawn(page, NOTCH_FRAME_GAP);
    }
    return { wheel: "8 notches up, then 8 down, no stream (S3)" };
  }
  if (cell.scenario === "S4") {
    /* S4: the composer textarea; if the harness page has none, the cell says so and types nothing */
    const box = page.locator('[data-testid="composer"] textarea');
    if ((await box.count()) === 0) {
      return {
        typing: "not exercisable: the harness page has no composer textarea (S4)",
      };
    }
    await box.first().click();
    await box
      .first()
      .pressSequentially("one line of typing for the harness", { delay: 30 });
    await box.first().press("Enter");
    return { typing: "one line typed, then Enter (S4)" };
  }
  return {};
}

/** the cells this run uses: the environment's custom cell (JITTER_ARM, JITTER_ZOOM, JITTER_SCREEN, JITTER_SCREEN_SCALE, JITTER_VIEWPORT), else the plan (JITTER_MATRIX small|full, JITTER_SUBSET all|headline, JITTER_CELLS ids) */
function planCells(): Cell[] {
  const custom = [
    "JITTER_ARM",
    "JITTER_ZOOM",
    "JITTER_SCREEN",
    "JITTER_SCREEN_SCALE",
    "JITTER_VIEWPORT",
  ].some((name) => process.env[name] !== undefined && process.env[name] !== "");
  if (custom) {
    return [
      customCell({
        arm: process.env.JITTER_ARM,
        zoom: process.env.JITTER_ZOOM,
        screen: process.env.JITTER_SCREEN,
        screenScale: process.env.JITTER_SCREEN_SCALE,
        viewport: process.env.JITTER_VIEWPORT,
        scenario: process.env.JITTER_SCENARIO,
        rm: process.env.JITTER_RM,
        chunk: process.env.JITTER_CHUNK,
      }),
    ];
  }
  const matrix = process.env.JITTER_MATRIX === "full" ? "full" : "small";
  const subset = process.env.JITTER_SUBSET === "headline" ? "headline" : "all";
  const ids = process.env.JITTER_CELLS
    ? process.env.JITTER_CELLS.split(",")
        .map((id) => id.trim())
        .filter((id) => id !== "")
    : undefined;
  return selectCells(matrix, subset, ids);
}

/** the emulation groups whose SC8 failed and that run.sh ran anyway (JITTER_ALLOW_UNFAITHFUL=1) */
function unfaithfulGroups(): Set<string> {
  return new Set(
    (process.env.JITTER_UNFAITHFUL_GROUPS ?? "")
      .split(",")
      .map((key) => key.trim())
      .filter((key) => key !== ""),
  );
}

/** one emulation group: the cells that share a deviceScaleFactor and a viewport (the test.use options) */
const cellGroups = new Map<string, Cell[]>();
for (const cell of planCells()) {
  const key = `dsf${cell.dsf}|${cell.width}x${cell.height}`;
  cellGroups.set(key, [...(cellGroups.get(key) ?? []), cell]);
}

test("jitter-cell self-check SC10: headed versus headless (not run unless JITTER_HEADED is set)", async ({}, testInfo) => {
  selectBrowser(testInfo);
  /* SC10 would run the headline cell both ways; headed mode is not covered yet, so it is recorded as not run */
  recordSelfCheck("SC10", null, {
    note: "not run: headed mode is not covered yet; JITTER_HEADED stays refused by run.sh",
    headed: process.env.JITTER_HEADED ?? null,
  });
});

for (const [key, cells] of cellGroups) {
  const first = cells[0]!;
  test.describe(`jitter-cell group ${key}`, () => {
    test.use({
      deviceScaleFactor: first.dsf,
      viewport: { width: first.width, height: first.height },
    });

    test(`jitter-cell self-check SC7 ${key}: DSF, zoom and viewport took effect`, async ({
      page,
    }, testInfo) => {
      selectBrowser(testInfo);
      test.setTimeout(240_000);
      const seen: Record<string, unknown> = {};
      let passed = true;
      for (const zoom of new Set(cells.map((c) => c.cssZoom))) {
        await gotoHarness(page, "mobile-performance");
        const got = await page.evaluate((z) => {
          if (z !== 1) document.documentElement.style.zoom = String(z);
          return {
            dpr: window.devicePixelRatio,
            rootZoom: document.documentElement.style.zoom,
            width: window.innerWidth,
            height: window.innerHeight,
          };
        }, zoom);
        const ok =
          Math.abs(got.dpr - first.dsf) < 1e-6 &&
          (zoom === 1 || got.rootZoom === String(zoom)) &&
          got.width === first.width &&
          got.height === first.height;
        passed = passed && ok;
        seen[`cssZoom=${zoom}`] = {
          ...got,
          expected: {
            dsf: first.dsf,
            cssZoom: zoom,
            width: first.width,
            height: first.height,
          },
          ok,
        };
      }
      recordSelfCheck(`SC7 ${key}`, passed, seen);
      expect(passed, "SC7: the emulation did not take effect").toBe(true);
    });

    test(`jitter-cell self-check SC8 ${key}: scroll snapping grid`, async ({
      page,
    }, testInfo) => {
      selectBrowser(testInfo);
      test.setTimeout(120_000);
      await gotoHarness(page, "mobile-performance");
      /* SC8: write fractional scrollTop values in a blank scroll box and read them back */
      const readbacks = await page.evaluate(() => {
        const box = document.createElement("div");
        box.style.cssText =
          "position:fixed;top:0;left:0;width:200px;height:100px;overflow:auto;z-index:2147483647;background:#fff";
        const inner = document.createElement("div");
        inner.style.height = "5000px";
        box.appendChild(inner);
        document.body.appendChild(box);
        const out: Array<{ written: number; read: number }> = [];
        for (let k = 0; k <= 10; k += 1) {
          const written = 100 + k * 0.1;
          box.scrollTop = written;
          out.push({ written, read: box.scrollTop });
        }
        box.remove();
        return out;
      });
      const dsf = first.dsf;
      const grid = dsf === 1 ? null : 1 / dsf;
      const onGrid =
        grid === null
          ? null
          : readbacks.every((r) => {
              const q = r.read / grid;
              return Math.abs(q - Math.round(q)) < 1e-6;
            });
      const snapped = readbacks.some((r) => Math.abs(r.read - r.written) > 1e-6);
      /* the css arm and DSF 1 have no expected grid (informational, null); DSF arms must read back on the grid */
      recordSelfCheck(`SC8 ${key}`, onGrid, {
        expectedGrid: grid,
        snapped,
        readbacks,
        note:
          grid === null
            ? "no grid expected at DSF 1 (informational; the css arm is read in this group too)"
            : undefined,
      });
    });

    test(`jitter-cell self-check SC8b ${key}: fractional layout`, async ({
      page,
    }, testInfo) => {
      selectBrowser(testInfo);
      test.setTimeout(120_000);
      await gotoHarness(page, "mobile-performance");
      /* SC8b: a fixed text block; the fractional parts of its heights are printed (informational) */
      const measured = await page.evaluate(() => {
        const el = document.createElement("div");
        el.style.cssText =
          "position:fixed;top:0;left:0;width:400px;font:14px/1.5 system-ui,sans-serif;";
        el.textContent = "lorem ipsum dolor sit amet ".repeat(40);
        document.body.appendChild(el);
        const rect = el.getBoundingClientRect().height;
        const out = {
          rectHeight: rect,
          offsetHeight: el.offsetHeight,
          scrollHeight: el.scrollHeight,
        };
        el.remove();
        return out;
      });
      recordSelfCheck(`SC8b ${key}`, null, {
        ...measured,
        fractionalPart: measured.rectHeight - Math.floor(measured.rectHeight),
        note: "informational: the fractional parts are printed; a layout with whole heights at this zoom cannot rule out a list-offset shift or a rounded row height as a cause",
      });
    });

    for (const cell of cells) {
      test(`jitter-cell ${cell.id}${cell.caveat ? ` (CSS zoom: ${cell.caveat})` : ""}`, async ({
        page,
      }, testInfo) => {
        selectBrowser(testInfo);
        test.setTimeout(480_000);
        /* run.sh sets JITTER_SEEDS x JITTER_REPEATS as the repeat count; seed = 1 + the seed block */
        const repeats = Number(process.env.JITTER_REPEATS ?? 3);
        const repeat = testInfo.repeatEachIndex;
        await runCase(page, testInfo, {
          position: cell.scenario === "S5" ? "P2" : "P1",
          rm: cell.rm,
          variant: cell.scenario === "S1" ? "a" : "none",
          script: cell.script === "prose" ? PROSE_SCRIPT_ID : MIXED_SCRIPT_ID,
          stream: cell.scenario === "S1" || cell.scenario === "S5",
          rects: true,
          park: false,
          repeat,
          seed: 1 + Math.floor(repeat / repeats),
          label: cell.id,
          cell,
        });
      });
    }
  });
}

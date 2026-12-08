/* Rest landing: the S3-rest-landing case (S3 is the wheel scenario). Test side
   only; the app is not changed. Setup as the stream matrix (wheel up to position
   P3, the farthest of the reading positions, in discrete notches), but the rest
   is INSIDE the analysed window (the matrix keeps it in setup), then 30 still
   frames after the landing. Output: runs/<name>.rest.json with the analysis and
   the per-landing table (analyze.ts restLandings). Report only: no assertion on
   the landing, because the before build and the after build both record it.

   WebKit only. */

import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import {
  expect,
  framesDrawn,
  gotoHarness,
  test,
  type Page,
  type TestInfo,
} from "./desktopTest";
import { analyseRun, restLandings } from "../jitter-harness/analyze";
import {
  VIEWPORT,
  bridgeEvents,
  installRecorder,
  markEvent,
  readRecording,
  setSetup,
} from "../jitter-harness/probe";
import {
  NOTCH_FRAME_GAP,
  NOTCH_PX,
  REST_MS,
  REST_QUIET_FRAMES,
  THRESHOLDS,
} from "../jitter-harness/thresholds";

/* Opt-in: these are long measurement runs for the jitter harness, not
   regression tests, so the normal Playwright suite skips them. run.sh and
   run-matrix.sh set JITTER_RUN=1; to run this file directly, set it yourself. */
test.skip(
  process.env.JITTER_RUN !== "1",
  "jitter harness measurement run, not a regression test: opt-in with JITTER_RUN=1 (run.sh sets it)",
);

const outDir = () =>
  process.env.JITTER_REST_OUT ??
  join(process.cwd(), "test-results", "jitter-rest", "adhoc");
const build = () => (process.env.JITTER_BUILD === "preview" ? "preview" : "dev");

function selectBrowser(testInfo: TestInfo) {
  test.skip(testInfo.project.name !== "webkit-desktop", "rest landing runs WebKit");
}

async function openSession(page: Page) {
  await gotoHarness(page, "mobile-performance");
  /* a pointer left over the transcript turns follow mode off */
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

/** the frames-based rest the spike used: REST_QUIET_FRAMES still frames, then REST_MS */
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

/** wheel up in discrete notches until P3 (the middle of the history) */
async function wheelToP3(page: Page): Promise<number> {
  const viewport = page.locator(VIEWPORT);
  await page.getByTestId("transcript-panel").hover();
  let notches = 0;
  for (;;) {
    const scrollTop = await viewport.evaluate((scroller) => scroller.scrollTop);
    const middle = await viewport.evaluate(
      (scroller) => (scroller.scrollHeight - scroller.clientHeight) / 2,
    );
    if (scrollTop <= middle) break;
    if (notches >= 400) throw new Error(`P3 not reached after ${notches} notches`);
    await page.mouse.wheel(0, -NOTCH_PX);
    await framesDrawn(page, NOTCH_FRAME_GAP);
    notches += 1;
  }
  await expect(viewport).toHaveAttribute("data-following", "false");
  return notches;
}

test("S3-rest-landing: wheel up to P3, then rest, inside the window", async ({
  page,
}, testInfo) => {
  selectBrowser(testInfo);
  test.setTimeout(240_000);
  await page.emulateMedia({
    reducedMotion: process.env.JITTER_REST_RM === "on" ? "reduce" : "no-preference",
  });
  await openSession(page);
  await installRecorder(page, true);
  const meta = await pageMeta(page);

  /* the analysed window opens before the wheel, so the carry and its landing are inside it */
  await setSetup(page, false);
  await markEvent(page, "window-open");
  const notches = await wheelToP3(page);
  await waitForRest(page);
  const heldKey = await heldKeyNow(page);
  /* 30 still frames after the landing (3.6: zero motion for 30 frames after the landing) */
  await framesDrawn(page, REST_QUIET_FRAMES);
  await markEvent(page, "window-close");

  const recording = await readRecording(page);
  const bridge = await bridgeEvents(page);
  const events = [...recording.events, ...bridge].sort((a, b) => a.t - b.t);
  const mark = (name: string) =>
    events.find((e) => e.type === "mark" && e.name === name);
  const openT = mark("window-open")?.t ?? 0;
  const closeT = mark("window-close")?.t ?? 0;
  const dsf = Number(meta.devicePixelRatio) || 1;
  const analysis = analyseRun(recording.frames, events, {
    mode: "read",
    windowStartT: openT,
    windowEndT: closeT,
    heldKey,
    build: build() as "dev" | "preview",
    rects: true,
    dsf,
    zoom: 1,
    screenScale: dsf,
  });
  const landings = restLandings(recording.frames, events, { dsf });

  const dir = join(outDir(), "runs");
  mkdirSync(dir, { recursive: true });
  const name = `S3-rest-landing__${testInfo.project.name}__${build()}__r${testInfo.repeatEachIndex}`;
  writeFileSync(
    join(dir, `${name}.rest.json`),
    JSON.stringify(
      {
        meta: {
          project: testInfo.project.name,
          build: build(),
          devicePixelRatio: meta.devicePixelRatio,
          userAgent: meta.userAgent,
          rmMatches: meta.rmMatches,
          reducedMotion: process.env.JITTER_REST_RM === "on",
          notches,
          heldKey,
          thresholds: THRESHOLDS,
          gitCommit: process.env.JITTER_COMMIT ?? "unknown",
        },
        landings,
        analysis,
      },
      null,
      2,
    ),
  );
});

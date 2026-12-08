import type { Page } from "@playwright/test";
import { expect, framesDrawn, gotoHarness, test } from "./desktopTest";

/* Jitter spike: an exploratory reproducer for the desktop session view.

   The user sees the held row move up and down while a reply streams far
   below, with the mouse wheel idle. This spec builds a 600-row session of mixed
   heights, wheels up through rows that were never drawn, stops all input, and
   then (with or without a stream) samples every animation frame from inside
   the page: the view's scrollTop, the held row's on-screen offset, the carried
   margin on the transcript content, every scrollTop write with its stack, and
   the frame gaps.

   Four cases: stream off or on, by "just wheeled" (sampling starts at the
   last notch) or "settled" (sampling starts after the view has been still for
   a number of frames). Failures: any on-screen movement of the held row that
   the view's own scroll does not explain, any view movement with input idle
   that a scrollTop write made, and any view movement down while reading up.
   Sampling is in frames, not wall time. */

const HISTORY_ITEMS = 600;
const VIEWPORT = '[data-slot="scroll-area-viewport"][data-following]';
const NOTCH_PX = 120;
const MAX_NOTCHES = 400;
const SAMPLE_FRAMES = 240;
const SETTLE_QUIET_FRAMES = 30;
const SETTLE_EXTRA_FRAMES = 120;
const STREAM_EVERY_FRAMES = 3;
const MOVE_PX = 0.5;

type Frame = {
  top: number;
  height: number;
  offset: number | null;
  margin: string;
  streamed: number;
  gap: number;
};
type Write = { frame: number; from: number; to: number; source: string; stack: string };
type Probe = {
  frames: Frame[];
  writes: Write[];
  streaming: boolean;
  streamed: number;
  heldKey: string | null;
};
type ProbeWindow = { __jitterSpike: Probe };

/* Opt-in: run with JITTER_SPIKE=1. This is an exploratory reproducer, not a product check. Its
   5 WebKit tests fail the same way on a build before the holdLive change as on one after it:
   they assert that no scrollTop write happens while input is idle, and the rest landing
   (comeToRest -> reconcile -> write) does write then. That landing is bookkeeping only, with no
   visible shift: the rest-landing case measured maxRowDevicePx 0, heldPx 0 and notTook false on
   every landing, before and after the change. The harness check for a visible rest shift is the
   S3-rest-landing case (transcript-session-jitter-rest.spec.ts; S3 is the wheel scenario). */
const SPIKE_OPT_IN = process.env.JITTER_SPIKE === "1";

test.describe("jitter spike: a reader far up a session while a reply streams", () => {
  test.beforeEach(async ({}, testInfo) => {
    test.skip(!SPIKE_OPT_IN, "exploratory reproducer: opt-in with JITTER_SPIKE=1");
    test.skip(
      testInfo.project.name !== "webkit-desktop",
      "the spike measures WebKit, the engine the desktop app draws in",
    );
  });

  /* Installs the per-frame sampler and the scrollTop write probe. Everything is
     inline so Playwright can serialise it. */
  async function installProbe(page: Page, every: number) {
    await page.evaluate(
      ({ viewport, every }) => {
        const scroller = document.querySelector<HTMLElement>(viewport)!;
        const probe: Probe = {
          frames: [],
          writes: [],
          streaming: false,
          streamed: 0,
          heldKey: null,
        };
        (window as unknown as ProbeWindow).__jitterSpike = probe;
        const real = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop")!;
        const read = () => real.get!.call(scroller) as number;
        Object.defineProperty(scroller, "scrollTop", {
          configurable: true,
          get: read,
          set: (value: number) => {
            const stack = (new Error().stack ?? "")
              .split("\n")
              .slice(1, 14)
              .map((line) => line.trim());
            probe.writes.push({
              frame: probe.frames.length,
              from: read(),
              to: Number(value),
              source:
                stack.find((line) => line.includes("/src/")) ??
                stack[0] ??
                "(no stack)",
              stack: stack.slice(0, 6).join(" | "),
            });
            real.set!.call(scroller, value);
          },
        });
        const chunk = (n: number) =>
          n % 7 === 3
            ? `\n\n\`\`\`ts\nconst streamed${n} = ${n};\n\`\`\``
            : n % 5 === 2
              ? `\n\n- a list item streamed as ${n}`
              : `\n\nMore of the reply, paragraph ${n}, long enough to wrap onto a second line in the column.`;
        let last = performance.now();
        const tick = (now: number) => {
          const held = probe.heldKey
            ? Array.from(
                scroller.querySelectorAll<HTMLElement>("[data-timeline-key]"),
              ).find((row) => row.dataset.timelineKey === probe.heldKey)
            : undefined;
          probe.frames.push({
            top: read(),
            height: scroller.scrollHeight,
            offset: held
              ? held.getBoundingClientRect().top - scroller.getBoundingClientRect().top
              : null,
            margin:
              scroller.querySelector<HTMLElement>("[data-transcript-content]")?.style
                .marginTop ?? "",
            streamed: probe.streamed,
            gap: now - last,
          });
          last = now;
          if (probe.streaming && probe.frames.length % every === 0) {
            probe.streamed += 1;
            window.__GENTS_MOBILE_PERFORMANCE__!.streamText(chunk(probe.streamed));
          }
          requestAnimationFrame(tick);
        };
        requestAnimationFrame(tick);
      },
      { viewport: VIEWPORT, every },
    );
  }

  async function openSession(page: Page) {
    await gotoHarness(page, "mobile-performance");
    await page.evaluate(
      (items) => window.__GENTS_MOBILE_PERFORMANCE__!.setMixedHistory(items),
      HISTORY_ITEMS,
    );
    await page.locator('[data-testid="session-session-large"]').click();
    await page
      .getByTestId("transcript-panel")
      .getByText("stream-start")
      .last()
      .waitFor();
    await expect(page.locator(VIEWPORT)).toHaveAttribute("data-following", "true");
  }

  /* One discrete wheel notch at a time, a few drawn frames apart, until the
     view is in the middle of the history. Returns the notch count. */
  async function wheelUpToMiddle(page: Page): Promise<number> {
    const viewport = page.locator(VIEWPORT);
    await page.getByTestId("transcript-panel").hover();
    let notches = 0;
    while (
      !(await viewport.evaluate(
        (scroller) =>
          scroller.scrollTop <= (scroller.scrollHeight - scroller.clientHeight) / 2,
      ))
    ) {
      if (notches >= MAX_NOTCHES) {
        throw new Error(`no middle of the history after ${notches} notches`);
      }
      await page.mouse.wheel(0, -NOTCH_PX);
      await framesDrawn(page, 3);
      notches += 1;
    }
    await expect(viewport).toHaveAttribute("data-following", "false");
    return notches;
  }

  /* The held row is the first row a reader would be looking at, taken when the
     input stops. */
  async function holdRow(
    page: Page,
  ): Promise<{ key: string | null; wheelEnd: number }> {
    return page.evaluate((viewport) => {
      const scroller = document.querySelector<HTMLElement>(viewport)!;
      const top = scroller.getBoundingClientRect().top;
      const row = Array.from(
        scroller.querySelectorAll<HTMLElement>("[data-timeline-key]"),
      ).find((candidate) => candidate.getBoundingClientRect().bottom > top + 200);
      const probe = (window as unknown as ProbeWindow).__jitterSpike;
      probe.heldKey = row?.dataset.timelineKey ?? null;
      return { key: probe.heldKey, wheelEnd: probe.frames.length };
    }, VIEWPORT);
  }

  /* Waits in frames, not time, until the view has not moved for `quiet` frames. */
  async function waitForRest(page: Page, quiet: number) {
    await page.evaluate(
      (quiet) =>
        new Promise<void>((resolve, reject) => {
          const probe = (window as unknown as ProbeWindow).__jitterSpike;
          const start = probe.frames.length;
          const step = () => {
            let still = 0;
            for (
              let i = probe.frames.length - 1;
              i > 0 && probe.frames[i].top === probe.frames[i - 1].top;
              i -= 1
            ) {
              still += 1;
            }
            if (still >= quiet) resolve();
            else if (probe.frames.length - start > 900) {
              reject(new Error("the view never came to rest"));
            } else requestAnimationFrame(step);
          };
          requestAnimationFrame(step);
        }),
      quiet,
    );
  }

  async function readProbe(page: Page): Promise<Probe> {
    return page.evaluate(() => (window as unknown as ProbeWindow).__jitterSpike);
  }

  /* Pure analysis of the recorded frames. `wheelEnd` is the frame at which input
     stopped and the held row was taken; `idleFrom` is the first frame sampled
     with input idle. */
  function analyze(probe: Probe, wheelEnd: number, idleFrom: number) {
    const { frames, writes } = probe;
    const writesAt = (i: number) => writes.filter((write) => write.frame === i);
    const idle = {
      frames: 0,
      heldMoves: 0,
      heldMovesUp: 0,
      maxHeldMove: 0,
      contentShifts: 0,
      nativeTailFrames: 0,
      idleWrites: [] as Write[],
      marginChanges: 0,
      gapsOver50ms: 0,
      maxGapMs: 0,
      streamedFrames: 0,
    };
    const againstWheelWhileReading: number[] = [];
    const againstWheelWhileIdle: number[] = [];
    for (let i = 1; i < frames.length; i += 1) {
      const a = frames[i - 1];
      const b = frames[i];
      const dTop = b.top - a.top;
      if (dTop > MOVE_PX) {
        if (i < idleFrom) againstWheelWhileReading.push(i);
        else againstWheelWhileIdle.push(i);
      }
      if (i < idleFrom) continue;
      idle.frames += 1;
      idle.maxGapMs = Math.max(idle.maxGapMs, b.gap);
      if (b.gap > 50) idle.gapsOver50ms += 1;
      if (b.margin !== a.margin) idle.marginChanges += 1;
      if (b.streamed > a.streamed) idle.streamedFrames += 1;
      if (a.offset !== null && b.offset !== null) {
        const dOff = b.offset - a.offset;
        if (Math.abs(dTop) < MOVE_PX && Math.abs(dOff) >= MOVE_PX) {
          idle.heldMoves += 1;
          idle.maxHeldMove = Math.max(idle.maxHeldMove, Math.abs(dOff));
          if (dOff < 0) idle.heldMovesUp += 1;
        }
        /* the view's own scroll moves the row by -dTop; anything else is the
           row moving against its content (a layout or margin change) */
        if (Math.abs(dOff + dTop) >= MOVE_PX) idle.contentShifts += 1;
      }
      if (Math.abs(dTop) >= MOVE_PX && writesAt(i).length === 0)
        idle.nativeTailFrames += 1;
      idle.idleWrites.push(
        ...writesAt(i).filter((write) => Math.abs(write.to - write.from) >= MOVE_PX),
      );
    }
    const failures: string[] = [];
    if (idle.heldMoves > 0) {
      failures.push(
        `held row moved on screen while the view was still in ${idle.heldMoves} idle frames (max ${idle.maxHeldMove.toFixed(2)} px)`,
      );
    }
    if (idle.contentShifts > 0) {
      failures.push(
        `held row shifted against its content in ${idle.contentShifts} idle frames`,
      );
    }
    if (idle.idleWrites.length > 0) {
      failures.push(
        `scrollTop was written ${idle.idleWrites.length} times with input idle`,
      );
    }
    if (againstWheelWhileReading.length + againstWheelWhileIdle.length > 0) {
      failures.push(
        `the view moved down while reading up in ${againstWheelWhileReading.length + againstWheelWhileIdle.length} frames`,
      );
    }
    return {
      frameCount: frames.length,
      wheelEnd,
      idleFrom,
      idle,
      againstWheelWhileReading: againstWheelWhileReading.slice(0, 20),
      againstWheelWhileIdle: againstWheelWhileIdle.slice(0, 20),
      writes: writes.map((write) => ({
        frame: write.frame,
        from: Math.round(write.from * 100) / 100,
        to: Math.round(write.to * 100) / 100,
        source: write.source,
        stack: write.stack,
      })),
      failures,
    };
  }

  test("one discrete wheel notch moves the view in frames the probe can read", async ({
    page,
  }, testInfo) => {
    await openSession(page);
    await installProbe(page, STREAM_EVERY_FRAMES);
    await framesDrawn(page, 20);
    const beforeNotch = (await readProbe(page)).frames.length;
    await page.getByTestId("transcript-panel").hover();
    await page.mouse.wheel(0, -NOTCH_PX);
    await framesDrawn(page, 40);
    const probe = await readProbe(page);
    const moves = probe.frames
      .slice(beforeNotch - 1)
      .map((frame, k, all) => (k === 0 ? 0 : frame.top - all[k - 1].top));
    await testInfo.attach("notch-frames.json", {
      body: JSON.stringify(
        {
          notchPx: NOTCH_PX,
          framesAfterNotch: moves.length,
          scrollTopDeltaPerFrame: moves,
          writes: probe.writes,
        },
        null,
        2,
      ),
      contentType: "application/json",
    });
    expect(moves.reduce((sum, move) => sum + move, 0)).toBeLessThan(0);
  });

  for (const stream of [false, true]) {
    for (const settled of [false, true]) {
      const name = `${stream ? "stream on" : "stream off"}, ${settled ? "settled" : "just wheeled"}`;
      test(`${name}: the held row stays still with input idle`, async ({
        page,
      }, testInfo) => {
        test.setTimeout(300_000);
        await openSession(page);
        await installProbe(page, STREAM_EVERY_FRAMES);
        const notches = await wheelUpToMiddle(page);
        const held = await holdRow(page);
        expect(held.key, "no row was on screen to hold").not.toBeNull();
        if (settled) {
          await waitForRest(page, SETTLE_QUIET_FRAMES);
          await framesDrawn(page, SETTLE_EXTRA_FRAMES);
        }
        const idleFrom = (await readProbe(page)).frames.length;
        await page.evaluate((on) => {
          (window as unknown as ProbeWindow).__jitterSpike.streaming = on;
        }, stream);
        await framesDrawn(page, SAMPLE_FRAMES);
        await page.evaluate(() => {
          (window as unknown as ProbeWindow).__jitterSpike.streaming = false;
        });
        await framesDrawn(page, 10);
        const result = analyze(await readProbe(page), held.wheelEnd, idleFrom);
        await testInfo.attach("jitter-metrics.json", {
          body: JSON.stringify(
            { case: name, notches, heldKey: held.key, ...result },
            null,
            2,
          ),
          contentType: "application/json",
        });
        expect(result.failures, JSON.stringify(result.idle)).toEqual([]);
      });
    }
  }
});

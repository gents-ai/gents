import type { Locator, Page } from "@playwright/test";
import {
  composer,
  expect,
  gotoHarness,
  scrollAtRest,
  sendButton,
  test,
} from "./desktopTest";

async function openLargeMobileSession(
  page: Page,
  options: { holdOlder?: boolean; historySize?: number } = {},
) {
  await page.clock.install();
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoHarness(page, "mobile-performance");
  if (options.historySize !== undefined) {
    await page.evaluate(
      (n) => window.__GENTS_MOBILE_PERFORMANCE__!.setHistorySize(n),
      options.historySize,
    );
  }
  if (options.holdOlder) {
    await page.evaluate(() => window.__GENTS_MOBILE_PERFORMANCE__!.holdOlderPages());
  }
  await page.getByTestId("session-session-large").click();
  await page.getByTestId("transcript-panel").getByText("stream-start").last().waitFor();
  const viewport = page.locator('[data-slot="scroll-area-viewport"][data-following]');
  await expect(viewport).not.toHaveAttribute("data-landing", "");
  await scrollAtRest(viewport);
  return viewport;
}

async function advanceClock(page: Page, totalMs: number, stepMs = 16) {
  for (let elapsed = 0; elapsed < totalMs; elapsed += stepMs) {
    await page.clock.runFor(Math.min(stepMs, totalMs - elapsed));
  }
}

async function pauseClock(page: Page) {
  await page.clock.pauseAt(await page.evaluate(() => Date.now() + 60_000));
  await page.clock.runFor(1000);
}

async function carriedMargin(viewport: Locator) {
  return viewport
    .locator("[data-transcript-content]")
    .evaluate((content: HTMLElement) => content.style.marginTop);
}

test("a touch fling keeps the reader's place after the finger lifts", async ({
  page,
}, testInfo) => {
  test.skip(
    !["webkit-desktop", "chromium-desktop"].includes(testInfo.project.name),
    "one narrow layout per engine",
  );
  const viewport = await openLargeMobileSession(page);
  await pauseClock(page);

  await viewport.evaluate((scroller) => {
    const touch = (
      type: string,
      touches: { identifier: number; clientY: number }[],
      changed: { identifier: number; clientY: number }[],
    ) =>
      scroller.dispatchEvent(
        Object.assign(new Event(type, { bubbles: true }), {
          touches,
          changedTouches: changed,
        }),
      );
    touch(
      "touchstart",
      [{ identifier: 1, clientY: 200 }],
      [{ identifier: 1, clientY: 200 }],
    );
    touch(
      "touchmove",
      [{ identifier: 1, clientY: 240 }],
      [{ identifier: 1, clientY: 240 }],
    );
    touch("touchend", [], [{ identifier: 1, clientY: 240 }]);
  });

  const positions: { expected: number; actual: number }[] = [];
  for (let step = 0; step < 12; step += 1) {
    const sample = await viewport.evaluate((scroller) => {
      const expected = scroller.scrollTop - 24;
      scroller.scrollTop = expected;
      scroller.dispatchEvent(new Event("scroll"));
      return { expected, actual: scroller.scrollTop };
    });
    positions.push(sample);
    await advanceClock(page, 60);
  }

  const reader = await viewport.evaluate((scroller) => {
    const viewTop = scroller.getBoundingClientRect().top;
    const row = [...scroller.querySelectorAll<HTMLElement>("[data-row-key]")].find(
      (item) => item.getBoundingClientRect().bottom > viewTop + 72,
    )!;
    return {
      key: row.dataset.rowKey!,
      beforeRest: row.getBoundingClientRect().top - viewTop,
    };
  });

  await advanceClock(page, 400);
  await expect.poll(() => carriedMargin(viewport)).toBe("");

  const afterRest = await viewport.evaluate((scroller, key) => {
    const viewTop = scroller.getBoundingClientRect().top;
    const row = scroller.querySelector<HTMLElement>(
      `[data-row-key="${CSS.escape(key)}"]`,
    )!;
    return row.getBoundingClientRect().top - viewTop;
  }, reader.key);

  for (const { expected, actual } of positions)
    expect(actual - expected, JSON.stringify(positions)).toBeLessThanOrEqual(1);
  expect(Math.abs(afterRest - reader.beforeRest)).toBeLessThanOrEqual(1);
  await expect(viewport).toHaveAttribute("data-following", "false");
});

test("holding a finger or lifting a cross-target second finger never writes scrollTop or fights momentum", async ({
  page,
}, testInfo) => {
  test.skip(
    testInfo.project.name !== "webkit-desktop",
    "WebKit defers position writes while touch or momentum moves the view",
  );
  const viewport = await openLargeMobileSession(page, { holdOlder: true });
  await pauseClock(page);

  await viewport.evaluate((scroller) => {
    const native = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop")!;
    let writes = 0;
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => native.get!.call(scroller),
      set: (value: number) => {
        writes += 1;
        native.set!.call(scroller, value);
      },
    });
    const touchOn = (
      target: EventTarget,
      type: string,
      touches: { identifier: number; clientY: number }[],
      changed: { identifier: number; clientY: number }[],
    ) =>
      target.dispatchEvent(
        Object.assign(new Event(type, { bubbles: true }), {
          touches,
          changedTouches: changed,
        }),
      );
    const move = (top: number) => {
      native.set!.call(scroller, top);
      scroller.dispatchEvent(new Event("scroll"));
    };

    touchOn(
      scroller,
      "touchstart",
      [{ identifier: 1, clientY: 200 }],
      [{ identifier: 1, clientY: 200 }],
    );
    touchOn(
      scroller,
      "touchmove",
      [{ identifier: 1, clientY: 320 }],
      [{ identifier: 1, clientY: 320 }],
    );
    move((native.get!.call(scroller) as number) - 240);

    const viewTop = scroller.getBoundingClientRect().top;
    const rows = [...scroller.querySelectorAll<HTMLElement>("[data-timeline-key]")];
    const reader = rows.find(
      (row) => row.getBoundingClientRect().bottom > viewTop + 72,
    )!;
    const above = rows
      .filter((row) => row.getBoundingClientRect().bottom < viewTop)
      .at(-1)!;
    const beforeHold = reader.getBoundingClientRect().top - viewTop;

    Object.assign(window, {
      __touchProbe: {
        writes: () => writes,
        offset: () =>
          reader.getBoundingClientRect().top - scroller.getBoundingClientRect().top,
        beforeHold,
        growAbove: (px: number) => {
          above.style.paddingTop = `${px}px`;
        },
        touchOn,
        move,
        nativeTop: () => native.get!.call(scroller) as number,
        cleanup: () => {
          delete (scroller as Partial<HTMLElement>).scrollTop;
        },
      },
    });
  });

  try {
    /* finger A holds still past REST_MS while a row above grows */
    await page.evaluate(() =>
      (
        window as unknown as { __touchProbe: { growAbove: (px: number) => void } }
      ).__touchProbe.growAbove(120),
    );
    await advanceClock(page, 350);
    const duringHold = await page.evaluate(() => {
      const p = (
        window as unknown as {
          __touchProbe: {
            writes: () => number;
            offset: () => number;
            beforeHold: number;
          };
        }
      ).__touchProbe;
      return { writes: p.writes(), offset: p.offset(), beforeHold: p.beforeHold };
    });
    expect(duringHold.writes).toBe(0);
    expect(Math.abs(duringHold.offset - duringHold.beforeHold)).toBeLessThanOrEqual(1);

    /* finger B touches transcript and lifts outside (on document.body) while finger A stays down */
    await viewport.evaluate((scroller) => {
      const p = (
        window as unknown as {
          __touchProbe: {
            touchOn: (
              t: EventTarget,
              type: string,
              touches: { identifier: number; clientY: number }[],
              changed: { identifier: number; clientY: number }[],
            ) => void;
            growAbove: (px: number) => void;
          };
        }
      ).__touchProbe;
      p.touchOn(
        scroller,
        "touchstart",
        [
          { identifier: 1, clientY: 320 },
          { identifier: 2, clientY: 420 },
        ],
        [{ identifier: 2, clientY: 420 }],
      );
      p.touchOn(
        document.body,
        "touchend",
        [{ identifier: 1, clientY: 320 }],
        [{ identifier: 2, clientY: 420 }],
      );
      p.growAbove(240);
    });
    await advanceClock(page, 350);
    const afterSecondLift = await page.evaluate(() => {
      const p = (
        window as unknown as {
          __touchProbe: {
            writes: () => number;
            offset: () => number;
            beforeHold: number;
          };
        }
      ).__touchProbe;
      return { writes: p.writes(), offset: p.offset(), beforeHold: p.beforeHold };
    });
    expect(afterSecondLift.writes).toBe(0);
    expect(
      Math.abs(afterSecondLift.offset - afterSecondLift.beforeHold),
    ).toBeLessThanOrEqual(1);

    /* finger A lifts outside transcript (on document.body) and inertia immediately runs:
       no write may fire during inertia, and carried correction lands cleanly at rest */
    await page.evaluate(() => {
      const p = (
        window as unknown as {
          __touchProbe: {
            touchOn: (
              t: EventTarget,
              type: string,
              touches: { identifier: number; clientY: number }[],
              changed: { identifier: number; clientY: number }[],
            ) => void;
          };
        }
      ).__touchProbe;
      p.touchOn(document.body, "touchend", [], [{ identifier: 1, clientY: 320 }]);
    });

    for (let step = 0; step < 6; step += 1) {
      await page.evaluate(() => {
        const p = (
          window as unknown as {
            __touchProbe: { move: (top: number) => void; nativeTop: () => number };
          }
        ).__touchProbe;
        p.move(p.nativeTop() - 24);
      });
      await advanceClock(page, 40);
    }

    const duringMomentum = await page.evaluate(() => {
      const p = (
        window as unknown as {
          __touchProbe: { writes: () => number; offset: () => number };
        }
      ).__touchProbe;
      return { writes: p.writes(), offset: p.offset() };
    });
    expect(duringMomentum.writes).toBe(0);

    await advanceClock(page, 400);
    await expect.poll(() => carriedMargin(viewport)).toBe("");
    const afterRest = await page.evaluate(() => {
      const p = (
        window as unknown as {
          __touchProbe: { writes: () => number; offset: () => number };
        }
      ).__touchProbe;
      return { writes: p.writes(), offset: p.offset() };
    });
    expect(afterRest.writes).toBeGreaterThan(0);
    expect(Math.abs(afterRest.offset - duringMomentum.offset)).toBeLessThanOrEqual(1);
  } finally {
    await page.evaluate(() =>
      (
        window as unknown as { __touchProbe?: { cleanup: () => void } }
      ).__touchProbe?.cleanup(),
    );
  }
});

test("a WebKit touch scroll caught mid-momentum without touchstart does not snap back after rest", async ({
  page,
}, testInfo) => {
  test.skip(
    testInfo.project.name !== "webkit-desktop",
    "WebKit swallows touchstart on a touch that catches an in-flight momentum scroll",
  );
  const viewport = await openLargeMobileSession(page, { holdOlder: true });
  await pauseClock(page);

  await viewport.evaluate((scroller) => {
    const touch = (
      type: string,
      touches: { identifier: number; clientY: number }[],
      changed: { identifier: number; clientY: number }[],
    ) =>
      scroller.dispatchEvent(
        Object.assign(new Event(type, { bubbles: true }), {
          touches,
          changedTouches: changed,
        }),
      );
    touch(
      "touchstart",
      [{ identifier: 1, clientY: 200 }],
      [{ identifier: 1, clientY: 200 }],
    );
    touch(
      "touchmove",
      [{ identifier: 1, clientY: 300 }],
      [{ identifier: 1, clientY: 300 }],
    );
    scroller.scrollTop -= 120;
    scroller.dispatchEvent(new Event("scroll"));
    touch("touchend", [], [{ identifier: 1, clientY: 300 }]);
  });

  /* inertia runs past INTENT_MS so lastInputAt ages out while momentum stays active */
  for (let step = 0; step < 6; step += 1) {
    await advanceClock(page, 60);
    await viewport.evaluate((scroller) => {
      scroller.scrollTop -= 20;
      scroller.dispatchEvent(new Event("scroll"));
    });
  }

  /* brief pause past REST_MS (150ms) clears readerScrolling via comeToRest,
     while staying inside the caught-momentum window (< INTENT_MS = 300ms) */
  await advanceClock(page, 200);

  const reader = await viewport.evaluate((scroller) => {
    const viewTop = scroller.getBoundingClientRect().top;
    const row = [...scroller.querySelectorAll<HTMLElement>("[data-row-key]")].find(
      (item) => item.getBoundingClientRect().bottom > viewTop + 72,
    )!;
    return {
      key: row.dataset.rowKey!,
      beforeDrag: row.getBoundingClientRect().top - viewTop,
    };
  });

  /* simulate WebKit's caught-momentum drag dispatching only scroll events */
  for (let step = 0; step < 6; step += 1) {
    await viewport.evaluate((scroller) => {
      scroller.scrollTop -= 40;
      scroller.dispatchEvent(new Event("scroll"));
    });
    await advanceClock(page, 32);
  }

  const afterDrag = await viewport.evaluate((scroller, key) => {
    const viewTop = scroller.getBoundingClientRect().top;
    const row = scroller.querySelector<HTMLElement>(
      `[data-row-key="${CSS.escape(key)}"]`,
    )!;
    return row.getBoundingClientRect().top - viewTop;
  }, reader.key);

  await advanceClock(page, 400);
  await expect.poll(() => carriedMargin(viewport)).toBe("");

  const afterRest = await viewport.evaluate((scroller, key) => {
    const viewTop = scroller.getBoundingClientRect().top;
    const row = scroller.querySelector<HTMLElement>(
      `[data-row-key="${CSS.escape(key)}"]`,
    )!;
    return row.getBoundingClientRect().top - viewTop;
  }, reader.key);

  expect(afterDrag - reader.beforeDrag).toBeGreaterThan(200);
  expect(Math.abs(afterRest - afterDrag)).toBeLessThanOrEqual(2);
  await expect(viewport).toHaveAttribute("data-following", "false");
});

test("a post-touch browser scroll clamp does not corrupt a held turn", async ({
  page,
}, testInfo) => {
  test.skip(
    !["webkit-desktop", "chromium-desktop"].includes(testInfo.project.name),
    "one narrow layout per engine",
  );
  await page.clock.install();
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoHarness(page, "mobile-performance");
  await page.evaluate(() =>
    window.localStorage.setItem(
      "gents-preferences",
      JSON.stringify({ state: { sentTurn: "anchor" }, version: 1 }),
    ),
  );
  await gotoHarness(page, "mobile-performance");
  await page.evaluate(() => window.__GENTS_MOBILE_PERFORMANCE__!.holdOlderPages());
  await page.getByTestId("session-session-large").click();
  const panel = page.getByTestId("transcript-panel");
  await panel.getByText("stream-start").last().waitFor();
  const viewport = page.locator('[data-slot="scroll-area-viewport"][data-following]');
  await expect(viewport).not.toHaveAttribute("data-landing", "");
  await scrollAtRest(viewport);

  await page.evaluate(() =>
    window.__GENTS_MOBILE_PERFORMANCE__!.endReply({
      live: "drop",
      saved: true,
      completed: true,
    }),
  );
  await composer(page).fill("clamp check");
  await sendButton(page).click();
  const turn = panel.locator("[data-turn]").last();
  await expect(turn).toContainText("clamp check");
  await expect(viewport).toHaveAttribute("data-following", "false");
  const turnOffset = () =>
    turn.evaluate((el) => {
      const scroller = el.closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
      return Math.round(
        el.getBoundingClientRect().top - scroller.getBoundingClientRect().top,
      );
    });
  await expect
    .poll(async () => Math.abs((await turnOffset()) - 88))
    .toBeLessThanOrEqual(1);
  await scrollAtRest(viewport);

  await pauseClock(page);
  const before = await turnOffset();

  /* simulate a prior touch tap followed by content below shrinking and clamping
     scrollTop by 120px, then growing back: without browserClamp protection,
     onScroll would corrupt the held offset by +120px and drop "turn" mode */
  const clamped = await viewport.evaluate((scroller) => {
    scroller.dispatchEvent(
      Object.assign(new Event("touchstart", { bubbles: true }), {
        touches: [{ identifier: 1, clientY: 300 }],
        changedTouches: [{ identifier: 1, clientY: 300 }],
      }),
    );
    scroller.dispatchEvent(
      Object.assign(new Event("touchend", { bubbles: true }), {
        touches: [],
        changedTouches: [{ identifier: 1, clientY: 300 }],
      }),
    );
    const room = scroller.querySelector<HTMLElement>(
      '[data-testid="transcript-panel"] > div[aria-hidden="true"]',
    )!;
    const originalHeight = parseFloat(room.style.height || "0");
    const topBefore = scroller.scrollTop;
    room.style.height = `${Math.max(0, originalHeight - 160)}px`;
    const topClamped = scroller.scrollTop;
    scroller.dispatchEvent(new Event("scroll"));
    room.style.height = `${originalHeight}px`;
    return { originalHeight, topBefore, topClamped };
  });
  expect(clamped.originalHeight).toBeGreaterThan(160);
  expect(clamped.topClamped).toBeLessThan(clamped.topBefore - 60);

  await advanceClock(page, 350);
  const after = await turnOffset();
  expect(Math.abs(after - before)).toBeLessThanOrEqual(1);
  await expect(viewport).toHaveAttribute("data-following", "false");
});

test("sub-slop finger jitter at the foot does not drop live reply following", async ({
  page,
}, testInfo) => {
  test.skip(
    !["webkit-desktop", "chromium-desktop"].includes(testInfo.project.name),
    "one narrow layout per engine",
  );
  const viewport = await openLargeMobileSession(page, {
    holdOlder: true,
    historySize: 10,
  });
  await expect(viewport).toHaveAttribute("data-following", "true");

  await viewport.evaluate((scroller) => {
    const touch = (
      type: string,
      touches: { identifier: number; clientY: number }[],
      changed: { identifier: number; clientY: number }[],
    ) =>
      scroller.dispatchEvent(
        Object.assign(new Event(type, { bubbles: true }), {
          touches,
          changedTouches: changed,
        }),
      );
    /* finger drags up (trying to scroll down at foot) then jitters back by 1px */
    touch(
      "touchstart",
      [{ identifier: 1, clientY: 300 }],
      [{ identifier: 1, clientY: 300 }],
    );
    touch(
      "touchmove",
      [{ identifier: 1, clientY: 200 }],
      [{ identifier: 1, clientY: 200 }],
    );
    touch(
      "touchmove",
      [{ identifier: 1, clientY: 201 }],
      [{ identifier: 1, clientY: 201 }],
    );
    touch("touchend", [], [{ identifier: 1, clientY: 201 }]);
  });

  await expect(viewport).toHaveAttribute("data-following", "true");
  const beforeTop = await viewport.evaluate((s) => s.scrollTop);
  await page.evaluate(() =>
    window.__GENTS_MOBILE_PERFORMANCE__!.streamText(
      "\n\nMore live output after minor touch jitter at the bottom.",
    ),
  );
  await viewport
    .getByText("More live output after minor touch jitter at the bottom.")
    .waitFor();
  await expect(viewport).toHaveAttribute("data-following", "true");
  await expect
    .poll(() => viewport.evaluate((s) => s.scrollTop))
    .toBeGreaterThan(beforeTop);
  await scrollAtRest(viewport);
  const gap = await viewport.evaluate(
    (s) => s.scrollHeight - s.clientHeight - s.scrollTop,
  );
  expect(Math.abs(gap)).toBeLessThanOrEqual(1);
});

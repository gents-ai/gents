import { expect, framesDrawn, gotoHarness, scrollAtRest, test } from "./desktopTest";

test("scrolling up a long session does not wait at the top for each page", async ({
  page,
}, testInfo) => {
  test.skip(
    !["webkit-desktop", "chromium-desktop"].includes(testInfo.project.name),
    "one layout per engine",
  );
  test.slow();
  await page.setViewportSize({ width: 1500, height: 900 });
  await gotoHarness(page, "mobile-performance");
  await page.locator('[data-testid="session-session-large"]').click();
  const panel = page.getByTestId("transcript-panel");
  await panel.getByText("stream-start").last().waitFor();
  await page.evaluate(() =>
    window.__GENTS_MOBILE_PERFORMANCE__!.setOlderPageDelay(400),
  );

  await page.evaluate(() => {
    const scroller = document
      .querySelector('[data-testid="transcript-panel"]')!
      .closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
    const content = scroller.querySelector<HTMLElement>("[data-transcript-content]")!;
    const frames: { top: number; rows: number; t: number }[] = [];
    /* `top` is how far the rows read reach above the view: while the reader's
       wheel moves, the owner carries rows that landed above on the content,
       so the view's own position can reach 0 with those rows still above */
    const tick = () => {
      frames.push({
        top: scroller.getBoundingClientRect().top - content.getBoundingClientRect().top,
        rows: Number(
          scroller.querySelector("[data-transcript-list]")?.getAttribute("data-rows") ??
            0,
        ),
        t: performance.now(),
      });
      requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
    Object.assign(window, { __olderFrames: frames });
  });

  /* a notch at a time, until four pages more than the first view are read.
     A wheel returns once the page has taken it, so under load each notch
     takes longer: the reading ends at the rows reached, not a notch count */
  const goal = async () =>
    page.evaluate(() => {
      const seen = (window as unknown as { __olderFrames: { rows: number }[] })
        .__olderFrames;
      return Math.max(...seen.map((f) => f.rows)) >= seen[0]!.rows + 160;
    });
  await panel.hover();
  for (let i = 0; i < 240; i += 1) {
    await page.mouse.wheel(0, -120);
    await page.waitForTimeout(50);
    if (i % 8 === 7 && (await goal())) break;
  }

  const frames = await page.evaluate(
    () =>
      (
        window as unknown as {
          __olderFrames: { top: number; rows: number; t: number }[];
        }
      ).__olderFrames,
  );
  const allRows = Math.max(...frames.map((f) => f.rows));
  let waited = 0;
  for (let i = 1; i < frames.length; i += 1)
    if (frames[i].top <= 2 && frames[i].rows < allRows)
      waited += frames[i].t - frames[i - 1].t;
  console.log(
    `rows ${frames[0].rows} -> ${allRows}, waited at the top ${Math.round(waited)} ms`,
  );
  expect(allRows).toBeGreaterThanOrEqual(frames[0].rows + 160);
  expect(waited).toBeLessThan(150);
});

test("a page landing views above the reader leaves their row in place", async ({
  page,
}, testInfo) => {
  test.skip(
    !["webkit-desktop", "chromium-desktop"].includes(testInfo.project.name),
    "one layout per engine",
  );
  await page.setViewportSize({ width: 1500, height: 900 });
  await gotoHarness(page, "mobile-performance");
  await page.evaluate(() => window.__GENTS_MOBILE_PERFORMANCE__!.holdOlderPages());
  await page.locator('[data-testid="session-session-large"]').click();
  const panel = page.getByTestId("transcript-panel");
  await panel.getByText("stream-start").last().waitFor();

  await panel.evaluate((node) => {
    const scroller = node.closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
    scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -1, bubbles: true }));
    scroller.scrollTop = 2 * scroller.clientHeight;
    return null;
  });
  await page.evaluate(
    () =>
      new Promise((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(resolve)),
      ),
  );
  await expect
    .poll(() =>
      page.evaluate(() => window.__GENTS_MOBILE_PERFORMANCE__!.pendingOlderPages()),
    )
    .toBeGreaterThan(0);
  const before = await panel.evaluate((node) => {
    const scroller = node.closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
    const view = scroller.getBoundingClientRect();
    const row = document
      .elementFromPoint(view.left + view.width / 2, view.top + view.height / 2)!
      .closest<HTMLElement>("[data-timeline-key]")!;
    return {
      key: row.dataset.timelineKey!,
      top: row.getBoundingClientRect().top,
      rows: Number(
        scroller.querySelector("[data-transcript-list]")?.getAttribute("data-rows") ??
          0,
      ),
    };
  });
  await page.evaluate(() => window.__GENTS_MOBILE_PERFORMANCE__!.releaseOlderPages());
  const row = page.locator(`[data-timeline-key="${before.key}"]`);
  await expect
    .poll(() =>
      panel.evaluate((node) =>
        Number(
          node
            .closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!
            .querySelector("[data-transcript-list]")
            ?.getAttribute("data-rows") ?? 0,
        ),
      ),
    )
    .toBeGreaterThan(before.rows);
  await page.waitForTimeout(200);
  const after = await row.evaluate((el) => el.getBoundingClientRect().top);
  expect(Math.abs(after - before.top)).toBeLessThan(1);
});

test("a page landing while the reader scrolls is not put back with a write until the view rests", async ({
  page,
}, testInfo) => {
  test.skip(
    !["webkit-desktop", "chromium-desktop"].includes(testInfo.project.name),
    "one layout per engine",
  );
  test.slow();
  await page.setViewportSize({ width: 1500, height: 900 });
  await gotoHarness(page, "mobile-performance");
  await page.locator('[data-testid="session-session-large"]').click();
  const panel = page.getByTestId("transcript-panel");
  await panel.getByText("stream-start").last().waitFor();
  await page.evaluate(() =>
    window.__GENTS_MOBILE_PERFORMANCE__!.setOlderPageDelay(400),
  );

  await panel.evaluate((node) => {
    const scroller = node.closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
    const native = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop")!;
    const writes: { by: number; sinceMoved: number; from: number }[] = [];
    let movedAt = -Infinity;
    let reading = false;
    scroller.addEventListener(
      "wheel",
      () => {
        reading = true;
        movedAt = performance.now();
      },
      { capture: true, passive: true },
    );
    /* a scroll the page's own write caused is not the reader moving */
    let lastWritten = NaN;
    scroller.addEventListener(
      "scroll",
      () => {
        if (Math.abs(native.get!.call(scroller) - lastWritten) >= 1)
          movedAt = performance.now();
      },
      { capture: true, passive: true },
    );
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => native.get!.call(scroller),
      set: (value: number) => {
        const from = native.get!.call(scroller) as number;
        if (reading)
          writes.push({
            by: value - from,
            sinceMoved: performance.now() - movedAt,
            from,
          });
        native.set!.call(scroller, value);
        lastWritten = native.get!.call(scroller) as number;
      },
    });
    Object.assign(window, { __writes: writes });
  });

  /* the scroller, not the panel: hovering the panel, taller than the view,
     scrolls it into view near the top before any wheel, and the page that
     move asks for lands and is put back before the reader scrolls */
  await page.locator('[data-slot="scroll-area-viewport"][data-following]').hover();
  for (let i = 0; i < 60; i += 1) {
    await page.mouse.wheel(0, -120);
    await page.waitForTimeout(40);
  }
  await expect
    .poll(() =>
      page.evaluate(
        () =>
          (window as unknown as { __writes: { by: number }[] }).__writes.filter(
            (write) => Math.abs(write.by) > 450,
          ).length,
      ),
    )
    .toBeGreaterThan(0);
  await expect
    .poll(() =>
      panel.evaluate(
        (node) =>
          getComputedStyle(node.closest<HTMLElement>("[data-transcript-content]")!)
            .marginTop,
      ),
    )
    .toBe("0px");

  const { writes, rows, hidden } = await panel.evaluate((node) => {
    const scroller = node.closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
    return {
      writes: (
        window as unknown as {
          __writes: { by: number; sinceMoved: number; from: number }[];
        }
      ).__writes,
      rows: Number(
        scroller.querySelector("[data-transcript-list]")?.getAttribute("data-rows") ??
          0,
      ),
      hidden: getComputedStyle(scroller.querySelector("[data-transcript-content]")!)
        .marginTop,
    };
  });
  const pagesPutBack = writes.filter((w) => Math.abs(w.by) > 450);
  expect(rows).toBeGreaterThan(40);
  expect(pagesPutBack.length).toBeGreaterThan(0);
  /* WebKit drops a write made while the reader's scroll moves: there the
     landing is carried by the list and written once the view rests */
  if (testInfo.project.name.startsWith("webkit"))
    expect(pagesPutBack.filter((w) => w.sinceMoved < 140 && w.from > 0)).toEqual([]);
  expect(hidden).toBe("0px");
});

test("a page landing mid-wheel keeps the wheel's whole travel", async ({
  page,
}, testInfo) => {
  test.skip(
    !["webkit-desktop", "chromium-desktop"].includes(testInfo.project.name),
    "one layout per engine",
  );
  test.slow();
  await page.setViewportSize({ width: 1500, height: 900 });
  await gotoHarness(page, "mobile-performance");
  await page.locator('[data-testid="session-session-large"]').click();
  const panel = page.getByTestId("transcript-panel");
  await panel.getByText("stream-start").last().waitFor();
  await page.evaluate(() =>
    window.__GENTS_MOBILE_PERFORMANCE__!.setOlderPageDelay(200),
  );

  /* the wheel, the view's own moves, and every position write on one clock; a
     write remembers how long after the reader's last wheel or scroll it came */
  await panel.evaluate((node) => {
    const scroller = node.closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
    const native = Object.getOwnPropertyDescriptor(Element.prototype, "scrollTop")!;
    const writes: { by: number; sinceMoved: number; from: number }[] = [];
    let movedAt = -Infinity;
    let reading = false;
    scroller.addEventListener(
      "wheel",
      () => {
        reading = true;
        movedAt = performance.now();
      },
      { capture: true, passive: true },
    );
    /* a scroll the page's own write caused is not the reader moving */
    let lastWritten = NaN;
    scroller.addEventListener(
      "scroll",
      () => {
        if (Math.abs(native.get!.call(scroller) - lastWritten) >= 1)
          movedAt = performance.now();
      },
      { capture: true, passive: true },
    );
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => native.get!.call(scroller),
      set: (value: number) => {
        const from = native.get!.call(scroller) as number;
        if (reading)
          writes.push({
            by: value - from,
            sinceMoved: performance.now() - movedAt,
            from,
          });
        native.set!.call(scroller, value);
        lastWritten = native.get!.call(scroller) as number;
      },
    });
    Object.assign(window, { __writes: writes });
  });

  /* the row under the reading line, and that same row by its key: the landing
     and the put-back are visually neutral, so the row moves only as far as
     the wheel carries the view. The wheel stays within a view, so the row is
     still in sight: rows the reader never saw between it and the view may
     still measure differently from their estimate */
  const rowAtLine = () =>
    panel.evaluate((node) => {
      const scroller = node.closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
      const top = scroller.getBoundingClientRect().top;
      const row = Array.from(
        scroller.querySelectorAll<HTMLElement>("[data-timeline-key]"),
      ).find((r) => r.getBoundingClientRect().bottom > top + 72)!;
      return {
        key: row.dataset.timelineKey!,
        offset: Math.round(row.getBoundingClientRect().top - top),
      };
    });
  const rowOffset = (key: string) =>
    panel.evaluate((node, key) => {
      const scroller = node.closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
      const top = scroller.getBoundingClientRect().top;
      const row = scroller.querySelector<HTMLElement>(`[data-timeline-key="${key}"]`)!;
      return Math.round(row.getBoundingClientRect().top - top);
    }, key);
  const rowCount = () =>
    panel.evaluate((node) =>
      Number(
        node.querySelector("[data-transcript-list]")?.getAttribute("data-rows") ?? 0,
      ),
    );
  const scrollTop = () =>
    panel.evaluate(
      (node) =>
        node.closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!.scrollTop,
    );
  const stillTop = async () => {
    let still = 0;
    let last = await scrollTop();
    const deadline = Date.now() + 5000;
    while (still < 500 && Date.now() < deadline) {
      await page.waitForTimeout(50);
      const next = await scrollTop();
      still = next === last ? still + 50 : 0;
      last = next;
    }
    return last;
  };

  await page.locator('[data-slot="scroll-area-viewport"][data-following]').hover();
  /* rows are read ahead once the reader is three views from the top of
     what is loaded: the wheel starts just short of that and crosses it */
  await panel.evaluate((node) => {
    const scroller = node.closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
    const list = scroller.querySelector<HTMLElement>("[data-transcript-list]")!;
    const listTop =
      list.getBoundingClientRect().top -
      scroller.getBoundingClientRect().top +
      scroller.scrollTop;
    scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -1, bubbles: true }));
    scroller.scrollTop = listTop + 3 * scroller.clientHeight + 200;
  });
  await stillTop();
  await panel.evaluate(() => {
    (
      window as unknown as {
        __writes: { by: number; sinceMoved: number; from: number }[];
      }
    ).__writes.length = 0;
  });
  const rowsBefore = await rowCount();
  const reader = await rowAtLine();
  await page.mouse.wheel(0, -600);
  await expect
    .poll(() =>
      panel.evaluate(
        () =>
          (
            window as unknown as {
              __writes: { by: number; sinceMoved: number; from: number }[];
            }
          ).__writes.filter((w) => w.from > 0 && Math.abs(w.by) > 450).length,
      ),
    )
    .toBeGreaterThan(0);
  await stillTop();
  const writes = await panel.evaluate(
    () =>
      (
        window as unknown as {
          __writes: { by: number; sinceMoved: number; from: number }[];
        }
      ).__writes,
  );
  expect(await rowCount(), JSON.stringify(writes)).toBeGreaterThan(rowsBefore);
  const pagesPutBack = writes.filter((w) => w.from > 0 && Math.abs(w.by) > 450);
  expect(pagesPutBack.length, JSON.stringify(writes)).toBeGreaterThan(0);
  if (testInfo.project.name.startsWith("webkit"))
    expect(
      pagesPutBack.filter((w) => w.sinceMoved < 140),
      JSON.stringify(writes),
    ).toEqual([]);
  const travel = (await rowOffset(reader.key)) - reader.offset;
  console.log(`wheel travel ${travel} px, writes ${JSON.stringify(writes)}`);
  expect(travel).toBeGreaterThan(540);
  expect(travel).toBeLessThan(660);
});

test("each wheel keeps its whole travel while frames come further apart than the rest", async ({
  page,
}, testInfo) => {
  test.skip(
    testInfo.project.name !== "webkit-desktop",
    "WebKit animates a wheel over frames and drops the rest of it on a write",
  );
  await page.setViewportSize({ width: 1500, height: 900 });
  await gotoHarness(page, "mobile-performance");
  await page.locator('[data-testid="session-session-large"]').click();
  const panel = page.getByTestId("transcript-panel");
  await panel.getByText("stream-start").last().waitFor();
  await page.evaluate(() => window.__GENTS_MOBILE_PERFORMANCE__!.holdOlderPages());
  const scroller = page.locator('[data-slot="scroll-area-viewport"][data-following]');
  await scroller.hover();
  await scrollAtRest(scroller);

  /* the row under the reading line, then that same row by its key: rows the
     wheel brings into view measure as they are drawn and the owner puts the
     reader's row back, so the row moves only as far as the wheels carry it */
  const reader = await panel.evaluate((node) => {
    const view = node.closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
    const top = view.getBoundingClientRect().top;
    const row = Array.from(
      view.querySelectorAll<HTMLElement>("[data-timeline-key]"),
    ).find((r) => r.getBoundingClientRect().bottom > top + 72)!;
    return {
      key: row.dataset.timelineKey!,
      offset: Math.round(row.getBoundingClientRect().top - top),
    };
  });

  /* a loaded page: each frame takes longer than the view's rest time, so a
     wheel's animated scroll is still under way when that time has passed */
  await page.evaluate(() => {
    const loaded = window as unknown as { __loaded: boolean };
    loaded.__loaded = true;
    const frame = () => {
      if (!loaded.__loaded) return;
      const until = performance.now() + 200;
      while (performance.now() < until);
      requestAnimationFrame(frame);
    };
    requestAnimationFrame(frame);
  });
  for (let i = 0; i < 6; i += 1) {
    await page.mouse.wheel(0, -120);
    await framesDrawn(page, 1);
  }
  await page.evaluate(() => {
    (window as unknown as { __loaded: boolean }).__loaded = false;
  });
  await scrollAtRest(scroller);

  const travel =
    (await panel.evaluate((node, key) => {
      const view = node.closest<HTMLElement>('[data-slot="scroll-area-viewport"]')!;
      const row = view.querySelector<HTMLElement>(`[data-timeline-key="${key}"]`)!;
      return Math.round(
        row.getBoundingClientRect().top - view.getBoundingClientRect().top,
      );
    }, reader.key)) - reader.offset;
  expect(travel).toBeGreaterThan(660);
  expect(travel).toBeLessThan(780);
});

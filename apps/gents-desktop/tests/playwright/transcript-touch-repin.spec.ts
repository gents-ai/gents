import { expect, gotoHarness, scrollAtRest, test } from "./desktopTest";

test("a fling back to the exact opening position follows the reply again @own-viewport", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoHarness(page, "mobile-performance");
  /* Keep all the rows measured. A new estimate for rows outside the
     window can shorten the whole list even as the reply grows. */
  await page.evaluate(() => window.__GENTS_MOBILE_PERFORMANCE__!.setHistorySize(10));
  await page.getByTestId("session-session-large").click();
  await page.getByTestId("transcript-panel").getByText("stream-start").last().waitFor();
  const viewport = page.locator('[data-slot="scroll-area-viewport"][data-following]');
  await expect(viewport).not.toHaveAttribute("data-landing", "");
  await scrollAtRest(viewport);

  const { foot, away, back } = await viewport.evaluate((scroller: HTMLElement) => {
    const touch = (type: string, y?: number) =>
      scroller.dispatchEvent(
        Object.assign(new Event(type), {
          touches: y === undefined ? [] : [{ clientY: y }],
        }),
      );
    const move = (top: number) => {
      scroller.scrollTop = top;
      scroller.dispatchEvent(new Event("scroll"));
      return { top: scroller.scrollTop, following: scroller.dataset.following };
    };
    const foot = scroller.scrollTop;
    touch("touchstart", 200);
    touch("touchmove", 300);
    const away = move(foot - 100);
    touch("touchmove", 180);
    touch("touchend");
    const back = move(foot);
    return { foot, away, back };
  });
  expect(away).toEqual({ top: foot - 100, following: "false" });
  expect(back).toEqual({ top: foot, following: "true" });

  await page.evaluate(() =>
    window.__GENTS_MOBILE_PERFORMANCE__!.streamText(
      "\n\nAnother paragraph of the reply.",
    ),
  );
  await viewport.getByText("Another paragraph of the reply.").waitFor();
  await expect(viewport).toHaveAttribute("data-following", "true");
  await expect.poll(() => viewport.evaluate((s) => s.scrollTop)).toBeGreaterThan(foot);
  await scrollAtRest(viewport);
  const gap = await viewport.evaluate(
    (s) => s.scrollHeight - s.clientHeight - s.scrollTop,
  );
  expect(Math.abs(gap)).toBeLessThanOrEqual(1);
});

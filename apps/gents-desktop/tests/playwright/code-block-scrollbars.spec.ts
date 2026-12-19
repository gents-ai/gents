import { expect, gotoHarness, test, type Page } from "./desktopTest";

/* Where the system draws classic scrollbars, a reply's code block gets the
   app's thin bar, and the bar's room is kept from the start: inside the
   transcript's grid rows WebKit otherwise sizes the block's parents without
   the bar, and the block paints over the line under it. The test browser
   draws overlay bars: the switch to classic ones (a mouse plugged in) is
   made by giving the app's own probe a bar that takes room, then focusing
   the window, which the app re-checks on. */
/* headless Chromium hides every scrollbar; the app draws in WebKit */
test.skip(
  ({ browserName }) => browserName !== "webkit",
  "scrollbars are drawn only in WebKit",
);

async function switchToClassicScrollbars(page: Page) {
  await page.addStyleTag({
    content: "[data-scrollbar-probe]::-webkit-scrollbar { width: 10px; height: 10px }",
  });
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(page.locator("html")).toHaveAttribute("data-scrollbars", "classic");
}

async function codeBlocks(page: Page) {
  await gotoHarness(page, "code-blocks");
  await page
    .getByTestId("sessions-screen")
    .getByRole("link", { name: /introduction-and-greetings/ })
    .click();
  const blocks = page.locator('[data-slot="assistant-message"] pre');
  await expect(blocks).toHaveCount(2);
  return blocks;
}

const layout = (blocks: ReturnType<Page["locator"]>) =>
  blocks.evaluateAll((pres: HTMLElement[]) =>
    pres.map((pre) => {
      const block = pre.parentElement!;
      const range = document.createRange();
      let next: Node | null = block;
      while (next && !next.nextSibling) next = next.parentNode;
      next = next && next.nextSibling;
      while (next && next.nodeType === Node.TEXT_NODE && !next.textContent?.trim())
        next = next.nextSibling;
      range.selectNodeContents(next!);
      const lineTop = Math.min(
        ...[...range.getClientRects()].filter((r) => r.height > 0).map((r) => r.top),
      );
      return {
        bar: pre.offsetHeight - pre.clientHeight,
        height: pre.getBoundingClientRect().height,
        blockBottom: block.getBoundingClientRect().bottom,
        preBottom: pre.getBoundingClientRect().bottom,
        lineTop,
      };
    }),
  );

test("a code block in a reply keeps clear of the line under it with classic scrollbars", async ({
  page,
}) => {
  const blocks = await codeBlocks(page);
  const overlayHeights = (await layout(blocks)).map((b) => b.height);
  await switchToClassicScrollbars(page);
  await expect
    .poll(async () => (await layout(blocks)).map((b) => b.bar))
    .toEqual([10, 10]);
  for (const [i, block] of (await layout(blocks)).entries()) {
    /* the bar takes its room out of the bottom padding: no taller */
    expect(block.height).toBeCloseTo(overlayHeights[i]!, 0);
    expect(block.blockBottom).toBeCloseTo(block.preBottom, 0);
    expect(block.lineTop).toBeGreaterThanOrEqual(block.preBottom);
  }
});

test("the kit's scroll areas keep their own bars with classic scrollbars", async ({
  page,
}) => {
  await codeBlocks(page);
  await switchToClassicScrollbars(page);
  const native = await page
    .locator('[data-slot="scroll-area-viewport"]')
    .evaluateAll((viewports: HTMLElement[]) =>
      viewports.map((v) =>
        Math.max(v.offsetWidth - v.clientWidth, v.offsetHeight - v.clientHeight),
      ),
    );
  expect(native.length).toBeGreaterThan(0);
  expect(native.every((px) => px === 0)).toBe(true);
});

test("overlay scrollbars are left to the system", async ({ page }) => {
  const blocks = await codeBlocks(page);
  await expect(page.locator("html")).toHaveAttribute("data-scrollbars", "overlay");
  expect((await layout(blocks)).map((b) => b.bar)).toEqual([0, 0]);
});

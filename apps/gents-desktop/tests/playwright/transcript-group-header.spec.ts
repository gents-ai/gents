import { expect, gotoHarness, scrollAtRest, test, type Page } from "./desktopTest";

type Locator = ReturnType<Page["locator"]>;

const STEPS = 24;
const HEADER_PX = 28;

/* where the group is drawn, from the foot of the transcript's top fade: the
   line its header sticks under. Null while the list does not draw its row */
const place = (page: Page) =>
  page.evaluate(() => {
    const root = document.querySelector<HTMLElement>('[data-anchor-key="batch-tools"]');
    if (!root) return null;
    const line = document
      .querySelector('[data-testid="transcript-top-fade"]')!
      .getBoundingClientRect().bottom;
    const from = (y: number) => Math.round(y - line);
    return {
      top: from(root.getBoundingClientRect().top),
      foot: from(root.getBoundingClientRect().bottom),
      header: from(root.querySelector("button")!.getBoundingClientRect().top),
      row: root.closest<HTMLElement>("[data-row-key]")!.getBoundingClientRect().height,
    };
  });

/* an open group of commands with a long reply under it, so the transcript
   has room to bring the group's top above the view */
async function openGroupAboveLongReply(page: Page, outputLines = 0) {
  await page.setViewportSize({ width: 1280, height: 900 });
  await gotoHarness(page, "mobile-performance");
  await page.locator('[data-testid="session-session-large"]').click();
  const panel = page.getByTestId("transcript-panel");
  await panel.getByText("stream-start", { exact: false }).last().waitFor();
  await page.evaluate(
    ([steps, lines]) => window.__GENTS_MOBILE_PERFORMANCE__!.toolBatch(steps, 0, lines),
    [STEPS, outputLines] as const,
  );
  const group = panel.getByRole("button", { name: new RegExp(`${STEPS} commands`) });
  await group.scrollIntoViewIfNeeded();
  if ((await group.getAttribute("aria-expanded")) !== "true") await group.click();
  await expect(group).toHaveAttribute("aria-expanded", "true");
  await page.evaluate(() =>
    window.__GENTS_MOBILE_PERFORMANCE__!.streamText(
      Array.from(
        { length: 40 },
        (_, n) =>
          `\n\nParagraph ${n} of the reply under the group, long enough to wrap onto a second line of the column.`,
      ).join(""),
    ),
  );
  await expect(panel.getByText("Paragraph 39 of the reply")).toBeVisible({
    timeout: 20_000,
  });
  const scroller = panel.locator(
    "xpath=ancestor::*[@data-slot='scroll-area-viewport'][1]",
  );
  return { group, scroller };
}

/* wheels the transcript, from its gutter so no box inside takes the wheel,
   until the group's top is `top` px from the line */
async function bringGroupTo(page: Page, scroller: Locator, top: number) {
  const view = (await scroller.boundingBox())!;
  await page.mouse.move(view.x + 4, view.y + view.height / 2);
  for (let wheels = 0; wheels < 40; wheels += 1) {
    const at = await place(page);
    if (at && Math.abs(at.top - top) <= 40) return;
    await page.mouse.wheel(0, at ? at.top - top : -400);
    await scrollAtRest(scroller);
  }
}

test("an open group's header stays under the top of the view while its steps pass @own-viewport", async ({
  page,
}) => {
  const { scroller } = await openGroupAboveLongReply(page);

  await bringGroupTo(page, scroller, 200);
  const below = (await place(page))!;
  expect(below.header).toBe(below.top);

  await bringGroupTo(page, scroller, -150);
  const stuck = (await place(page))!;
  expect(stuck.top).toBeLessThan(-100);
  expect(stuck.foot).toBeGreaterThan(HEADER_PX);
  expect(Math.abs(stuck.header)).toBeLessThanOrEqual(1);
  expect(stuck.row).toBe(below.row);

  /* the fade's band above the stuck header shows no step passing */
  const coversBand = await page.evaluate(() => {
    const header = document.querySelector<HTMLElement>(
      '[data-anchor-key="batch-tools"] button',
    )!;
    const box = header.getBoundingClientRect();
    return header.contains(document.elementFromPoint(box.left + 40, box.top - 12));
  });
  expect(coversBand).toBe(true);
});

test("folding a group from its stuck header leaves the header where it was pressed @own-viewport", async ({
  page,
}) => {
  const { group, scroller } = await openGroupAboveLongReply(page);
  await bringGroupTo(page, scroller, -150);
  expect((await place(page))!.top).toBeLessThan(-100);

  await group.click();
  await expect(group).toHaveAttribute("aria-expanded", "false");
  await expect
    .poll(async () => {
      const folded = (await place(page))!;
      return Math.max(Math.abs(folded.header), Math.abs(folded.top));
    })
    .toBeLessThanOrEqual(1);
});

test("a control inside an open step passes under the stuck header, not over it @own-viewport", async ({
  page,
}) => {
  const { group, scroller } = await openGroupAboveLongReply(page, 40);
  /* the first step's output, with its copy button at its top right corner */
  await page.getByRole("button", { name: "Show detail" }).first().click();
  const copy = page
    .locator('[data-find-part="step:batch-exec-0"]')
    .getByRole("button", { name: "Copy" });
  await expect(copy).toBeAttached();

  /* how far below the header's middle the button's is */
  const apart = async () => {
    const [header, button] = [
      (await group.boundingBox())!,
      (await copy.boundingBox())!,
    ];
    return button.y + button.height / 2 - (header.y + header.height / 2);
  };
  const view = (await scroller.boundingBox())!;
  await page.mouse.move(view.x + 4, view.y + view.height / 2);
  for (let wheels = 0; wheels < 40 && Math.abs(await apart()) > 6; wheels += 1) {
    await page.mouse.wheel(0, await apart());
    await scrollAtRest(scroller);
  }
  expect(Math.abs(await apart())).toBeLessThanOrEqual(6);
  expect((await place(page))!.top).toBeLessThan(-HEADER_PX);

  /* where the two overlap, the header is what is drawn and pressed */
  const button = (await copy.boundingBox())!;
  const header = (await group.boundingBox())!;
  const onTop = await group.evaluate(
    (el, [x, y]) => el.contains(document.elementFromPoint(x, y)),
    [button.x + button.width / 2, header.y + header.height / 2] as const,
  );
  expect(onTop).toBe(true);
});

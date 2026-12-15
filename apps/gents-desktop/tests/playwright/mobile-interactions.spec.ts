import type { Locator, Page } from "@playwright/test";
import {
  expect,
  expectAppShellAtViewport,
  expectNoPageHorizontalOverflow,
  gotoHarness,
  openChat,
  OWN_VIEWPORT,
  test,
} from "./desktopTest";

async function keyboard(page: Page, height = 300, top = 50) {
  await page.evaluate(
    ({ height, top }) => {
      Object.defineProperties(window.visualViewport, {
        height: { configurable: true, value: height },
        offsetTop: { configurable: true, value: top },
      });
      window.visualViewport!.dispatchEvent(new Event("resize"));
    },
    { height, top },
  );
}

async function swipe(target: Locator) {
  await target.evaluate((el) => {
    const at = (x: number) => ({ clientX: x, clientY: 200 });
    el.dispatchEvent(
      Object.assign(new Event("touchstart", { bubbles: true }), {
        touches: [at(10)],
      }),
    );
    el.dispatchEvent(
      Object.assign(new Event("touchend", { bubbles: true }), {
        changedTouches: [at(140)],
      }),
    );
  });
}

test.beforeEach(async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/tests/ui-harness/mobile.html");
});

test("editor sheets fit above the keyboard @own-viewport", async ({ page }) => {
  await page.getByRole("button", { name: "Open editor", exact: true }).click();
  await keyboard(page);
  const sheet = page.getByRole("dialog", { name: "Mobile editor" });
  await expect
    .poll(() => sheet.evaluate((el) => Math.round(el.getBoundingClientRect().top)))
    .toBe(50);
  await expect
    .poll(() => sheet.evaluate((el) => Math.round(el.getBoundingClientRect().bottom)))
    .toBe(350);
  await keyboard(page, 844, 0);
  await expect
    .poll(() => sheet.evaluate((el) => Math.round(el.getBoundingClientRect().bottom)))
    .toBe(844);
});

test("dialogs fit inside the visible viewport @own-viewport", async ({ page }) => {
  await page.getByRole("button", { name: "Open dialog", exact: true }).click();
  await keyboard(page);
  const dialog = page.getByRole("dialog", { name: "Mobile dialog" });
  await expect
    .poll(() => dialog.evaluate((el) => el.getBoundingClientRect().bottom))
    .toBeLessThanOrEqual(350);
  await expect
    .poll(() => dialog.evaluate((el) => el.getBoundingClientRect().top))
    .toBeGreaterThanOrEqual(50);
  const save = page.getByRole("button", { name: "Save dialog" });
  /* the person's own scroll takes over from revealing the focused field;
     a script scroll does not, and the keyboard's settled reveal scrolls the
     field back over it */
  await dialog.hover();
  await page.mouse.wheel(0, 600);
  await expect
    .poll(() => save.evaluate((el) => el.getBoundingClientRect().bottom))
    .toBeLessThanOrEqual(350);
  await expect(save).toBeInViewport();
});

test("focusing a field reveals it in the editor's real scroll container @own-viewport", async ({
  page,
}) => {
  await page.getByRole("button", { name: "Open editor", exact: true }).click();
  await keyboard(page);
  const field = page.getByRole("textbox", { name: "Last field" });
  await field.evaluate((el) => {
    el.closest(".overflow-y-auto")!.scrollTop = 0;
    el.focus({ preventScroll: true });
  });
  await expect
    .poll(() => field.evaluate((el) => el.getBoundingClientRect().bottom))
    .toBeLessThanOrEqual(334);
});

test("an edge swipe inside a dialog does not navigate the underlying page @own-viewport", async ({
  page,
}) => {
  await page.getByRole("button", { name: "Open editor", exact: true }).click();
  await swipe(page.getByRole("dialog", { name: "Mobile editor" }));
  await expect(page.getByTestId("back-count")).toHaveText("0");
  await page.getByRole("button", { name: "Close", exact: true }).click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await swipe(page.getByTestId("page-swipe"));
  await expect(page.getByTestId("back-count")).toHaveText("1");
});

test("horizontal scrolling and text selection do not navigate back @own-viewport", async ({
  page,
}) => {
  const horizontal = page.getByTestId("horizontal");
  await horizontal.evaluate((el) => {
    el.scrollLeft = 100;
  });
  await swipe(horizontal);
  await swipe(page.getByRole("textbox", { name: "Draft", exact: true }));
  await swipe(page.getByRole("textbox", { name: "Rich draft" }));
  await expect(page.getByTestId("back-count")).toHaveText("0");
  await horizontal.evaluate((el) => {
    el.scrollLeft = 0;
  });
  await swipe(horizontal);
  await expect(page.getByTestId("back-count")).toHaveText("1");
  await swipe(page.getByTestId("page-swipe"));
  await expect(page.getByTestId("back-count")).toHaveText("2");
});

test("bottom sheets stay above the keyboard @own-viewport", async ({ page }) => {
  await page.getByRole("button", { name: "Open bottom sheet", exact: true }).click();
  await keyboard(page);
  const sheet = page.getByRole("dialog", { name: "Bottom sheet" });
  await expect
    .poll(() => sheet.evaluate((el) => Math.round(el.getBoundingClientRect().bottom)))
    .toBe(350);
});

test("search stays reachable with the keyboard open @own-viewport", async ({
  page,
}) => {
  await gotoHarness(page);
  await page.getByRole("button", { name: "Menu", exact: true }).click();
  await page.getByRole("button", { name: "Search", exact: true }).click();
  const search = page.getByTestId("search-palette");
  await expect(search).toBeVisible();
  await expect
    .poll(() => search.evaluate((el) => el.getBoundingClientRect().top))
    .toBeCloseTo(844 * 0.12, 0);
  await keyboard(page);
  await expect
    .poll(() => search.evaluate((el) => el.getBoundingClientRect().top))
    .toBeCloseTo(86, 0);
  await expect
    .poll(() => search.evaluate((el) => el.getBoundingClientRect().top))
    .toBeGreaterThanOrEqual(50);
  await expect
    .poll(() => search.evaluate((el) => el.getBoundingClientRect().bottom))
    .toBeLessThanOrEqual(350);
});

test("reading away from a focused field survives viewport scroll notifications @own-viewport", async ({
  page,
}) => {
  await page.getByRole("button", { name: "Open editor", exact: true }).click();
  await keyboard(page);
  const field = page.getByRole("textbox", { name: "Last field" });
  await field.focus();
  await expect
    .poll(() => field.evaluate((el) => el.getBoundingClientRect().bottom))
    .toBeLessThanOrEqual(334);
  await field.evaluate((el) => {
    el.dispatchEvent(new Event("touchmove", { bubbles: true }));
    el.closest(".overflow-y-auto")!.scrollTop = 0;
    window.visualViewport!.dispatchEvent(new Event("scroll"));
  });
  await page.waitForTimeout(400);
  expect(await field.evaluate((el) => el.closest(".overflow-y-auto")!.scrollTop)).toBe(
    0,
  );
});

test("the app frame and portals share the panned visual viewport @own-viewport", async ({
  page,
}) => {
  await keyboard(page, 300, 50);
  const frame = page.locator(".viewport-frame");
  await expect
    .poll(() => frame.evaluate((el) => Math.round(el.getBoundingClientRect().top)))
    .toBe(50);
  await expect
    .poll(() => frame.evaluate((el) => Math.round(el.getBoundingClientRect().bottom)))
    .toBe(350);
  await page.evaluate(() => {
    Object.defineProperties(window.visualViewport, {
      width: { configurable: true, value: 360 },
      offsetLeft: { configurable: true, value: 15 },
    });
    window.visualViewport!.dispatchEvent(new Event("resize"));
  });
  await expect
    .poll(() => frame.evaluate((el) => Math.round(el.getBoundingClientRect().left)))
    .toBe(15);
  await expect
    .poll(() => frame.evaluate((el) => Math.round(el.getBoundingClientRect().right)))
    .toBe(375);
  await page.getByRole("button", { name: "Open dialog", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Mobile dialog" });
  await expect
    .poll(() => dialog.evaluate((el) => el.getBoundingClientRect().left))
    .toBeGreaterThanOrEqual(15);
  await expect
    .poll(() => dialog.evaluate((el) => el.getBoundingClientRect().right))
    .toBeLessThanOrEqual(375);
  await keyboard(page, 844, 0);
  await expect
    .poll(() => frame.evaluate((el) => Math.round(el.getBoundingClientRect().bottom)))
    .toBe(844);
});

test.describe("touch targets", { tag: OWN_VIEWPORT }, () => {
  test.use({ hasTouch: true, isMobile: true });
  test("compact controls have room for an imprecise finger", async ({ page }) => {
    await page.getByRole("button", { name: "Open editor", exact: true }).tap();
    const close = page.getByRole("button", { name: "Close", exact: true });
    const box = await close.boundingBox();
    expect(box!.width).toBeGreaterThanOrEqual(44);
    expect(box!.height).toBeGreaterThanOrEqual(44);
    await page.touchscreen.tap(box!.x + 3, box!.y + 3);
    await expect(page.getByRole("dialog")).toHaveCount(0);
  });
});

test("dragging off a button cancels its press without moving the hit box @own-viewport", async ({
  page,
}) => {
  const target = page.getByRole("button", { name: "Press target", exact: true });
  const box = (await target.boundingBox())!;
  await page.mouse.move(box.x + box.width / 2, box.y + 1);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width + 50, box.y + box.height + 50);
  await page.mouse.up();
  await expect(page.getByTestId("press-count")).toHaveText("0");
  await page.mouse.click(box.x + box.width / 2, box.y + 1);
  await expect(page.getByTestId("press-count")).toHaveText("1");
});

test("the chat composer stays in the visible frame across keyboard resizing @own-viewport", async ({
  page,
}) => {
  await gotoHarness(page);
  await openChat(page);
  await keyboard(page, 400, 50);
  const composer = page.getByTestId("composer");
  await expect
    .poll(() => composer.evaluate((el) => el.getBoundingClientRect().bottom))
    .toBeLessThanOrEqual(450);
  await expect
    .poll(() => composer.evaluate((el) => el.getBoundingClientRect().top))
    .toBeGreaterThanOrEqual(50);
  await keyboard(page, 844, 0);
  await expect
    .poll(() =>
      page
        .getByTestId("app-shell")
        .evaluate((el) => Math.round(el.getBoundingClientRect().bottom)),
    )
    .toBe(844);
});

test("a phone keeps the chip's effort whole and shortens long names, keeping send @own-viewport", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/tests/ui-harness/harness.html?scenario=default&longNames");
  await openChat(page);
  const box = page.getByTestId("composer");
  const chip = box.getByTestId("composer-model");
  const send = box.getByRole("button", { name: "Send" });
  const agent = box.getByRole("button", { name: "Agent" });
  await expect(agent).toBeVisible();
  await expectWhole(chip.getByText("Extra high"));
  await expect(box.getByRole("button", { name: "Add to message" })).toBeVisible();
  await expectRowFits(send);
  /* the names give way with an ellipsis rather than pushing anything out */
  for (const name of [
    chip.getByText("Large Context Research Preview"),
    agent.getByText("Research assistant"),
  ]) {
    await expect
      .poll(() => name.evaluate((el) => el.scrollWidth > el.clientWidth))
      .toBe(true);
  }
  await expectNoPageHorizontalOverflow(page);

  /* the open session's row, where only + and the chip share it with send */
  await page.getByRole("textbox", { name: "Message" }).fill("Hello");
  await send.click();
  await expect(agent).toHaveCount(0);
  await expectWhole(chip.getByText("Extra high"));
  await expectRowFits(box.getByRole("button", { name: /^(Send|Queue|Steer)/ }));
  await expectNoPageHorizontalOverflow(page);
});

test("a raw model id is cut short in the chip and held to two lines in its popover @own-viewport", async ({
  page,
}) => {
  const id =
    "accounts/acme-cloud/models/open-v3p1-405b-instruct-long-context-preview-2026-12";
  await page.setViewportSize({ width: 1024, height: 768 });
  await page.goto("/tests/ui-harness/harness.html?scenario=default&longNames=id");
  await openChat(page);
  const box = page.getByTestId("composer");
  const chip = box.getByTestId("composer-model");
  const name = chip.getByText(id);
  await expect(name).toHaveAttribute("title", id);
  await expect
    .poll(() =>
      name.evaluate((el) => ({
        cut: el.scrollWidth > el.clientWidth,
        capped: el.getBoundingClientRect().width <= 240,
      })),
    )
    .toEqual({ cut: true, capped: true });

  await chip.click();
  const popover = page.getByRole("dialog", { name: "Model and effort" });
  const full = popover.getByTestId("composer-model-name");
  await expect(full).toHaveAttribute("title", id);
  const configure = popover.getByRole("link", { name: "Configure" });
  await expect(configure).toBeVisible();
  /* measured until the popover's opening zoom has settled */
  const layout = () =>
    popover.evaluate((panel) => {
      const shown = panel.querySelector('[data-testid="composer-model-name"]')!;
      const link = panel.querySelector("a")!.getBoundingClientRect();
      const text = shown.getBoundingClientRect();
      const line = parseFloat(getComputedStyle(shown).lineHeight);
      const edge = panel.getBoundingClientRect();
      return {
        lines: Math.round(text.height / line),
        clamped: shown.scrollHeight > shown.clientHeight,
        narrow: edge.width <= 320,
        linkInside: link.right <= edge.right && link.left >= text.right,
        linkOnFirstLine: Math.abs(link.top - text.top) < line / 2,
      };
    });
  await expect.poll(layout).toEqual({
    lines: 2,
    clamped: true,
    narrow: true,
    linkInside: true,
    linkOnFirstLine: true,
  });
  await page.keyboard.press("Escape");

  await page.setViewportSize({ width: 320, height: 640 });
  await expectAppShellAtViewport(page, { width: 320, height: 640 });
  await expectRowFits(box.getByRole("button", { name: "Send" }));
  await expectNoPageHorizontalOverflow(page);
});

test("a page's column keeps 16px at its sides on a phone and 24px from 640px @own-viewport", async ({
  page,
}) => {
  await gotoHarness(page);
  await openChat(page);
  await page.getByRole("textbox", { name: "Message" }).click();
  await page.keyboard.type("hello");
  await page.keyboard.press("Enter");
  const column = page.locator("[data-transcript-content]");
  await expect(column).toBeVisible();
  const gutter = () =>
    column.evaluate((el) => {
      const style = getComputedStyle(el);
      return `${style.paddingLeft} ${style.paddingRight}`;
    });
  await expect.poll(gutter).toBe("16px 16px");
  /* the narrowest desktop window */
  await page.setViewportSize({ width: 640, height: 844 });
  await expect.poll(gutter).toBe("24px 24px");
  await page.setViewportSize({ width: 1280, height: 844 });
  await expect.poll(gutter).toBe("24px 24px");
});

/* send keeps its size inside the composer, and the action row doesn't
   overflow */
async function expectRowFits(send: Locator) {
  await expect(send).toBeVisible();
  await expect
    .poll(() =>
      send.evaluate((button) => {
        const composer = button
          .closest('[data-slot="composer"]')!
          .getBoundingClientRect();
        const sent = button.getBoundingClientRect();
        const row = button.parentElement!;
        return {
          inside: sent.left >= composer.left && sent.right <= composer.right,
          sendWidth: Math.round(sent.width),
          rowOverflow: row.scrollWidth - row.clientWidth,
        };
      }),
    )
    .toEqual({ inside: true, sendWidth: 28, rowOverflow: 0 });
}

/* shown in full, not cut short */
async function expectWhole(text: Locator) {
  await expect(text).toBeVisible();
  await expect
    .poll(() => text.evaluate((el) => el.scrollWidth <= el.clientWidth))
    .toBe(true);
}

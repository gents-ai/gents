import {
  expect,
  goBack,
  gotoHarness,
  OWN_VIEWPORT,
  test,
  type Page,
} from "./desktopTest";

async function openMailbox(page: Page) {
  const link = page.getByRole("link", { name: /^Mailbox(?:\s+\d+)?$/ });
  if (!(await link.first().isVisible()))
    await page.getByRole("button", { name: "Menu", exact: true }).click();
  await link.last().click();
  await expect(page.getByTestId("mailbox-screen")).toBeVisible();
}

const rowButton = (page: Page, title: string) =>
  page
    .getByTestId("mailbox-item")
    .filter({ hasText: title })
    .getByRole("button")
    .first();

test("works through the mailbox in its dialog, and keeps the place across a session", async ({
  page,
}) => {
  await gotoHarness(page, "mailbox-many");
  await openMailbox(page);
  const dialog = page.getByTestId("mailbox-dialog");
  /* the harness files one more item 2.5s after start; open the stack once it
     has landed, so the count does not depend on how fast the page got here */
  await expect(
    page.getByTestId("mailbox-item").filter({ hasText: "Deploy to staging finished" }),
  ).toBeVisible();

  await rowButton(page, "Choose a workspace").click();
  await expect(dialog).toContainText("1 of 5");
  await page.keyboard.press("ArrowRight");
  await expect(dialog).toContainText("Nightly build failed");

  await dialog.getByTestId("mailbox-selection-open").click();
  await expect(page.getByTestId("session-screen")).toBeVisible();
  await expect(dialog).toHaveCount(0);
  await goBack(page);
  await expect(page.getByTestId("mailbox-screen")).toBeVisible();
  await expect(dialog).toContainText("Nightly build failed");

  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
});

test("shows a question stored in the mailbox as an item to dismiss, and moves on with the arrow keys", async ({
  page,
}) => {
  await gotoHarness(page, "mailbox-many");
  await openMailbox(page);
  const dialog = page.getByTestId("mailbox-dialog");
  await rowButton(page, "Choose a workspace").click();
  await expect(dialog).toContainText("Choose a workspace");
  await expect(dialog.getByTestId("question-panel")).toHaveCount(0);
  await expect(dialog.getByTestId("mailbox-selection-open")).toHaveCount(0);
  await expect(
    dialog.getByRole("button", { name: "Dismiss", exact: true }),
  ).toBeVisible();
  await page.keyboard.press("ArrowRight");
  await expect(dialog).toContainText("Nightly build failed");
  await page.keyboard.press("ArrowRight");
  await expect(dialog).toContainText("Disk is nearly full");
});

test("moves through the stack without capturing the session's question card beneath it", async ({
  page,
}) => {
  await gotoHarness(page, "mailbox-many");
  const started = Date.now();
  await page.getByTestId("session-session-intro").click();
  const session = page.getByTestId("session-screen");
  await expect(session.getByTestId("question-panel")).toBeVisible();
  /* the elements each transition of the stack captures, before and after */
  await page.evaluate(() => {
    const start = document.startViewTransition?.bind(document);
    if (!start) return;
    const named = () =>
      [...document.querySelectorAll<HTMLElement>("body *")]
        .filter((el) => getComputedStyle(el).viewTransitionName !== "none")
        .map((el) =>
          el.closest('[data-testid="mailbox-dialog"]') ? "dialog" : "page",
        );
    const seen: string[][] = [];
    Object.assign(window, { captured: seen });
    document.startViewTransition = (update) => {
      seen.push(named());
      return start(() => {
        (update as () => void)();
        seen.push(named());
      });
    };
  });
  /* away from the Mailbox the stack holds every item, including the one the
     harness files 2.5s after start; wait it out so the count is settled */
  await page.waitForTimeout(Math.max(0, 3_000 - (Date.now() - started)));
  const dialog = page.getByTestId("mailbox-dialog");
  await page.keyboard.press("ControlOrMeta+Shift+KeyM");
  await expect(dialog).toContainText("1 of 5");
  await page.keyboard.press("ArrowRight");
  await expect(dialog).toContainText("2 of 5");
  const captured = await page.evaluate(
    () => (window as unknown as { captured: string[][] }).captured,
  );
  test.skip(captured.length === 0, "no view transitions in this browser");
  expect(captured.flat()).toContain("dialog");
  expect(captured.flat()).not.toContain("page");
});

test("opens the mailbox's dialog over another page with its shortcut", async ({
  page,
}) => {
  await gotoHarness(page, "mailbox-many");
  await expect(page.getByTestId("sessions-screen")).toBeVisible();
  const dialog = page.getByTestId("mailbox-dialog");
  await page.keyboard.press("ControlOrMeta+Shift+KeyM");
  await expect(dialog).toContainText("Choose a workspace");
  await expect(page.getByTestId("sessions-screen")).toBeVisible();
  await page.keyboard.press("ControlOrMeta+Shift+KeyM");
  await expect(dialog).toHaveCount(0);
});

test.describe("mobile mailbox", { tag: OWN_VIEWPORT }, () => {
  test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });

  async function keyboard(page: Page) {
    await page.evaluate(() => {
      Object.defineProperties(window.visualViewport, {
        height: { configurable: true, value: 300 },
        offsetTop: { configurable: true, value: 50 },
      });
      window.visualViewport!.dispatchEvent(new Event("resize"));
    });
  }

  async function visibleAboveKeyboard(locator: import("@playwright/test").Locator) {
    await expect
      .poll(() => locator.evaluate((el) => el.getBoundingClientRect().top))
      .toBeGreaterThanOrEqual(50);
    await expect
      .poll(() => locator.evaluate((el) => el.getBoundingClientRect().bottom))
      .toBeLessThanOrEqual(350);
  }

  test("every mailbox tab is reachable without overflowing the page", async ({
    page,
  }) => {
    await gotoHarness(page, "mailbox-many");
    await openMailbox(page);
    const strip = page.getByTestId("mailbox-tabs-scroll");
    expect(await strip.evaluate((el) => el.scrollWidth)).toBeGreaterThan(
      await strip.evaluate((el) => el.clientWidth),
    );
    await strip.evaluate((el) => {
      el.scrollLeft = el.scrollWidth;
    });
    const done = page.getByRole("tab", { name: /^Done/ });
    await expect(done).toBeInViewport();
    await done.tap();
    await expect(done).toHaveAttribute("aria-selected", "true");
    const pageWidth = await page.evaluate(() => document.documentElement.scrollWidth);
    expect(pageWidth).toBeLessThanOrEqual(390);
  });

  test("a long question scrolls inside its panel, which stays on screen in its session", async ({
    page,
  }) => {
    await gotoHarness(page, "mailbox-many");
    await page.getByTestId("session-session-intro").tap();
    const panel = page.getByTestId("session-screen").getByTestId("question-panel");
    await expect(panel).toBeVisible();
    /* the oldest question shows first: the MCP task's input request */
    await expect(panel).toContainText("github/create_issue: input required");
    const body = panel.locator(":scope > div.min-h-0");
    expect(await body.evaluate((el) => el.scrollHeight)).toBeGreaterThan(
      await body.evaluate((el) => el.clientHeight),
    );
    const box = await panel.boundingBox();
    expect(box!.y).toBeGreaterThanOrEqual(0);
    expect(box!.y + box!.height).toBeLessThanOrEqual(844);
    await expect(panel.getByRole("textbox", { name: "Your answer" })).toBeInViewport();
    await body.evaluate((el) => {
      el.scrollTop = el.scrollHeight;
    });
    await expect(panel.getByText(/not to github\./)).toBeInViewport();
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth),
    ).toBeLessThanOrEqual(390);
  });

  test("a detail card can close without dismissing its item with the keyboard open", async ({
    page,
  }) => {
    await gotoHarness(page, "mailbox-overflow");
    await openMailbox(page);
    await page.getByTestId("mailbox-item").getByRole("button").first().tap();
    await keyboard(page);
    const dialog = page.getByTestId("mailbox-dialog");
    const close = dialog.getByRole("button", { name: "Close mailbox" });
    await visibleAboveKeyboard(close);
    await visibleAboveKeyboard(
      dialog.getByRole("button", { name: "Dismiss", exact: true }),
    );
    await close.tap();
    await expect(dialog).toHaveCount(0);
    await expect(page.getByTestId("mailbox-item")).toHaveCount(1);
  });

  test("an inner control's consumed arrow does not advance the mailbox", async ({
    page,
  }) => {
    await gotoHarness(page, "mailbox-many");
    await openMailbox(page);
    await rowButton(page, "Choose a workspace").tap();
    const dialog = page.getByTestId("mailbox-dialog");
    await dialog
      .getByRole("button", { name: "Dismiss", exact: true })
      .evaluate((el) => {
        el.addEventListener("keydown", (e) => e.preventDefault(), { once: true });
        el.dispatchEvent(
          new KeyboardEvent("keydown", {
            key: "ArrowRight",
            bubbles: true,
            cancelable: true,
          }),
        );
      });
    await expect(dialog).toContainText("Choose a workspace");
    await expect(dialog).not.toContainText("Nightly build failed");
  });
});

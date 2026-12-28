import {
  composer,
  expect,
  gotoHarness,
  openChat,
  seedLocalStorage,
  test,
} from "./desktopTest";

test("Enter starts a line once ⌘Enter is chosen to send", async ({ page }) => {
  await seedLocalStorage(page, {
    "gents-preferences": JSON.stringify({
      state: { sendKey: "mod", spelling: false },
      version: 1,
    }),
  });
  await gotoHarness(page);
  await openChat(page);
  const field = composer(page);
  await expect(field).toHaveAttribute("spellcheck", "false");
  await field.click();
  await page.keyboard.type("one");
  await page.keyboard.press("Enter");
  await page.keyboard.type("two");
  await expect(field).toContainText(/one\s*two/);
  await expect(field.locator("br")).toHaveCount(1);
  await page.keyboard.press("ControlOrMeta+Enter");
  await expect(field).toHaveText("");
});

test("chat width and code wrapping take the session's own column", async ({
  page,
}, info) => {
  test.skip(info.project.name !== "chromium-desktop", "a wide window");
  await page.setViewportSize({ width: 1900, height: 900 });
  await gotoHarness(page, "mobile-performance");
  await page.locator('[data-testid="session-session-large"]').click();
  const column = page.locator("[data-chat-column]");
  const width = async (chosen: string | null) => {
    await page.evaluate((w) => {
      if (w) document.documentElement.dataset.chatWidth = w;
      else delete document.documentElement.dataset.chatWidth;
    }, chosen);
    return (await column.boundingBox())!.width;
  };
  const standard = await width(null);
  expect(await width("narrow")).toBeLessThan(standard);
  expect(await width("wide")).toBeGreaterThan(standard);
});

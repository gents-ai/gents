import {
  composer,
  expect,
  goBack,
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

test("chat width and code wrapping, once chosen, change the session's column", async ({
  page,
}, info) => {
  test.skip(info.project.name !== "chromium-desktop", "a wide window");
  await page.setViewportSize({ width: 1900, height: 900 });
  await gotoHarness(page, "mobile-performance");
  const session = page.locator('[data-testid="session-session-large"]');
  const column = page.locator("[data-chat-column]");
  const line = page.locator(".prose-app pre code").last();
  /* one long line, as a reply's code block */
  await session.click();
  await page.evaluate(
    (text) => {
      window.__GENTS_MOBILE_PERFORMANCE__!.streamText(text);
    },
    `\n\n\`\`\`\n${"word ".repeat(120)}\n\`\`\`\n`,
  );
  await expect(line).toBeVisible();
  const standard = (await column.boundingBox())!.width;
  const oneLine = (await line.boundingBox())!.height;

  await page.getByRole("link", { name: "Settings" }).first().click();
  /* the side panel shows while the pointer is over the rail */
  await page.mouse.move(900, 600);
  await page.getByRole("link", { name: "Appearance" }).click();
  await page.getByRole("combobox", { name: "Chat width" }).click();
  await page.getByRole("option", { name: "Wide" }).click();
  await page.getByRole("switch", { name: "Wrap code blocks" }).click();
  await goBack(page);
  await goBack(page);
  await expect(line).toBeVisible();
  expect((await column.boundingBox())!.width).toBeGreaterThan(standard);
  expect((await line.boundingBox())!.height).toBeGreaterThan(oneLine * 2);
});

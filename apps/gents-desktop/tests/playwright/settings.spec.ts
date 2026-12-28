import { expect, gotoHarness, OWN_VIEWPORT, test } from "./desktopTest";

test.describe("the app's settings screen", { tag: OWN_VIEWPORT }, () => {
  test("opens from the rail on its general section and applies a theme change from Appearance", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1280, height: 900 });
    await gotoHarness(page);
    /* the rail's link and the nav panel's: both lead there, both mark it */
    const links = page.getByRole("link", { name: "Settings" });
    await links.first().click();
    const screen = page.getByTestId("settings-screen");
    await expect(screen).toHaveAttribute("data-section", "general");
    await expect(links.first()).toHaveAttribute("aria-current", "page");
    await expect(links.last()).toHaveAttribute("aria-current", "page");
    /* the side panel shows while the pointer is over the rail */
    await page.mouse.move(900, 600);
    await page.getByRole("link", { name: "Appearance" }).click();
    await expect(screen).toHaveAttribute("data-section", "appearance");
    const theme = page.getByRole("group", { name: "Theme" });
    await theme.getByRole("button", { name: "Dark" }).click();
    await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
    await theme.getByRole("button", { name: "Light" }).click();
    await expect(page.locator("html")).not.toHaveAttribute("data-theme", "dark");
  });

  test("moves between sections by the sidebar when wide and the select when narrow", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1280, height: 900 });
    await gotoHarness(page);
    await page.getByRole("link", { name: "Settings" }).first().click();
    /* the side panel shows while the pointer is over the rail */
    await page.mouse.move(900, 600);
    await page.getByRole("link", { name: "Developer" }).click();
    await expect(page.getByTestId("settings-screen")).toHaveAttribute(
      "data-section",
      "developer",
    );
    await page.setViewportSize({ width: 820, height: 900 });
    const section = page.getByRole("combobox", { name: "Section" });
    await expect(section).toBeVisible();
    await section.click();
    await page.getByRole("option", { name: "Appearance" }).click();
    await expect(page.getByTestId("settings-screen")).toHaveAttribute(
      "data-section",
      "appearance",
    );
    await expect(page.getByRole("group", { name: "Theme" })).toBeVisible();
  });
});

test("an agent's access sentence opens the setting each part describes", async ({
  page,
}) => {
  await gotoHarness(page, "mobile-performance");
  await page.getByRole("link", { name: "Active node" }).click();
  await page
    .getByRole("link", { name: /^Agents/ })
    .first()
    .click();
  await page.getByText("Default", { exact: true }).first().click();
  await page
    .getByTestId("agent-summary")
    .getByRole("button", { name: /commands$/ })
    .click();
  const sheet = page.getByRole("dialog");
  await expect(sheet).toBeVisible();
  await expect(sheet.locator(":focus")).toBeInViewport();
  await expect(sheet.locator(":focus")).toHaveAttribute("id", /-bash$/);
});

test("an agent's Edit opens its name and tags at the first field, and a header tag opens them at Tags @own-viewport", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1400, height: 900 });
  await gotoHarness(page, "mobile-performance");
  await page.getByRole("link", { name: "Active node" }).click();
  await page
    .getByRole("link", { name: /^Agents/ })
    .first()
    .click();
  await page.getByText("Default", { exact: true }).first().click();
  /* Edit opens the fields with focus at the first */
  await page.getByRole("button", { name: "Edit" }).click();
  await expect(page.getByRole("textbox", { name: "Display name" })).toBeFocused();
  await page.getByRole("combobox", { name: "Tags" }).fill("demo");
  await page.keyboard.press("Enter");
  await page.getByRole("button", { name: "Done" }).click();
  await expect(
    page.getByRole("textbox", { name: "Display name" }),
  ).not.toBeInViewport();
  /* a tag in the header opens them at Tags */
  await page
    .getByRole("list", { name: "Tags" })
    .getByRole("button", { name: "demo" })
    .click();
  await expect(page.getByRole("combobox", { name: "Tags" })).toBeFocused();
});

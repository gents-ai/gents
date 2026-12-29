import { expect, gotoHarness, OWN_VIEWPORT, test } from "./desktopTest";

/* unit tests cover finding a panel, its number and Esc; this needs a browser,
   where the palette hands focus back only once its closing animation ends */
test(
  "the panel picker opens from search with focus in its field, and opens a panel",
  { tag: OWN_VIEWPORT },
  async ({ page }) => {
    await page.setViewportSize({ width: 1500, height: 900 });
    await gotoHarness(page, "mobile-performance");
    await page.locator('[data-testid="session-session-large"]').click();
    await page
      .getByTestId("transcript-panel")
      .getByText("stream-start")
      .last()
      .waitFor();

    /* its own key is the desktop app's; search reaches it in a browser */
    await page.keyboard.press("ControlOrMeta+k");
    await page.getByRole("combobox", { name: "Search" }).fill("choose a panel");
    await page.getByRole("option", { name: /Choose a panel/ }).click();
    await expect(page.getByTestId("panel-picker")).toBeVisible();
    await expect(page.getByRole("combobox", { name: "Find a panel" })).toBeFocused();

    await page.keyboard.type("back");
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("panel-picker")).toBeHidden();
    await expect(page.getByRole("tab", { name: /Background/ })).toHaveAttribute(
      "aria-selected",
      "true",
    );
  },
);

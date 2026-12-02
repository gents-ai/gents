import { PACK_VERSION_PATH } from "../ui-harness/pluginWindowPacks";
import { expect, test, type Page } from "./desktopTest";

const HARNESS = "/tests/ui-harness/harness.html?pluginWindowPacks";

function counter(page: Page) {
  return page.frameLocator(
    'iframe[data-ux-frame="fixtures/window_pack/window_counter"]',
  );
}

async function openSidebarLink(page: Page, name: string) {
  const menu = page.getByRole("button", { name: "Menu", exact: true });
  const narrow = await menu.isVisible();
  if (narrow) await menu.click();
  await (narrow ? page.getByRole("dialog", { name: "Sidebar", exact: true }) : page)
    .getByRole("link", { name, exact: true })
    .click();
  if (!narrow) await page.mouse.move(page.viewportSize()!.width - 30, 50);
}

async function rememberNext(page: Page, count: number) {
  await counter(page).getByRole("button", { name: "Remember next" }).click();
  await expect
    .poll(() =>
      page.evaluate(() => localStorage.getItem("gents.ux.window_counter.count")),
    )
    .toBe(String(count));
}

test("a pack update reloads its page in both windows and preserves an unrelated pack", async ({
  context,
  page,
}) => {
  let installed = "1.0.0";
  await context.route(`**${PACK_VERSION_PATH}`, async (route) => {
    if (route.request().method() === "POST") installed = "2.0.0";
    await route.fulfill({ body: installed });
  });

  await page.goto(HARNESS);
  await expect(page.getByTestId("app-shell")).toBeVisible();
  await openSidebarLink(page, "Unrelated counter");
  const unrelated = page.frameLocator(
    'iframe[data-ux-frame="fixtures/unrelated_pack/unrelated_counter"]',
  );
  await unrelated.getByRole("button", { name: "Add a click" }).click();
  await expect(unrelated.getByTestId("clicks")).toHaveText("1");

  await openSidebarLink(page, "Window counter");
  await expect(counter(page).getByRole("heading")).toHaveText("Window counter 1.0.0");
  await rememberNext(page, 1);

  const opened = page.waitForEvent("popup");
  await page.evaluate((path) => {
    window.open(path, "_blank", "popup");
  }, `${HARNESS}&view=plugin&plugin=window_counter`);
  const pluginWindow = await opened;
  await expect(pluginWindow.getByTestId("plugin-window")).toBeVisible();
  await expect(counter(pluginWindow).getByRole("heading")).toHaveText(
    "Window counter 1.0.0",
  );
  await expect(counter(pluginWindow).getByTestId("remembered")).toHaveText("1");
  await rememberNext(pluginWindow, 2);

  await openSidebarLink(page, "Packs");
  await page.getByRole("button", { name: "Update", exact: true }).click();
  await expect(counter(pluginWindow).getByRole("heading")).toHaveText(
    "Window counter 2.0.0",
  );
  await expect(counter(pluginWindow).getByTestId("remembered")).toHaveText("2");
  await expect(pluginWindow.locator("iframe[data-ux-frame]")).toHaveCount(1);

  await openSidebarLink(page, "Window counter");
  await expect(counter(page).getByRole("heading")).toHaveText("Window counter 2.0.0");
  await expect(counter(page).getByTestId("remembered")).toHaveText("2");
  await openSidebarLink(page, "Unrelated counter");
  await expect(unrelated.getByTestId("clicks")).toHaveText("1");
});

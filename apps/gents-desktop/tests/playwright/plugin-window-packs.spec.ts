import {
  captureFrame,
  openPageExport,
  visibleFrame,
  visibleFrames,
} from "../agent-browser-pages.mjs";
import {
  PACK_VERSION_PATH,
  WINDOW_COUNTERS,
  pluginSource,
} from "../ui-harness/pluginWindowPacks";
import { expect, test, type Page } from "./desktopTest";

const HARNESS = "/tests/ui-harness/harness.html?pluginWindowPacks";

const [firstCounter, secondCounter] = WINDOW_COUNTERS;

function counter(page: Page, plugin: (typeof WINDOW_COUNTERS)[number] = firstCounter) {
  return page.frameLocator(`iframe[data-ux-frame="${plugin.pack}/${plugin.id}"]`);
}

async function openCounter(page: Page, plugin: (typeof WINDOW_COUNTERS)[number]) {
  const opened = page.waitForEvent("popup");
  await page.evaluate((path) => {
    window.open(path, "_blank", "popup");
  }, `${HARNESS}&view=plugin&plugin=${plugin.id}`);
  const popup = await opened;
  await expect(popup.getByTestId("plugin-window")).toBeVisible();
  await expect(counter(popup, plugin).getByRole("heading")).toHaveText(
    `${plugin.name} 1.0.0`,
  );
  return popup;
}

async function openSidebarLink(page: Page, name: string) {
  const menu = page.getByRole("button", { name: "Menu", exact: true });
  const narrow = await menu.isVisible();
  if (narrow) await menu.click();
  const scope = narrow
    ? page.getByRole("dialog", { name: "Sidebar", exact: true })
    : page;
  await scope.getByRole("link", { name, exact: true }).first().click();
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

test("a pack update reloads its pages in every open window and preserves an unrelated pack", async ({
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
  expect(await visibleFrames(page)).toEqual([
    "fixtures/unrelated_pack/unrelated_counter",
  ]);

  await openSidebarLink(page, "Window counter");
  await expect(counter(page).getByRole("heading")).toHaveText("Window counter 1.0.0");
  await rememberNext(page, 1);

  const pluginWindow = await openCounter(page, firstCounter);
  const secondWindow = await openCounter(page, secondCounter);
  await expect(counter(pluginWindow).getByTestId("remembered")).toHaveText("1");
  await rememberNext(pluginWindow, 2);

  await openSidebarLink(page, "Packs");
  await page.getByRole("button", { name: "Update", exact: true }).click();
  await expect(counter(pluginWindow).getByRole("heading")).toHaveText(
    "Window counter 2.0.0",
  );
  await expect(counter(pluginWindow).getByTestId("remembered")).toHaveText("2");
  await expect(counter(secondWindow, secondCounter).getByRole("heading")).toHaveText(
    "Second counter 2.0.0",
  );
  for (const window of [pluginWindow, secondWindow]) {
    await expect(window.locator("iframe[data-ux-frame]")).toHaveCount(1);
  }

  await openSidebarLink(page, "Window counter");
  await expect(counter(page).getByRole("heading")).toHaveText("Window counter 2.0.0");
  await expect(counter(page).getByTestId("remembered")).toHaveText("2");
  await openSidebarLink(page, "Unrelated counter");
  await expect(unrelated.getByTestId("clicks")).toHaveText("1");
});

test("agent browser opens a Page export in its own sandbox and follows the visible frame", async ({
  page,
  baseURL,
}, testInfo) => {
  const url = new URL("/tests/ui-harness/harness.html", baseURL);
  const { id } = firstCounter;
  const listing = {
    id: `page/${id}`,
    door: "document",
    file: `Page/${id}`,
    contributes: { areas: ["nav", "plugin.pages"], directives: [] },
    defaultEnabled: true,
    digest: "test",
  };
  const document = {
    page_id: id,
    module: pluginSource(firstCounter, "export"),
    css: "[data-testid='clicks'] { letter-spacing: 3px; }",
  };
  const key = await openPageExport(page, url, { listing, document });
  await page.goto(url.href);
  const frame = visibleFrame(page, key);
  await expect(frame).toBeVisible();
  expect(await visibleFrames(page)).toEqual([listing.id]);
  const body = frame.contentFrame();
  await body.getByRole("button", { name: "Add a click" }).click();
  await expect(body.getByTestId("clicks")).toHaveText("1");
  await expect(body.getByTestId("clicks")).toHaveCSS("letter-spacing", "3px");
  const png = await captureFrame(frame, testInfo.outputPath("frame.png"), undefined);
  const rect = await frame.boundingBox();
  expect([png.readUInt32BE(16), png.readUInt32BE(20)]).toEqual([
    rect?.width,
    rect?.height,
  ]);
  await page.reload();
  await expect(body.getByTestId("clicks")).toHaveText("0");
  await expect(visibleFrame(page, "page/missing")).toHaveCount(0);
  expect(() => visibleFrame(page, 'other"], body, [id="x')).toThrow(/listing key/);
  await expect(
    openPageExport(page, url, { listing, document: { ...document, page_id: "other" } }),
  ).rejects.toThrow(/matching/);
  for (const disabled of [
    { listing: { ...listing, defaultEnabled: false }, document },
    { listing, document: { ...document, enabled: false } },
  ]) {
    await expect(openPageExport(page, url, disabled)).rejects.toThrow(/disabled/);
  }
});

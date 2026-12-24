import { expect, gotoHarness, test } from "./desktopTest";

test("a continuing turn reports its earlier failure only once", async ({ page }) => {
  await gotoHarness(page, "notices");
  await page.getByTestId("session-session-notices-continued").click();
  await expect(page.getByText(/An earlier attempt/)).toBeVisible();
  await expect(page.getByText("This turn couldn't finish")).toHaveCount(0);
});

test("context details open on demand beside a terminal error", async ({ page }) => {
  await gotoHarness(page, "notices");
  await page.getByTestId("session-session-notices-failed").click();
  const details = page.getByTestId("request-context-reduction-summary");
  await expect(details).toBeVisible();
  const numbers = details.getByText(/3 requests were shortened/);
  await expect(numbers).toBeHidden();
  await details.locator("summary").click();
  await expect(numbers).toBeVisible();
  await expect(page.getByText("This turn couldn't finish")).toBeVisible();
});

test("a queued turn has one wait label and switches to generation when claimed", async ({
  page,
}) => {
  await gotoHarness(page, "mobile-performance");
  await page.getByTestId("session-session-large").click();
  const status = page.getByTestId("activity-status");
  await expect(status).toContainText("Generating response…");
  await page.evaluate(() => window.__GENTS_MOBILE_PERFORMANCE__!.userTurn("pending"));
  await expect(status).toContainText("Waiting for the node…");
  await expect(page.getByText("Waiting for the node…", { exact: true })).toHaveCount(1);
  await page.evaluate(() => window.__GENTS_MOBILE_PERFORMANCE__!.userTurn("saved"));
  await expect(status).toContainText("Generating response…");
  await expect(status).not.toContainText("Thinking");
  await expect(page.getByText("Waiting for the node…", { exact: true })).toHaveCount(0);
});

test("the live line names a command only while it runs", async ({ page }) => {
  await gotoHarness(page, "mobile-performance");
  await page.getByTestId("session-session-large").click();
  const status = page.getByTestId("activity-status");
  await expect(status).toContainText("Generating response…");
  await page.evaluate(() => window.__GENTS_MOBILE_PERFORMANCE__!.liveTool("running"));
  await expect(status).toContainText("Running command…");
  await expect(status).not.toContainText("cargo");
  await page.evaluate(() => window.__GENTS_MOBILE_PERFORMANCE__!.liveTool("done"));
  await expect(status).toContainText("Working…");
});

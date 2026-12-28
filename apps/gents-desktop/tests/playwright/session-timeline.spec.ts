import { expect, test } from "./desktopTest";

test("a tick goes to the message it shows, far before the rows read, and marks it @own-viewport", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1400, height: 900 });
  await page.goto("/tests/ui-harness/harness.html?scenario=mobile-performance");
  await page.getByTestId("session-session-large").click();
  const panel = page.getByTestId("transcript-panel");
  await panel.getByText("stream-start").last().waitFor();

  const ticks = page.getByRole("navigation", { name: "Your messages" });
  const current = ticks.locator("[aria-current]");
  await expect(current).toHaveAccessibleName(/^User fixture row 598:/);

  /* a session this long packs its ticks closer than a pixel's aim, so go by
     the message the preview shows, as a reader does */
  const strip = (await ticks.boundingBox())!;
  const aim = [strip.x + 10, strip.y + strip.height * 0.3] as const;
  await page.mouse.move(...aim);
  const preview = page.getByTestId("session-timeline-preview");
  await expect(preview).toContainText(/User fixture row \d+:/);
  const row = /User fixture row \d+:/.exec(await preview.innerText())![0];
  await expect(panel.getByText(row)).toHaveCount(0);

  await page.mouse.click(...aim);
  await expect(panel.getByText(row)).toBeInViewport();
  await expect(current).toHaveAccessibleName(new RegExp(`^${row}`));
});

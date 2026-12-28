import { expect, test } from "./desktopTest";

test("a long session's tick lists its messages, and one goes there, far before the rows read @own-viewport", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1400, height: 900 });
  await page.goto("/tests/ui-harness/harness.html?scenario=mobile-performance");
  await page.getByTestId("session-session-large").click();
  const panel = page.getByTestId("transcript-panel");
  await panel.getByText("stream-start").last().waitFor();

  const ticks = page.getByRole("navigation", { name: "Your messages" });
  const current = ticks.locator("[aria-current]");
  await expect(current).toHaveAccessibleName(/^Messages \d+ to 300$/);

  /* a session this long has a few messages to a tick; its card lists them,
     and stays while the pointer goes to one */
  const strip = (await ticks.boundingBox())!;
  await page.mouse.move(strip.x + 10, strip.y + strip.height * 0.3);
  const card = page.getByTestId("session-timeline-preview");
  const message = card.getByRole("button").nth(3);
  const row = /User fixture row \d+:/.exec(await message.innerText())![0];
  await expect(panel.getByText(row)).toHaveCount(0);
  const at = (await message.boundingBox())!;
  await page.mouse.move(at.x + 40, at.y + at.height / 2, { steps: 8 });
  await expect(message).toContainText(row);

  await message.click();
  await expect(panel.getByText(row)).toBeInViewport();
  await expect(card).toHaveCount(0);
  await page.mouse.move(strip.x + 10, strip.y + strip.height * 0.3);
  await expect(card.locator("[aria-current]")).toContainText(row);
});

import { expect, test } from "./desktopTest";

test("a long session's strip shows a message and its reply, and goes there, far before the rows read @own-viewport", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1400, height: 900 });
  await page.goto("/tests/ui-harness/harness.html?scenario=mobile-performance");
  await page.getByTestId("session-session-large").click();
  const panel = page.getByTestId("transcript-panel");
  await panel.getByText("stream-start").last().waitFor();

  const strip = page.getByRole("slider", { name: "Your messages" });
  await expect(strip).toHaveAttribute("aria-valuenow", "1");
  const at = (await strip.boundingBox())!;
  const third = { x: at.x + 10, y: at.y + at.height * 0.3 };
  await page.mouse.move(third.x, third.y);
  const card = page.getByTestId("session-timeline-preview");
  await expect(card).toContainText(/Assistant fixture row \d+:/);
  const row = /User fixture row \d+:/.exec(await card.innerText())![0];
  await expect(panel.getByText(row)).toHaveCount(0);

  await page.mouse.click(third.x, third.y);
  await expect(panel.getByText(row)).toBeInViewport();
  /* the message gone to is the one marked, once the pointer is away */
  await page.mouse.move(at.x + 700, at.y);
  await expect(card).toHaveCount(0);
  await expect(strip).toHaveAttribute("aria-valuetext", new RegExp(`^${row}`));
});

test("the strip stays clear of the text in a narrow window @own-viewport", async ({
  page,
}) => {
  await page.setViewportSize({ width: 660, height: 800 });
  await page.goto("/tests/ui-harness/harness.html?scenario=mobile-performance");
  await page.getByTestId("session-session-large").click();
  const said = page.getByTestId("transcript-panel").getByText("stream-start").last();
  await said.waitFor();
  const strip = (await page
    .getByRole("slider", { name: "Your messages" })
    .boundingBox())!;
  expect(strip.x + strip.width).toBeLessThan((await said.boundingBox())!.x);
});

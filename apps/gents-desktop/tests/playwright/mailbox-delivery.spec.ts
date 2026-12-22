import { expect, gotoHarness, test } from "./desktopTest";
import { chatDraftKey, chatDraftOf } from "../../src/hooks/chatDrafts";

for (const colorScheme of ["light", "dark"] as const) {
  test(`recovers a saved answer in its session without asking again after reload in ${colorScheme}`, async ({
    page,
  }, info) => {
    await page.emulateMedia({ colorScheme });
    await gotoHarness(page, "session-question");
    const draft = chatDraftOf(
      {
        clientDid: "did:key:desktop-harness",
        nodeDid: "did:key:z6MkBombadilAgent",
        requestId: "original-answer",
        sessionId: "session-intro",
        agentDid: "default",
        content: "",
        causedBySourceDocId: "workspace-question",
        answer: { option_ids: ["local"], free_text: "Keep this local" },
      },
      "session-intro",
      false,
      {
        nodeDid: "did:key:z6MkBombadilAgent",
        itemId: "workspace-question",
        summary: "This computer\nKeep this local",
      },
    );
    await page.evaluate(({ key, value }) => localStorage.setItem(key, value), {
      key: chatDraftKey(draft),
      value: JSON.stringify(draft),
    });
    await page.reload();
    await page.getByTestId("session-session-intro").click();
    if (colorScheme === "dark")
      await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
    else await expect(page.locator("html")).not.toHaveAttribute("data-theme", "dark");
    const session = page.getByTestId("session-screen");
    const panel = session.getByRole("status", { name: "Saved answer" });
    await expect(panel).toBeVisible();
    /* answered from here, the question is not offered again */
    await expect(session.getByTestId("question-panel")).toHaveCount(0);
    const box = await panel.boundingBox();
    expect(box!.height).toBeLessThan(160);
    expect(box!.x + box!.width).toBeLessThanOrEqual(page.viewportSize()!.width);
    await panel.getByRole("button", { name: "Retry answer" }).focus();
    await page.keyboard.press("Tab");
    await expect(panel.getByRole("button", { name: "Discard answer" })).toBeFocused();
    await panel.getByRole("button", { name: /Show details/ }).click();
    await expect(panel.getByText("Keep this local", { exact: false })).toBeVisible();
    await panel.screenshot({
      path: info.outputPath(`session-answer-${colorScheme}.png`),
    });
    await panel.getByRole("button", { name: "Retry answer" }).click();
    await expect(panel.getByRole("button", { name: "Retry answer" })).toHaveCount(0);
    await page.reload();
    await page.getByTestId("session-session-intro").click();
    await expect(page.getByTestId("session-screen")).toBeVisible();
    await expect(page.getByTestId("question-panel")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Retry answer" })).toHaveCount(0);
  });
}

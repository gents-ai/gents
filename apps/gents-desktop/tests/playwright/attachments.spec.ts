import { expect, framesDrawn, gotoHarness, openChat, test } from "./desktopTest";

const png = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aWQAAAABJRU5ErkJggg==",
  "base64",
);

test("picks images in the real composer, shows previews, and removes them", async ({
  page,
}, info) => {
  await gotoHarness(page);
  await openChat(page);
  const plus = page.getByRole("button", { name: "Add to message" });
  await plus.click();
  await expect(
    page.getByRole("menuitem", { name: "Add files or photos" }),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("menu")).toHaveCount(0);
  await expect(plus).toBeFocused();
  /* a browser may open the file chooser only from within the person's click;
     the test's own chooser opens either way, so the event the file input was
     clicked in is noted too */
  await page.evaluate(() => {
    const click = HTMLInputElement.prototype.click;
    HTMLInputElement.prototype.click = function () {
      document.documentElement.dataset.fileInputClickedIn =
        window.event?.type ?? "none";
      click.call(this);
    };
  });
  await plus.click();
  const [chooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    page.getByRole("menuitem", { name: "Add files or photos" }).click(),
  ]);
  await expect(page.locator("html")).toHaveAttribute(
    "data-file-input-clicked-in",
    "click",
  );
  await chooser.setFiles({
    name: "screenshot.png",
    mimeType: "image/png",
    buffer: png,
  });
  await expect(page.getByTestId("attachment-tray")).toContainText("screenshot.png");
  await expect(page.getByRole("button", { name: "Send", exact: true })).toBeEnabled();
  await page.screenshot({
    animations: "disabled",
    path: info.outputPath("attachments-light.png"),
  });
  await page.evaluate(() => {
    document.documentElement.dataset.theme = "dark";
  });
  await page.screenshot({
    animations: "disabled",
    path: info.outputPath("attachments-dark.png"),
  });
  await page.getByRole("button", { name: "Remove screenshot.png" }).click();
  await expect(page.getByTestId("attachment-tray")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Send", exact: true })).toBeDisabled();
});

test("the + menu opens the folder picker, which stays open, by mouse and by keyboard", async ({
  page,
}) => {
  await page.goto("/tests/ui-harness/harness.html?scenario=default&folders");
  await openChat(page);
  const plus = page.getByRole("button", { name: "Add to message" });
  const folders = page.getByRole("menu").filter({
    has: page.getByRole("menuitem", { name: "Choose a folder…" }),
  });
  const staysOpen = async () => {
    await expect(folders).toBeVisible();
    await framesDrawn(page, 10);
    await expect(folders).toBeVisible();
    await expect(folders).toContainText("Choose a folder…");
    await expect
      .poll(() => folders.evaluate((menu) => menu.contains(document.activeElement)))
      .toBe(true);
    await page.keyboard.press("Escape");
    await expect(folders).toHaveCount(0);
  };

  await plus.click();
  await page.getByRole("menuitem", { name: "Work in a folder" }).click();
  await staysOpen();

  await plus.focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("menuitem", { name: "Work in a folder" })).toBeVisible();
  await page.keyboard.press("ArrowUp");
  await expect(page.getByRole("menuitem", { name: "Work in a folder" })).toBeFocused();
  await page.keyboard.press("Enter");
  await staysOpen();
});

test("attaches a dropped file and keeps text when a file cannot be read", async ({
  page,
}) => {
  await gotoHarness(page);
  await openChat(page);
  const data = await page.evaluateHandle((encoded) => {
    const transfer = new DataTransfer();
    transfer.items.add(
      new File(
        [Uint8Array.from(atob(encoded), (char) => char.charCodeAt(0))],
        "dropped.png",
        { type: "image/png" },
      ),
    );
    return transfer;
  }, png.toString("base64"));
  await page.getByTestId("composer").dispatchEvent("drop", { dataTransfer: data });
  await expect(page.getByTestId("attachment-tray")).toContainText("dropped.png");
  await page
    .getByRole("textbox", { name: "Message", exact: true })
    .fill("Keep this draft");
  await page.getByLabel("Choose attachments").setInputFiles({
    name: "binary.dat",
    mimeType: "application/octet-stream",
    buffer: Buffer.from([0, 1, 2]),
  });
  await expect(page.getByRole("alert")).toContainText("Unsupported file");
  await expect(page.getByRole("textbox", { name: "Message", exact: true })).toHaveText(
    "Keep this draft",
  );
  await expect(page.getByRole("button", { name: "Send", exact: true })).toBeDisabled();
});

test("submits an image-only message and renders its retained attachment", async ({
  page,
}) => {
  await gotoHarness(page);
  await openChat(page);
  await page
    .getByLabel("Choose attachments")
    .setInputFiles({ name: "sent.png", mimeType: "image/png", buffer: png });
  await expect(page.getByRole("button", { name: "Send", exact: true })).toBeEnabled();
  await page.getByRole("button", { name: "Send", exact: true }).click();
  await expect(page.getByLabel("Sent attachments")).toBeVisible();
  await expect(page.getByLabel("Sent attachments")).toContainText("sent.png");
  await expect(page.getByTestId("attachment-tray")).toHaveCount(0);
});

test("keeps a saved send's attachment bytes in IndexedDB, past localStorage's quota", async ({
  page,
}) => {
  await gotoHarness(page);
  const kept = await page.evaluate(async (module) => {
    const { indexedDbSendAttachments } = (await import(
      /* @vite-ignore */ module
    )) as typeof import("../../src/hooks/sendAttachments");
    const store = indexedDbSendAttachments();

    const large = "QUFB".repeat(1_398_101) + "QQ==";
    await store.put("saved", [large, "bm90ZXM="]);
    await store.put("released", ["bm90ZXM="]);
    const read = await store.get("saved");
    await store.prune((key) => key === "saved");
    const pruned = [await store.get("saved"), await store.get("released")];
    await store.delete("saved");
    return {
      read: read?.map((data) => data.length),
      pruned: pruned.map((data) => data?.length ?? null),
      deleted: (await store.get("saved")) ?? null,
    };
  }, "/src/hooks/sendAttachments.ts");
  expect(kept).toEqual({
    read: [5_592_408, 8],
    pruned: [2, null],
    deleted: null,
  });
});

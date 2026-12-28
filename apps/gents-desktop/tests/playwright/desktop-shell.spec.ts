import {
  composer,
  enabledButtonsWithoutAccessibleNames,
  expect,
  expectAppShellAtViewport,
  expectNoPageHorizontalOverflow,
  gotoHarness,
  openChat,
  openConfig,
  openConfigSection,
  openNodes,
  OWN_VIEWPORT,
  primarySurfaceCount,
  sendButton,
  test,
  type Page,
} from "./desktopTest";

type DialogSample = {
  count: number;
  dialogs: Record<string, string | null>[];
};

async function startDialogObservation(page: Page) {
  await page.evaluate(() => {
    const samples: DialogSample[] = [];
    const record = () =>
      samples.push({
        count: document.querySelectorAll('[role="dialog"]').length,
        dialogs: Array.from(document.querySelectorAll('[role="dialog"]')).map(
          (dialog) => ({
            slot: dialog.getAttribute("data-slot"),
            open: dialog.getAttribute("data-open"),
            closed: dialog.getAttribute("data-closed"),
            label: dialog.getAttribute("aria-label"),
          }),
        ),
      });
    record();
    const observer = new MutationObserver(record);
    observer.observe(document.documentElement, {
      attributes: true,
      childList: true,
      subtree: true,
    });
    Object.assign(window, { __gentsDialogObservation: { observer, samples } });
  });
}

async function finishDialogObservation(page: Page) {
  return page.evaluate(() => {
    const transition = (
      window as typeof window & {
        __gentsDialogObservation: {
          observer: MutationObserver;
          samples: DialogSample[];
        };
      }
    ).__gentsDialogObservation;
    transition.observer.disconnect();
    const current = document.querySelectorAll('[role="dialog"]').length;
    return {
      current,
      max: Math.max(...transition.samples.map((sample) => sample.count), current),
      overlapping: transition.samples.filter((sample) => sample.count > 1),
    };
  });
}

test.describe("kit shell", () => {
  test("keyboard focus opens the rail flyout", async ({ page }) => {
    test.skip(test.info().project.name === "chromium-narrow", "No desktop rail");
    await gotoHarness(page);
    await page.getByRole("link", { name: /configuration/i }).focus();
    await page.keyboard.press("Tab");
    await expect(
      page.locator('[aria-hidden="false"] [data-testid="working-node"]'),
    ).toBeVisible();
  });
  test("the rail flyout opens with each icon where the rail's was", async ({
    page,
  }) => {
    test.skip(test.info().project.name === "chromium-narrow", "No desktop rail");
    await gotoHarness(page);
    const names = ["New session", "Mailbox", "Sessions", "Nodes", "Settings"];
    const centers = (root: string) =>
      page.locator(root).evaluate(
        (el, names) =>
          names.map((name) => {
            const link = [...el.querySelectorAll("a, button")].find((candidate) =>
              (candidate.getAttribute("aria-label") ?? candidate.textContent ?? "")
                .trim()
                .startsWith(name),
            );
            const box = link?.querySelector("svg")?.getBoundingClientRect();
            return box ? [box.x + box.width / 2, box.y + box.height / 2] : null;
          }),
        names,
      );
    const rail = await centers("nav");
    await page.getByRole("link", { name: /configuration/i }).focus();
    await page.keyboard.press("Tab");
    const panel = '[aria-hidden="false"]:has([data-testid="working-node"])';
    await expect(page.locator(panel)).toHaveCSS("opacity", "1");
    await expect(page.locator(panel)).toHaveCSS(
      "transform",
      /none|matrix\(1, 0, 0, 1, 0, 0\)/,
    );
    const flyout = await centers(panel);
    names.forEach((name, at) => {
      const [x, y] = flyout[at]!;
      const [railX, railY] = rail[at]!;
      expect(Math.abs(x - railX), `${name} x`).toBeLessThan(1);
      expect(Math.abs(y - railY), `${name} y`).toBeLessThan(1);
    });
  });
  test("rail pointer focus does not cover a link before mouseup", async ({ page }) => {
    test.skip(test.info().project.name === "chromium-narrow", "No desktop rail");
    await gotoHarness(page);
    const link = page.getByRole("link", { name: /configuration/i });
    const bounds = await link.boundingBox();
    expect(bounds).not.toBeNull();
    await page.mouse.move(
      bounds!.x + bounds!.width / 2,
      bounds!.y + bounds!.height / 2,
    );
    await page.mouse.down();
    // Let pointer-induced focus settle before releasing, as under browser load.
    await page.waitForTimeout(350);
    await page.mouse.up();
    await expect(page.getByTestId("agent-screen")).toBeVisible();
  });
  test("mac content viewport has no overlay chrome inset and stays bounded on resize", async ({
    page,
  }) => {
    await gotoHarness(page);
    await openChat(page);
    await page.evaluate(() => {
      document.documentElement.dataset.shell = "mac";
    });
    for (const viewport of [
      { width: 640, height: 720 },
      { width: 1480, height: 868 },
      { width: 1180, height: 696 },
    ]) {
      await page.setViewportSize(viewport);
      await expectAppShellAtViewport(page, viewport);
      await expectNoPageHorizontalOverflow(page);
      await expect(composer(page)).toBeVisible();
      const bounds = await page.evaluate(() => {
        const frame = document
          .querySelector('[data-testid="app-shell"]')!
          .getBoundingClientRect();
        const header = document.querySelector(".app-titlebar")!;
        const editor = document
          .querySelector('[data-slot="composer"] [aria-label="Message"]')!
          .getBoundingClientRect();
        return {
          top: frame.top,
          bottom: frame.bottom,
          headerTop: header.getBoundingClientRect().top,
          headerInset: getComputedStyle(document.querySelector(".app-bar-first")!)
            .paddingLeft,
          editorBottom: editor.bottom,
          height: window.innerHeight,
        };
      });
      expect(bounds.top).toBe(0);
      expect(bounds.headerTop).toBe(0);
      /* the bar's plain inset: a native title bar sits above the webview,
         so no room is left for traffic lights */
      expect(bounds.headerInset).toBe("12px");
      expect(bounds.bottom).toBeLessThanOrEqual(bounds.height);
      expect(bounds.editorBottom).toBeLessThanOrEqual(bounds.height);
    }
  });
  test("default harness lands on sessions with one primary surface", async ({
    page,
  }) => {
    await gotoHarness(page);
    await expect(page.getByTestId("app-shell")).toBeVisible();
    await expect(page.getByTestId("sessions-screen")).toBeVisible();
    await expect(primarySurfaceCount(page)).resolves.toBe(1);
    await expect(enabledButtonsWithoutAccessibleNames(page)).resolves.toEqual([]);
    await expectNoPageHorizontalOverflow(page);
  });

  test("session filters are reachable and can be reset", async ({ page }) => {
    await gotoHarness(page);
    const session = page.getByRole("link", { name: /introduction-and-greetings/ });
    const narrowed = page.getByTestId("sessions-narrowed");
    if (test.info().project.name === "chromium-narrow") {
      /* a narrow window gathers them behind one button, in a sheet */
      await page.getByRole("button", { name: "Filter sessions" }).click();
      const sheet = page.getByRole("dialog", { name: "Filter sessions" });
      await expect(sheet).toBeVisible();
      await expect(narrowed).toHaveCount(0);
      await expect(sheet.getByRole("button", { name: /Ops$/ })).toBeVisible();
      await sheet.getByRole("button", { name: /Default\s*1$/ }).click();
      await expect(narrowed).toHaveText(/1 of 1 session/);
      const failed = sheet
        .getByRole("group", { name: "State" })
        .getByRole("button", { name: /Failed/ });
      await expect(failed).toHaveAttribute("aria-pressed", "true");
      await sheet.getByRole("button", { name: "Reset filters" }).click();
      await expect(narrowed).toHaveCount(0);
      await page.keyboard.press("Escape");
      await expect(sheet).toHaveCount(0);
      await expect(session).toBeVisible();
      return;
    }
    const filters = page.getByLabel("Session filters");
    await expect(filters).toBeVisible();
    await expect(filters.getByRole("button", { name: "State" })).toBeVisible();
    await expect(filters.getByRole("button", { name: "Started by" })).toBeVisible();
    await expect(narrowed).toHaveCount(0);

    await filters.getByRole("combobox", { name: "Agent" }).click();
    await expect(page.getByRole("dialog", { name: "Filter by agent" })).toBeVisible();
    const ops = page.getByRole("option", { name: /Ops$/ });
    await expect(ops).toBeVisible();
    await expect(ops).not.toHaveAttribute("aria-disabled");
    const withSession = page.getByRole("option", { name: /Default\s*1$/ });
    await withSession.click();
    await page.keyboard.press("Escape");
    await expect(narrowed).toHaveText(/1 of 1 session/);
    await expect(session).toBeVisible();

    await filters.getByRole("button", { name: "State" }).click();
    const failed = page.getByRole("menuitemcheckbox", { name: /Failed$/ });
    await expect(failed).toHaveAttribute("aria-checked", "true");
    await expect(failed).not.toHaveAttribute("aria-disabled");
    /* a menu's row on a mouse or trackpad layout */
    await expect(failed).toHaveCSS("height", "28px");
    await expect(failed).toHaveCSS("font-size", "13px");
    await page.keyboard.press("Escape");
    await narrowed.getByRole("button", { name: "Clear filters" }).click();
    await expect(narrowed).toHaveCount(0);
    await expect(session).toBeVisible();
  });

  test("agents and configuration are reachable", async ({ page }) => {
    await gotoHarness(page);
    await openNodes(page);
    await expect(page.getByTestId("agents-screen")).toBeVisible();
    await expect(
      page
        .getByTestId("agents-screen")
        .getByRole("heading", { name: "Nodes", level: 1, exact: true }),
    ).toBeVisible();
    await expect(page.getByText("Network", { exact: true })).toHaveCount(0);

    await openConfig(page);
    await expect(page.getByText("Node details")).toBeVisible();
  });

  test("closing sync diagnostics does not stack with the add agent dialog", async ({
    page,
  }) => {
    test.skip(
      test.info().project.name === "chromium-narrow",
      "A narrow window's sync details unfold in its menu, not a popover",
    );
    await gotoHarness(page);
    await page.getByRole("link", { name: "Nodes" }).first().click();
    const sync = page.getByRole("button", { name: /^Connected/ });
    const syncDialog = page.getByRole("dialog", { name: "Connection details" });

    await sync.click();
    await expect(syncDialog).toBeVisible();
    await startDialogObservation(page);
    await sync.click();
    await page.getByRole("button", { name: "Add node" }).click();
    await expect(page.getByRole("dialog", { name: "Add node" })).toBeVisible();
    await page.waitForTimeout(200);

    const observed = await finishDialogObservation(page);
    expect(observed).toEqual({ current: 1, max: 1, overlapping: [] });
  });

  test("the agent filter and sync health never stack as dialogs", async ({ page }) => {
    await gotoHarness(page);
    if (test.info().project.name === "chromium-narrow") {
      /* a narrow window's filters are a sheet, and its sync status is in
         the menu: the menu waits for the filter sheet to close */
      const filter = page.getByRole("dialog", { name: "Filter sessions" });
      const menu = page.getByRole("dialog", { name: "Sidebar", exact: true });
      await startDialogObservation(page);
      await page.getByRole("button", { name: "Filter sessions" }).click();
      await expect(filter).toBeVisible();
      await page.keyboard.press("Escape");
      await page.getByRole("button", { name: "Menu", exact: true }).click();
      await expect(menu).toBeVisible();
      await expect(filter).toHaveCount(0);
      await menu.getByRole("button", { name: /^Connected/ }).click();
      await expect(
        menu.getByRole("region", { name: "Connection details" }),
      ).toBeVisible();

      await page.waitForTimeout(200);
      const observed = await finishDialogObservation(page);
      expect(observed.max).toBe(1);
      expect(observed.overlapping).toEqual([]);
      return;
    }
    const filters = page.getByLabel("Session filters");
    const agent = page.getByRole("dialog", { name: "Filter by agent" });
    const sync = page.getByRole("dialog", { name: "Connection details" });

    await startDialogObservation(page);
    await filters.getByRole("combobox", { name: "Agent" }).click();
    await expect(agent).toBeVisible();
    await page.getByRole("button", { name: /^Connected/ }).click();
    await expect(sync).toBeVisible();
    await expect(agent).toHaveCount(0);

    await page.waitForTimeout(200);
    const observed = await finishDialogObservation(page);
    expect(observed.max).toBe(1);
    expect(observed.overlapping).toEqual([]);
  });

  test("requires a document name before configuration deletion", async ({ page }) => {
    await gotoHarness(page);
    await openConfig(page);
    await openConfigSection(page, /^Agents\b/);
    await page
      .getByRole("link", { name: /^Ops\b/ })
      .first()
      .click();

    await expect(page.getByTestId("agent-header")).toBeVisible();
    await page.getByRole("button", { name: "Delete agent" }).click();
    const confirm = page.getByRole("textbox", {
      name: "Type Ops to confirm",
    });
    await expect(confirm).toBeFocused();
    const dialog = page.getByRole("alertdialog");
    await expect(dialog.getByRole("button", { name: "Delete agent" })).toBeDisabled();
    await confirm.fill("Ops");
    await expect(dialog.getByRole("button", { name: "Delete agent" })).toBeEnabled();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(confirm).toHaveCount(0);
  });

  test("a provider's profile count opens its backend without crashing", async ({
    page,
  }) => {
    await gotoHarness(page);
    await openConfig(page);
    await openConfigSection(page, /^Providers\b/);
    await page.getByRole("button", { name: "1 profile" }).first().click();
    await expect(page.getByTestId("error-banner")).toHaveCount(0);
    await expect(page.getByText(/Something went wrong/i)).toHaveCount(0);
    await expect(page.getByRole("combobox", { name: "Tags" })).toBeVisible();
  });

  test("seeded skills satisfy the canonical editor shape", async ({ page }) => {
    await gotoHarness(page);
    await openConfig(page);
    await openConfigSection(page, /^Skills\b/);
    await page.getByRole("link", { name: /Fleet summary/ }).click();

    await expect(
      page.getByRole("textbox", { name: "Tool dependencies" }),
    ).toBeVisible();
    await expect(page.getByText("mcp-observability.fleet_status")).toBeVisible();
    await expect(page.getByRole("combobox", { name: "Tags" })).toBeVisible();
    await expect(page.getByTestId("error-banner")).toHaveCount(0);
  });

  test("messages sent while a turn runs remain visible while pending", async ({
    page,
  }) => {
    await gotoHarness(page, "active-turn");
    await page
      .getByTestId("sessions-screen")
      .getByRole("link", { name: /introduction-and-greetings/ })
      .click();
    await expect(composer(page)).toBeEnabled();
    await expect(page.getByRole("button", { name: "Stop" })).toBeVisible();

    /* Enter, not the button: the harness's toasts can sit over the send slot */
    await composer(page).fill("first queued thought");
    await expect(
      page.locator('[data-slot="composer"]').getByRole("button", { name: "Steer" }),
    ).toBeEnabled();
    await composer(page).press("Control+Enter");
    await expect(page.getByTestId("queued-input")).toHaveCount(1);
    await composer(page).fill("second queued thought");
    await expect(
      page.locator('[data-slot="composer"]').getByRole("button", { name: "Steer" }),
    ).toBeEnabled();
    await composer(page).press("Control+Enter");

    const queued = page.getByTestId("queued-inputs").getByTestId("queued-input");
    await expect(queued).toHaveCount(2);
    await expect(queued.nth(0)).toContainText("first queued thought");
    await expect(queued.nth(1)).toContainText("second queued thought");
    await expect(queued.getByRole("button", { name: "Steer" })).toHaveCount(2);
    await queued.nth(1).getByRole("button", { name: "Steer" }).click();
    await expect(queued.nth(0)).toContainText("second queued thought");
    await expect(queued.nth(1)).toContainText("first queued thought");
    await expect(queued.nth(0).getByTestId("queued-text")).toHaveAttribute(
      "title",
      "Steers in at the next step",
    );
    await expect(queued.getByRole("button", { name: "Steer" })).toHaveCount(0);
    await expect(
      page.getByTestId("transcript-panel").getByTestId("queued-input"),
    ).toHaveCount(0);
    await expect(composer(page)).toBeEnabled();
  });

  test("holding Enter on Steer never activates Stop", async ({ page }) => {
    await gotoHarness(page, "active-turn");
    await page
      .getByTestId("sessions-screen")
      .getByRole("link", { name: /introduction-and-greetings/ })
      .click();
    const box = page.locator('[data-slot="composer"]');
    await composer(page).fill("adjust this turn");
    await box.getByRole("button", { name: "Steer" }).focus();
    await page.keyboard.down("Enter");
    const stop = box.getByRole("button", { name: "Stop", exact: true });
    await expect(stop).toBeEnabled();
    await page.keyboard.down("Enter");
    await page.keyboard.up("Enter");
    await expect(stop).toBeEnabled();
    await expect(page.getByTestId("queued-input")).toHaveCount(1);
    await expect(page.getByTestId("queued-text")).toHaveAttribute(
      "title",
      "Steers in at the next step",
    );
  });

  test("Escape stops the active turn while a follow-up is drafted", async ({
    page,
  }) => {
    await gotoHarness(page, "active-turn");
    await page
      .getByTestId("sessions-screen")
      .getByRole("link", { name: /introduction-and-greetings/ })
      .click();
    const field = composer(page);
    const box = page.locator('[data-slot="composer"]');
    const stop = box.getByRole("button", { name: "Stop", exact: true });
    const before = await stop.boundingBox();
    await field.fill("keep this draft");
    const steer = box.getByRole("button", { name: "Steer" });
    await expect(steer).toBeEnabled();
    await expect(stop).toHaveCount(0);
    expect(await steer.boundingBox()).toEqual(before);
    await field.press("Escape");
    const queue = box.getByRole("button", { name: "Queue" });
    await expect(queue).toBeEnabled();
    expect(await queue.boundingBox()).toEqual(before);
    await field.press("Escape");
    await expect(queue).toBeEnabled();
    await expect(field).toContainText("keep this draft");
    await expect(page.getByTestId("queued-input")).toHaveCount(0);
  });

  test("session context details have an explicit close control", async ({ page }) => {
    await gotoHarness(page);
    await page
      .getByTestId("sessions-screen")
      .getByRole("link", { name: /introduction-and-greetings/ })
      .click();
    await page.getByTestId("context-meter").click();
    await expect(page.getByTestId("context-details")).toBeVisible();

    await page.getByRole("button", { name: "Close context details" }).click();
    await expect(page.getByTestId("context-details")).not.toBeVisible();
  });

  test("file edit diffs mark added, removed and unchanged lines", async ({ page }) => {
    await gotoHarness(page, "coding");
    await page
      .getByTestId("sessions-screen")
      .getByRole("link", { name: /introduction-and-greetings/ })
      .click();
    const transcript = page.getByTestId("transcript-panel");
    const line = (type: string) =>
      transcript.locator(`diffs-container [data-line][data-line-type=${type}]`);
    const fileEdit = transcript
      .locator("[data-slot=collapsible]")
      .filter({ hasText: "src/parser.rs" });
    const group = transcript.locator("[data-anchor-key]").filter({
      has: page.locator("[data-slot=collapsible]").filter({ hasText: "src/parser.rs" }),
    });
    await group.locator(":scope > button[aria-expanded=false]").click();
    await fileEdit.getByRole("button", { name: "Show detail" }).click();
    await expect(line("change-deletion")).toHaveText(
      /fn parse\(\) -> Ast \{ todo!\(\) \}/,
    );
    await expect(line("change-addition")).toHaveText(
      /fn parse\(\) -> Ast \{ Ast::default\(\) \}/,
    );
    await expect(line("context")).toHaveText([/impl Parser \{/, /\}/]);
  });

  test("condensed session agent details are keyboard accessible @own-viewport", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 800, height: 300 });
    await gotoHarness(page, "coding");
    await page
      .getByTestId("sessions-screen")
      .getByRole("link", { name: /introduction-and-greetings/ })
      .click();
    const viewport = page
      .getByTestId("session-screen")
      .locator("[data-slot=scroll-area-viewport]")
      .last();
    await viewport.evaluate((element) => {
      element.scrollTop = element.scrollHeight;
    });

    const trigger = page.getByRole("button", { name: "About Default agent" });
    await expect(trigger).toBeVisible();
    await trigger.focus();
    await expect(trigger).toBeFocused();
    await expect(page.getByTestId("agent-hover-card")).toBeVisible();
  });

  test("context and sync popovers never overlap as dialog portals", async ({
    page,
  }) => {
    await gotoHarness(page);
    await page
      .getByTestId("sessions-screen")
      .getByRole("link", { name: /introduction-and-greetings/ })
      .click();
    await page.addStyleTag({
      content:
        '[data-slot="popover-content"] { animation-duration: 600ms !important; }',
    });
    await startDialogObservation(page);

    await page.getByTestId("context-meter").click();
    await expect(page.getByTestId("context-details")).toBeVisible();
    const closingDuration = await page
      .getByTestId("context-details")
      .evaluate((element) => getComputedStyle(element).animationDuration);
    expect(closingDuration).toBe("0.6s");
    if (test.info().project.name === "chromium-narrow") {
      /* a narrow window's sync status is in the menu */
      await page.getByRole("button", { name: "Menu", exact: true }).click();
      await expect(
        page.getByRole("dialog", { name: "Sidebar", exact: true }),
      ).toBeVisible();
    } else {
      await page.getByRole("button", { name: /^Connected/ }).click();
      await expect(
        page.getByRole("dialog", { name: "Connection details" }),
      ).toBeVisible();
    }
    await page.waitForTimeout(200);

    const observed = await finishDialogObservation(page);
    expect(observed).toEqual({ current: 1, max: 1, overlapping: [] });
  });

  test("mailbox is reachable from the rail", async ({ page }) => {
    await gotoHarness(page);
    const mailbox = page.getByRole("link", { name: "Mailbox" });
    if (!(await mailbox.first().isVisible())) {
      await page.getByRole("button", { name: "Menu" }).click();
    }
    await page.getByRole("link", { name: "Mailbox" }).last().click();
    await expect(page.getByTestId("mailbox-screen")).toBeVisible();
  });

  for (const method of ["button", "shortcut"] as const) {
    /* the button run sets its own window size; the shortcut run uses the project's */
    const tag = method === "button" ? " @own-viewport" : "";
    test(`search ${method} waits for session context to close${tag}`, async ({
      page,
    }) => {
      if (method === "button") {
        await page.setViewportSize({ width: 1024, height: 768 });
      }
      await gotoHarness(page);
      await page
        .getByTestId("sessions-screen")
        .getByRole("link", { name: /introduction-and-greetings/ })
        .click();
      await page.addStyleTag({
        content:
          '[data-slot="popover-content"] { animation-duration: 600ms !important; }',
      });
      await startDialogObservation(page);
      await page.getByTestId("context-meter").click();
      await expect(page.getByTestId("context-details")).toBeVisible();
      if (method === "button")
        await page.getByRole("button", { name: "Search", exact: true }).click();
      else await page.keyboard.press("ControlOrMeta+k");
      await expect(
        page.getByRole("dialog", { name: "Search", exact: true }),
      ).toBeVisible();
      await expect(
        page.getByRole("combobox", { name: "Search", exact: true }),
      ).toBeFocused();
      expect(await finishDialogObservation(page)).toEqual({
        current: 1,
        max: 1,
        overlapping: [],
      });
    });
  }

  test("navigation sheet hands its dialog to Search on phones @own-viewport", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await gotoHarness(page);
    await page.addStyleTag({
      content: '[data-slot="sheet-content"] { animation-duration: 600ms !important; }',
    });
    await startDialogObservation(page);
    await page.getByRole("button", { name: "Menu", exact: true }).click();
    await expect(
      page.getByRole("dialog", { name: "Sidebar", exact: true }),
    ).toBeVisible();
    await page
      .getByRole("dialog", { name: "Sidebar", exact: true })
      .getByRole("button", { name: "Search", exact: true })
      .click();
    await expect(
      page.getByRole("dialog", { name: "Search", exact: true }),
    ).toBeVisible();
    await expect(
      page.getByRole("combobox", { name: "Search", exact: true }),
    ).toBeFocused();
    expect(await finishDialogObservation(page)).toEqual({
      current: 1,
      max: 1,
      overlapping: [],
    });
  });

  test("keeps dialogs inside short windows @own-viewport", async ({ page }) => {
    await page.setViewportSize({ width: 800, height: 300 });
    await gotoHarness(page);
    await page.getByRole("link", { name: "Nodes" }).first().click();
    await page.getByRole("button", { name: "Add node" }).click();

    const dialog = page.getByRole("dialog", { name: "Add node" });
    await expect(dialog).toBeVisible();
    await expect(dialog).toHaveCSS("max-height", "268px");
    await expect(dialog).toHaveCSS("overflow-y", "auto");
    await dialog.evaluate((element) =>
      element.getAnimations().forEach((animation) => animation.finish()),
    );
    const bounds = await dialog.boundingBox();
    expect(bounds).not.toBeNull();
    expect(bounds!.y).toBeGreaterThanOrEqual(15);
    expect(bounds!.y + bounds!.height).toBeLessThanOrEqual(285);
  });

  test("contains mailbox text and preserves horizontal code scrolling on phones @own-viewport", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await gotoHarness(page, "mailbox-overflow");
    await page.getByRole("button", { name: "Menu" }).click();
    await page.getByRole("link", { name: "Mailbox" }).click();
    await expect(page.getByTestId("mailbox-screen")).toBeVisible();
    await expectNoPageHorizontalOverflow(page);
    await page.getByTestId("mailbox-item").getByRole("button").first().click();
    await expect(page.getByTestId("mailbox-dialog")).toBeVisible();
    await expectNoPageHorizontalOverflow(page);

    const payload = page.getByTestId("mailbox-dialog").locator("pre");
    await expect(payload).toBeVisible();
    const widths = await payload.evaluate((element) => ({
      lineWidth: element.scrollWidth,
      viewportWidth: element.parentElement?.clientWidth ?? 0,
      whiteSpace: getComputedStyle(element).whiteSpace,
    }));
    expect(widths.lineWidth).toBeGreaterThan(widths.viewportWidth);
    expect(widths.whiteSpace).toBe("pre");
  });

  test("bridge failure stays on the startup retry screen", async ({ page }) => {
    await gotoHarness(page, "bridge-unavailable");
    await expect(page.getByTestId("startup-screen")).toBeVisible();
    await expect(page.getByTestId("startup-retry")).toBeVisible();
  });

  test("P2P discovery offline leaves the runtime connected and its conversations readable", async ({
    page,
  }) => {
    await gotoHarness(page, "discovery-offline");
    const narrow = test.info().project.name === "chromium-narrow";
    /* a narrow window's sync status is in the menu */
    if (narrow) await page.getByRole("button", { name: "Menu", exact: true }).click();
    await expect(
      page.getByRole("button", { name: /^Connected\./ }).first(),
    ).toBeVisible();
    if (narrow) await page.keyboard.press("Escape");
    await page
      .getByTestId("sessions-screen")
      .getByRole("link", { name: /introduction-and-greetings/ })
      .click();

    await expect(page.getByTestId("session-screen")).toBeVisible();
    await expect(
      page.getByText(/seeded turn gives the transcript a stable row/),
    ).toBeVisible();
  });

  test("reopens a conversation after using a different agent", async ({ page }) => {
    await gotoHarness(page);
    await openChat(page);
    await page.getByRole("button", { name: "Agent" }).click();
    await page.getByRole("option", { name: /Ops/ }).click();
    await composer(page).fill("inspect the runtime");
    await sendButton(page).click();
    await expect(page.getByText(/received "inspect the runtime"/)).toBeVisible();

    const toSessions = async () => {
      const menu = page.getByRole("button", { name: "Menu" });
      if (await menu.isVisible()) await menu.click();
      await page.getByRole("link", { name: "Sessions" }).first().click();
      /* the rail's hover flyout stays over the list until the pointer leaves */
      await page.mouse.move(page.viewportSize()!.width - 30, 100);
    };
    await toSessions();
    await page
      .getByTestId("sessions-screen")
      .getByRole("link", { name: /introduction-and-greetings/ })
      .click();

    await expect(
      page.getByText(/seeded turn gives the transcript a stable row/),
    ).toBeVisible();

    await toSessions();
    await page
      .getByTestId("sessions-screen")
      .getByRole("link", { name: /inspect the runtime/ })
      .click();
    await expect(page.getByText(/received "inspect the runtime"/)).toBeVisible();
  });
});

test.describe("each session's dock", { tag: OWN_VIEWPORT }, () => {
  test("is as it was when a session is left and come back to", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await gotoHarness(page);
    await page
      .getByTestId("sessions-screen")
      .getByRole("link", { name: /introduction-and-greetings/ })
      .click();
    await page
      .getByRole("button", { name: "More" })
      .filter({ visible: true })
      .first()
      .click();
    await page.getByRole("menuitem", { name: "Started sessions" }).click();
    const resize = page.getByRole("separator", { name: "Resize panel" });
    await expect(resize).toBeVisible();
    const cell = page.getByTestId("dock-cell");
    let restingWidth = 0;
    await expect
      .poll(async () => {
        const before = (await cell.boundingBox())?.width ?? 0;
        await page.waitForTimeout(150);
        const after = (await cell.boundingBox())?.width ?? 0;
        restingWidth = after;
        return after > 300 && Math.abs(after - before) < 1;
      })
      .toBe(true);

    await page.getByRole("link", { name: "Sessions" }).first().click();
    await expect(page.getByTestId("sessions-screen")).toBeVisible();
    await expect(resize).toHaveCount(0);

    await page.getByTestId("window-bar").getByRole("button", { name: "Back" }).click();
    const firstFrameWidth = await page.evaluate(
      () =>
        new Promise<number>((resolve) =>
          requestAnimationFrame(() =>
            resolve(
              document
                .querySelector('[data-testid="dock-cell"]')
                ?.getBoundingClientRect().width ?? 0,
            ),
          ),
        ),
    );
    expect(Math.abs(firstFrameWidth - restingWidth)).toBeLessThan(2);
    await expect(resize).toBeVisible();

    await page.getByRole("link", { name: "Sessions" }).first().click();
    await expect(resize).toHaveCount(0);
  });
});

test.describe("exclusive shell popovers", { tag: OWN_VIEWPORT }, () => {
  test("opening Search immediately after the agent filter combobox never stacks dialogs", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1024, height: 768 });
    await gotoHarness(page);
    await expect(page.getByTestId("sessions-screen")).toBeVisible();

    await page.evaluate(() => {
      const stacked: string[][] = [];
      (window as unknown as { __stackedDialogs: string[][] }).__stackedDialogs =
        stacked;
      const observer = new MutationObserver(() => {
        const dialogs = Array.from(document.querySelectorAll('[role="dialog"]'));
        if (dialogs.length > 1) {
          stacked.push(
            dialogs.map(
              (dialog) =>
                `${dialog.getAttribute("data-slot") ?? dialog.tagName.toLowerCase()} ${dialog.getAttribute("data-open") === null ? "closing" : "open"}`,
            ),
          );
        }
      });
      observer.observe(document.body, {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter: ["role", "data-open", "data-closed"],
      });
    });

    const agentBox = await page.getByRole("combobox", { name: "Agent" }).boundingBox();
    const searchBox = await page
      .getByRole("button", { name: "Search", exact: true })
      .boundingBox();
    expect(agentBox).not.toBeNull();
    expect(searchBox).not.toBeNull();

    await page.mouse.click(
      agentBox!.x + agentBox!.width / 2,
      agentBox!.y + agentBox!.height / 2,
    );
    await page.mouse.click(
      searchBox!.x + searchBox!.width / 2,
      searchBox!.y + searchBox!.height / 2,
    );

    /* Base UI's combobox trigger defers open to rAF while Search opens in an
       effect, so either owner may request last on a zero-gap click. Whichever
       wins, at most one dialog is ever mounted and no closing popup lingers. */
    await expect(page.locator('[role="dialog"][data-open]')).toHaveCount(1);
    await expect(page.locator('[role="dialog"]')).toHaveCount(1);

    /* If the combobox's rAF fired after Search, clicking Search now exercises
       the open-combobox -> Search handoff as well. */
    if ((await page.getByTestId("search-palette").count()) === 0) {
      await page.mouse.click(
        searchBox!.x + searchBox!.width / 2,
        searchBox!.y + searchBox!.height / 2,
      );
      await expect(page.getByTestId("search-palette")).toBeVisible();
      await expect(page.locator('[role="dialog"][data-open]')).toHaveCount(1);
      await expect(page.locator('[role="dialog"]')).toHaveCount(1);
    }

    const stacked = await page.evaluate(
      () => (window as unknown as { __stackedDialogs: string[][] }).__stackedDialogs,
    );
    expect(stacked).toEqual([]);
  });
});

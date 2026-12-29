import {
  composer,
  expect,
  gotoHarness,
  openConfig,
  openConfigSection,
  OWN_VIEWPORT,
  sendButton,
  test,
} from "./desktopTest";

test.describe("first-run install", () => {
  test("adds a backend through the same provider flow after onboarding", async ({
    page,
  }) => {
    await gotoHarness(page, "empty-fleet");
    await page.getByTestId("setup-next").click();
    await page.getByTestId("setup-provider-local").click();
    await page.getByRole("button", { name: "Connect and find models" }).click();
    await page.getByRole("option", { name: "GLM-5.3-Flash-NVFP4" }).click();
    await page.getByTestId("setup-save-inference").click();
    await expect(page.getByTestId("session-screen")).toBeVisible();
    await openConfig(page);
    await page.mouse.move(page.viewportSize()!.width - 30, 100);
    const section = page.getByRole("combobox", { name: "Section", exact: true });
    if (await section.isVisible()) {
      await section.click();
      await page.getByRole("option", { name: /^Providers\b/ }).click();
    } else {
      await page.getByRole("link", { name: /^Providers\b/ }).click();
    }
    await page.getByRole("button", { name: "New backend" }).click();
    await page.getByRole("menuitem", { name: "OpenAI" }).click();
    await expect(page.getByRole("heading", { name: "Set up OpenAI" })).toBeVisible();
    const panel = page.getByTestId("inference-setup-panel");
    const bounds = await panel.boundingBox();
    expect(bounds).not.toBeNull();
    expect(bounds!.x).toBeGreaterThanOrEqual(0);
    expect(bounds!.x + bounds!.width).toBeLessThanOrEqual(page.viewportSize()!.width);
    await expect(page.getByText("Account connected", { exact: true })).toBeVisible();
    await page.getByRole("option", { name: "gpt-5.6-sol", exact: true }).click();
    await page.getByRole("button", { name: "Save backend", exact: true }).click();
    await expect(page.getByRole("button", { name: "New backend" })).toBeVisible();
    await expect(page.getByRole("heading", { name: "Set up OpenAI" })).toHaveCount(0);
  });

  test("creates a local agent, adds inference, and starts a conversation", async ({
    page,
  }) => {
    test.setTimeout(60_000);
    await gotoHarness(page, "empty-fleet");
    await expect(page.getByTestId("setup-screen")).toBeVisible();
    await expect(page.getByRole("heading", { name: "Let’s get set up" })).toBeVisible();

    await expect(page.getByRole("textbox", { name: "Node name" })).toHaveValue("Forge");
    await expect(page.getByRole("combobox", { name: "Tool ceiling" })).toContainText(
      "Read / write",
    );
    await expect(
      page.getByRole("textbox", { name: "Tool root", exact: true }),
    ).toHaveValue("/tmp/gents-bombadil/workspace");
    await page.getByTestId("setup-next").click();
    await expect(
      page.getByRole("heading", { name: "Choose an inference provider" }),
    ).toBeVisible({
      timeout: 15_000,
    });
    await expect(
      page.getByRole("radiogroup", { name: "Inference provider" }),
    ).toBeVisible();
    for (const provider of ["OpenAI", "Anthropic", "Grok", "Local", "OpenRouter"]) {
      await expect(
        page.getByRole("radio", { name: new RegExp(`^${provider}`) }),
      ).toBeVisible();
    }
    await page.getByTestId("setup-provider-local").click();
    await expect(
      page.getByRole("textbox", { name: "Endpoint", exact: true }),
    ).toBeVisible();
    await page.getByRole("button", { name: "Connect and find models" }).click();
    await expect(page.getByRole("heading", { name: "Choose a model" })).toBeVisible({
      timeout: 10_000,
    });
    await expect(page.getByTestId("setup-save-inference")).toHaveCount(0);
    await page.getByRole("option", { name: "GLM-5.3-Flash-NVFP4" }).click();
    await expect(page.getByRole("region", { name: "Model defaults" })).toBeVisible();
    await expect(
      page.getByRole("heading", { name: "Choose an inference provider" }),
    ).toBeVisible();
    await expect(page.getByText(/Gents recommends/)).toHaveCount(0);
    await expect(page.getByTestId("inference-custom-controls")).toHaveCount(0);
    await expect(page.getByLabel("Temperature")).toHaveValue("1");
    await expect(page.getByLabel("Top-p")).toHaveValue("0.95");
    await page.getByTestId("setup-save-inference").click();

    await expect(page.getByRole("heading", { name: "You’re in" })).toHaveCount(0);

    await expect(page.getByTestId("session-screen")).toBeVisible({ timeout: 10_000 });
    await expect(
      page.getByRole("heading", { name: /Start a new chat with Forge/ }),
    ).toBeVisible();

    await composer(page).fill("hello from first-run e2e");
    await expect(sendButton(page)).toBeEnabled();
    await sendButton(page).click();
    await expect(page.getByText(/Bombadil harness response/)).toBeVisible({
      timeout: 10_000,
    });

    await openConfig(page);
    await expect(page.getByText("Local server")).toBeVisible();
    await page.getByRole("button", { name: "Change access…" }).click();
    await page.getByRole("combobox", { name: "Tool ceiling" }).click();
    await page.getByRole("option", { name: "Metatools only" }).click();
    await page.getByRole("button", { name: "Review complete — restart" }).click();
    await expect(page.getByText("meta-only")).toBeVisible();
    await expect(page.getByText("No host path").first()).toBeVisible();
  });

  /* below 900px the providers are hidden by CSS once one is chosen, which a unit
     test can't see: this button is then the only way to choose another */
  test(
    "a narrow window goes back to every provider, to choose another",
    { tag: OWN_VIEWPORT },
    async ({ page }) => {
      await page.setViewportSize({ width: 390, height: 844 });
      await gotoHarness(page, "empty-fleet");
      await page.getByTestId("setup-next").click();
      await page.getByTestId("setup-provider-local").click();
      await expect(
        page.getByRole("textbox", { name: "Endpoint", exact: true }),
      ).toBeVisible();
      const openRouter = page.getByTestId("setup-provider-openrouter");
      await expect(openRouter).toBeHidden();
      await page.getByRole("button", { name: "All providers" }).click();
      await openRouter.click();
      await expect(page.getByLabel("API key", { exact: true })).toBeVisible();
      await expect(openRouter).toBeHidden();
    },
  );
});

test.describe("after first run", () => {
  test("turning off the only backend leaves the app in place", async ({ page }) => {
    await gotoHarness(page);
    await openConfig(page);
    await openConfigSection(page, /Providers/);
    const backend = page.getByRole("switch", { name: "OpenAI Harness is on" });
    await backend.click();
    await expect(
      page.getByRole("switch", { name: /OpenAI Harness is off/ }),
    ).toBeVisible();
    await expect(page.getByTestId("app-shell")).toBeVisible();
    await expect(page.getByTestId("agent-screen")).toBeVisible();
    await expect(page.getByText("Choose an inference provider")).toHaveCount(0);
  });
});

import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { renderIn, testApp } from "./app-fixture";

import type {
  DesktopApiAdapter,
  DesktopClientSnapshot,
} from "@source-inc/gents-desktop-client";
import { SetupScreen } from "@/ui/screens/setup/SetupScreen";
import type { ProviderId } from "@/ui/screens/setup/inferenceSetupForm";
import { createDesktopUiHarness } from "./ui-harness/desktopHarness";

const NODE_DID = "did:key:z6MkBombadilNode";

function setup(
  overrides: Partial<DesktopApiAdapter> = {},
  harness = createDesktopUiHarness({ scenario: "empty-fleet" }),
) {
  const api = {
    ...harness.adapter,
    managedServerStatus: undefined,
    ...overrides,
  } as DesktopApiAdapter;
  for (const name of [
    "codexLogin",
    "claudeLogin",
    "grokLogin",
    "applyConfigComponents",
  ] as const)
    vi.spyOn(api, name);
  const app = testApp({ api, snapshot: null });
  return { api, app };
}

const login = (api: DesktopApiAdapter, provider: ProviderId) =>
  provider === "openai"
    ? api.codexLogin
    : provider === "anthropic"
      ? api.claudeLogin
      : api.grokLogin;

afterEach(() => vi.useRealTimers());

describe("setup provider sign-in", () => {
  it.each(["openai", "anthropic", "grok"] as const)(
    "starts the %s sign-in when its add-backend form opens",
    async (provider) => {
      const { api, app } = setup();
      renderIn(
        app,
        <SetupScreen
          initialStep="inference"
          purpose="add-backend"
          provider={provider}
          nodeDid={NODE_DID}
          onCancel={vi.fn()}
          onDone={vi.fn()}
        />,
      );
      expect(await screen.findByText("Account connected")).toBeVisible();
      expect(login(api, provider)).toHaveBeenCalledTimes(1);
      expect(login(api, provider)).toHaveBeenCalledWith(NODE_DID, null, null);
    },
  );

  it("chooses no provider on first entry, and shows no setup or sign-in for one", async () => {
    const accounts = vi.fn().mockResolvedValue([]);
    const { api, app } = setup({ listProviderAccounts: accounts });
    renderIn(
      app,
      <SetupScreen initialStep="inference" nodeDid={NODE_DID} onDone={vi.fn()} />,
    );
    const choices = await screen.findAllByRole("radio");
    await waitFor(() => expect(accounts).toHaveBeenCalled());
    await accounts.mock.results[0]!.value;

    expect(choices.length).toBeGreaterThan(1);
    for (const choice of choices)
      expect(choice).toHaveAttribute("aria-checked", "false");
    expect(screen.queryByRole("region", { name: /^Set up / })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Sign in" })).not.toBeInTheDocument();
    expect(
      screen.queryByRole("combobox", { name: "Connection method" }),
    ).not.toBeInTheDocument();
    for (const provider of ["openai", "anthropic", "grok"] as const)
      expect(login(api, provider)).not.toHaveBeenCalled();
  });

  it("starts no sign-in until a provider is chosen, then only for that one", async () => {
    const { api, app } = setup();
    renderIn(
      app,
      <SetupScreen initialStep="inference" nodeDid={NODE_DID} onDone={vi.fn()} />,
    );
    const choice = await screen.findByTestId("setup-provider-anthropic");
    expect(screen.queryByRole("button", { name: "Sign in" })).not.toBeInTheDocument();
    expect(api.claudeLogin).not.toHaveBeenCalled();
    expect(api.codexLogin).not.toHaveBeenCalled();

    await userEvent.click(choice);
    expect(await screen.findByText("Account connected")).toBeVisible();
    expect(choice).toHaveAttribute("aria-checked", "true");
    expect(api.claudeLogin).toHaveBeenCalledTimes(1);
    expect(api.codexLogin).not.toHaveBeenCalled();
    expect(api.grokLogin).not.toHaveBeenCalled();
  });

  it.each(["openai", "anthropic"] as const)(
    "shows the setup of %s, once chosen, while its sign-in is under way",
    async (provider) => {
      const { api, app } = setup();
      vi.mocked(login(api, provider)).mockImplementation(() => new Promise(() => {}));
      renderIn(
        app,
        <SetupScreen initialStep="inference" nodeDid={NODE_DID} onDone={vi.fn()} />,
      );
      const choice = await screen.findByTestId(`setup-provider-${provider}`);
      await userEvent.click(choice);
      await waitFor(() => expect(login(api, provider)).toHaveBeenCalledTimes(1));
      expect(choice).toHaveAttribute("aria-checked", "true");
      expect(screen.getByText("Finish signing in in your browser.")).toBeVisible();
      expect(screen.getByRole("button", { name: "Cancel" })).toBeVisible();
    },
  );

  it("starts sign-in when the first listed provider is chosen", async () => {
    const { api, app } = setup();
    renderIn(
      app,
      <SetupScreen initialStep="inference" nodeDid={NODE_DID} onDone={vi.fn()} />,
    );
    await userEvent.click(await screen.findByTestId("setup-provider-openai"));
    expect(await screen.findByText("Account connected")).toBeVisible();
    expect(api.codexLogin).toHaveBeenCalledTimes(1);
  });

  it("keeps a choice made before the account lookup resolves, once", async () => {
    let resolveAccounts: (accounts: []) => void = () => {};
    const { api, app } = setup({
      listProviderAccounts: vi.fn(
        () => new Promise<[]>((resolve) => (resolveAccounts = resolve)),
      ),
      cancelClaudeLogin: vi.fn().mockResolvedValue(undefined),
    });
    let rejectLogin: (cause: Error) => void = () => {};
    vi.mocked(api.claudeLogin).mockImplementation(
      () => new Promise((_, reject) => (rejectLogin = reject)),
    );
    renderIn(
      app,
      <SetupScreen
        initialStep="inference"
        purpose="add-backend"
        provider="anthropic"
        nodeDid={NODE_DID}
        onCancel={vi.fn()}
        onDone={vi.fn()}
      />,
    );
    await userEvent.click(await screen.findByRole("button", { name: "Sign in" }));
    resolveAccounts([]);
    rejectLogin(new Error("Claude sign-in was cancelled"));
    expect(await screen.findByRole("alert")).toHaveTextContent("cancelled");
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Sign in" })).toBeEnabled(),
    );
    expect(api.claudeLogin).toHaveBeenCalledTimes(1);
  });

  it("starts sign-in for the first listed provider chosen during the account lookup", async () => {
    let resolveAccounts: (accounts: []) => void = () => {};
    const { api, app } = setup({
      listProviderAccounts: vi.fn(
        () => new Promise<[]>((resolve) => (resolveAccounts = resolve)),
      ),
    });
    renderIn(
      app,
      <SetupScreen initialStep="inference" nodeDid={NODE_DID} onDone={vi.fn()} />,
    );
    await userEvent.click(await screen.findByTestId("setup-provider-openai"));
    expect(api.codexLogin).not.toHaveBeenCalled();
    resolveAccounts([]);
    expect(await screen.findByText("Account connected")).toBeVisible();
    expect(api.codexLogin).toHaveBeenCalledTimes(1);
  });

  it("starts sign-in when the OAuth connection method is chosen", async () => {
    const harness = createDesktopUiHarness({ scenario: "empty-fleet" });
    const catalog = await harness.adapter.getInferenceSetupCatalog();
    const keyFirst = {
      ...catalog,
      providers: catalog.providers.map((option) => {
        const key = option.authOptions.find((auth) => auth.method === "api_key");
        return option.id === "openai" && key
          ? {
              ...option,
              defaultAuthMethod: key.method,
              defaultEndpoint: key.defaultEndpoint,
            }
          : option;
      }),
    };
    const { api, app } = setup(
      { getInferenceSetupCatalog: vi.fn().mockResolvedValue(keyFirst) },
      harness,
    );
    renderIn(
      app,
      <SetupScreen initialStep="inference" nodeDid={NODE_DID} onDone={vi.fn()} />,
    );
    const user = userEvent.setup();
    const method = () => screen.getByRole("combobox", { name: "Connection method" });
    await user.click(await screen.findByTestId("setup-provider-anthropic"));
    expect(await screen.findByText("Account connected")).toBeVisible();
    await user.click(screen.getByTestId("setup-provider-openai"));
    expect(await screen.findByLabelText("API key")).toBeVisible();
    expect(method()).toHaveTextContent("OpenAI API key");
    expect(screen.queryByRole("button", { name: "Sign in" })).not.toBeInTheDocument();
    expect(api.codexLogin).not.toHaveBeenCalled();
    await user.click(method());
    await user.click(await screen.findByRole("option", { name: "ChatGPT sign-in" }));
    expect(await screen.findByText("Account connected")).toBeVisible();
    expect(api.codexLogin).toHaveBeenCalledTimes(1);
  });

  it("leaves sign-in to a click when the account lookup fails", async () => {
    const { api, app } = setup({
      listProviderAccounts: vi.fn().mockRejectedValue(new Error("runtime not serving")),
    });
    renderIn(
      app,
      <SetupScreen
        initialStep="inference"
        purpose="add-backend"
        provider="anthropic"
        nodeDid={NODE_DID}
        onCancel={vi.fn()}
        onDone={vi.fn()}
      />,
    );
    await userEvent.click(await screen.findByRole("button", { name: "Sign in" }));
    expect(await screen.findByText("Account connected")).toBeVisible();
    expect(api.claudeLogin).toHaveBeenCalledTimes(1);
  });

  it("does not sign in again to a provider that is already connected", async () => {
    const { api, app } = setup({
      listProviderAccounts: vi.fn().mockResolvedValue([
        {
          credentialId: "credential-claude",
          nodeDid: NODE_DID,
          provider: "claude-subscription",
          accountId: null,
          planType: null,
          accessTokenExpiresAt: "2099-01-01T00:00:00Z",
          lastRefresh: null,
          enabled: true,
          pendingSave: false,
        },
      ]),
    });
    renderIn(
      app,
      <SetupScreen
        initialStep="inference"
        purpose="add-backend"
        provider="anthropic"
        nodeDid={NODE_DID}
        onCancel={vi.fn()}
        onDone={vi.fn()}
      />,
    );
    expect(await screen.findByLabelText("Account label")).toBeVisible();
    expect(screen.getByRole("button", { name: "Sign in" })).toBeVisible();
    expect(screen.queryByText("Account connected")).not.toBeInTheDocument();
    expect(api.claudeLogin).not.toHaveBeenCalled();
  });
});

describe("a connected account in setup", () => {
  const claude = (enabled = true) => ({
    credentialId: "credential-claude",
    nodeDid: NODE_DID,
    provider: "claude-subscription",
    accountId: "me@example.com",
    planType: null,
    accessTokenExpiresAt: "2099-01-01T00:00:00Z",
    lastRefresh: null,
    enabled,
    pendingSave: false,
  });
  const openConnected = async (overrides: Partial<DesktopApiAdapter> = {}) => {
    const setUp = setup({
      listProviderAccounts: vi.fn().mockResolvedValue([claude()]),
      ...overrides,
    });
    renderIn(
      setUp.app,
      <SetupScreen initialStep="inference" nodeDid={NODE_DID} onDone={vi.fn()} />,
    );
    await userEvent.click(await screen.findByTestId("setup-provider-anthropic"));
    expect(await screen.findByText("Connected as me@example.com")).toBeVisible();
    return setUp;
  };

  it("can set the account aside to sign in with another", async () => {
    const { api } = await openConnected();
    await userEvent.click(screen.getByRole("button", { name: "Use another account" }));
    expect(await screen.findByRole("button", { name: "Sign in" })).toBeVisible();
    expect(screen.queryByText("Connected as me@example.com")).not.toBeInTheDocument();
    expect(api.claudeLogin).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() => expect(api.claudeLogin).toHaveBeenCalledTimes(1));
  });

  it("finds models through the account signed in after the first was set aside", async () => {
    const harness = createDesktopUiHarness({ scenario: "empty-fleet" });
    const discover = vi.fn(
      harness.adapter.discoverInferenceModels.bind(harness.adapter),
    );
    const work = {
      ...claude(),
      credentialId: "credential-work",
      accountId: "work@example.com",
      accountRef: "acct-2",
      label: "Work",
    };
    const accounts = vi.fn().mockResolvedValue([claude()]);
    const { app } = setup(
      {
        listProviderAccounts: accounts,
        discoverInferenceModels: discover,
        claudeLogin: vi.fn().mockResolvedValue({
          docId: "credential-doc",
          credentialId: "credential-work",
          nodeDid: NODE_DID,
          provider: "claude-subscription",
          accountId: "work@example.com",
          chatgptPlanType: null,
          isFedramp: false,
          accessTokenExpiresAt: "2099-01-01T00:00:00Z",
          enabled: true,
          signIn: { result: "added", label: "Work", accountRef: "acct-2", hint: null },
        }),
      },
      harness,
    );
    renderIn(
      app,
      <SetupScreen initialStep="inference" nodeDid={NODE_DID} onDone={vi.fn()} />,
    );
    await userEvent.click(await screen.findByTestId("setup-provider-anthropic"));
    expect(await screen.findByText("Connected as me@example.com")).toBeVisible();
    await userEvent.click(screen.getByRole("button", { name: "Use another account" }));
    accounts.mockResolvedValue([claude(), work]);
    await userEvent.click(await screen.findByRole("button", { name: "Sign in" }));
    await waitFor(() =>
      expect(discover).toHaveBeenLastCalledWith(
        expect.objectContaining({ accountRef: "acct-2" }),
      ),
    );
    expect(
      screen.queryByRole("button", { name: /find models/i }),
    ).not.toBeInTheDocument();
  });
});

describe("the provider catalog", () => {
  it("offers to read the catalog again after a failed read, and then goes on", async () => {
    const harness = createDesktopUiHarness({ scenario: "empty-fleet" });
    const read = harness.adapter.getInferenceSetupCatalog.bind(harness.adapter);
    const { app } = setup(
      {
        getInferenceSetupCatalog: vi
          .fn()
          .mockRejectedValueOnce(new Error("catalog offline"))
          .mockImplementation(read),
      },
      harness,
    );
    renderIn(
      app,
      <SetupScreen
        initialStep="inference"
        purpose="add-backend"
        provider="anthropic"
        nodeDid={NODE_DID}
        onCancel={vi.fn()}
        onDone={vi.fn()}
      />,
    );
    expect(await screen.findByRole("alert")).toHaveTextContent("catalog offline");
    expect(screen.queryByText("Loading provider options…")).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("Account connected")).toBeVisible();
  });
});

describe.each(["onboarding", "add-backend"] as const)("%s API-key setup", (purpose) => {
  it.each([
    {
      provider: "anthropic" as const,
      subscription: "claude-subscription",
      signIn: "Claude sign-in",
      keyOption: "Anthropic API key",
      endpoint: "https://api.anthropic.com/v1",
      kind: "AnthropicApiKey",
      wire: null,
      model: "claude-sonnet-5",
    },
    {
      provider: "grok" as const,
      subscription: "xai-oauth",
      signIn: "Grok sign-in",
      keyOption: "xAI API key",
      endpoint: "https://api.x.ai/v1",
      kind: "OpenAiCompatible",
      wire: "responses",
      model: "grok-4.6",
    },
  ])(
    "discovers and saves $keyOption without the subscription account",
    async (choice) => {
      const harness = createDesktopUiHarness({ scenario: "empty-fleet" });
      const initialized = await harness.adapter.initLocalStandardRuntime({
        label: "Forge",
        dangerouslyOverwrite: false,
        reset: false,
      });
      const discover = vi.fn(
        harness.adapter.discoverInferenceModels.bind(harness.adapter),
      );
      const { api, app } = setup(
        {
          discoverInferenceModels: discover,
          listProviderAccounts: vi.fn().mockResolvedValue([
            {
              credentialId: "credential-work",
              nodeDid: initialized.nodeDid,
              provider: choice.subscription,
              accountId: "work@example.com",
              accountRef: "acct-work",
              planType: null,
              accessTokenExpiresAt: "2099-01-01T00:00:00Z",
              lastRefresh: null,
              enabled: true,
              pendingSave: false,
            },
          ]),
        },
        harness,
      );
      const onDone = vi.fn();
      renderIn(
        app,
        <SetupScreen
          initialStep="inference"
          purpose={purpose}
          provider={choice.provider}
          nodeDid={initialized.nodeDid}
          onCancel={vi.fn()}
          onDone={onDone}
        />,
      );
      const user = userEvent.setup();
      if (purpose === "onboarding") {
        expect(await screen.findByText("Connected as work@example.com")).toBeVisible();
        expect(
          screen.queryByRole("combobox", { name: "Connection method" }),
        ).not.toBeInTheDocument();
        await user.click(screen.getByRole("button", { name: "Use another account" }));
      }
      const method = await screen.findByRole("combobox", { name: "Connection method" });
      expect(method).toHaveTextContent(choice.signIn);
      await user.click(method);
      await user.click(await screen.findByRole("option", { name: choice.keyOption }));
      expect(screen.getByLabelText("Endpoint")).toHaveValue(choice.endpoint);
      expect(screen.queryByText(/Connected as/)).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Sign in" })).not.toBeInTheDocument();
      const connect = screen.getByRole("button", { name: "Connect and find models" });
      expect(connect).toBeDisabled();
      await user.type(screen.getByLabelText("API key"), "test-api-key");
      await user.click(connect);
      await user.click(await screen.findByRole("option", { name: choice.model }));
      const profileName = screen.getByLabelText("Profile name");
      expect((profileName as HTMLInputElement).value).toContain(choice.model);
      await user.clear(profileName);
      await user.type(profileName, `Profile ${choice.model}`);
      expect(discover).toHaveBeenCalledWith(
        expect.objectContaining({
          nodeDid: initialized.nodeDid,
          provider: choice.provider,
          authMethod: "api_key",
          endpoint: choice.endpoint,
          apiKey: "test-api-key",
          accountRef: null,
        }),
      );
      await user.click(screen.getByTestId("setup-save-inference"));
      await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
      expect(api.applyConfigComponents).toHaveBeenCalledTimes(1);
      expect(api.applyConfigComponents).toHaveBeenCalledWith({
        document: expect.objectContaining({
          inference_backends: [
            expect.objectContaining({
              provider_kind: choice.kind,
              openai_wire_api: choice.wire,
              endpoint: choice.endpoint,
              auth: { kind: "api_key", key: "test-api-key" },
            }),
          ],
          inference_profiles: [
            expect.objectContaining({
              display_name: `Profile ${choice.model}`,
              model_name: choice.model,
            }),
          ],
        }),
      });
      expect(api.codexLogin).not.toHaveBeenCalled();
      expect(api.claudeLogin).not.toHaveBeenCalled();
      expect(api.grokLogin).not.toHaveBeenCalled();
      expect(
        screen.queryByText(/test-api-key|credential-work|acct-work/),
      ).not.toBeInTheDocument();
    },
  );
});

describe("add another account", () => {
  const KIND = {
    openai: "chatgpt-codex",
    anthropic: "claude-subscription",
    grok: "xai-oauth",
  } as const;
  const stored = (provider: string) => ({
    credentialId: "credential-personal",
    nodeDid: NODE_DID,
    provider,
    accountId: null,
    planType: null,
    accessTokenExpiresAt: "2099-01-01T00:00:00Z",
    lastRefresh: null,
    enabled: true,
    pendingSave: false,
    accountRef: null,
    label: "Personal",
  });
  const signedIn = (
    result: string,
    hint: string | null = null,
    accountRef: string | null = "acct-2",
  ) =>
    vi.fn().mockResolvedValue({
      docId: "credential-doc",
      credentialId: "credential-work",
      nodeDid: NODE_DID,
      provider: "claude-subscription",
      accountId: null,
      chatgptPlanType: null,
      isFedramp: false,
      accessTokenExpiresAt: "2099-01-01T00:00:00Z",
      enabled: true,
      signIn: { result, label: "Work", accountRef, hint },
    });
  function addForm(
    provider: keyof typeof KIND,
    overrides: Partial<DesktopApiAdapter> = {},
  ) {
    const { api, app } = setup({
      listProviderAccounts: vi.fn().mockResolvedValue([stored(KIND[provider])]),
      ...overrides,
    });
    const onDone = vi.fn();
    renderIn(
      app,
      <SetupScreen
        initialStep="inference"
        purpose="add-backend"
        provider={provider}
        nodeDid={NODE_DID}
        onCancel={vi.fn()}
        onDone={onDone}
      />,
    );
    return { api, onDone };
  }

  it("signs a labelled account in once and closes when it was added", async () => {
    const { api, onDone } = addForm("anthropic", { claudeLogin: signedIn("added") });
    const user = userEvent.setup();
    await user.type(await screen.findByLabelText("Account label"), "Work");
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
    expect(api.claudeLogin).toHaveBeenCalledTimes(1);
    expect(api.claudeLogin).toHaveBeenCalledWith(NODE_DID, null, "Work");
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
  });

  it("resumes model discovery with a saved Claude sign-in without opening the browser again", async () => {
    const harness = createDesktopUiHarness({ scenario: "empty-fleet" });
    const discoverInferenceModels = vi.fn(
      harness.adapter.discoverInferenceModels.bind(harness.adapter),
    );
    const { api } = addForm("anthropic", { discoverInferenceModels });
    const user = userEvent.setup();
    await user.click(
      await screen.findByRole("button", { name: "Use saved account: Personal" }),
    );
    expect(await screen.findByText("Connected as Personal")).toBeVisible();
    await waitFor(() => expect(discoverInferenceModels).toHaveBeenCalledTimes(1));
    expect(discoverInferenceModels).toHaveBeenCalledWith(
      expect.objectContaining({
        nodeDid: NODE_DID,
        authMethod: "claude_oauth",
        accountRef: null,
      }),
    );
    expect(
      await screen.findByRole("region", { name: "Model selection" }),
    ).toBeVisible();
    await user.click(screen.getByRole("option", { name: "claude-sonnet-5" }));
    expect(screen.getByRole("button", { name: "Change model" })).toBeEnabled();
    expect(api.claudeLogin).not.toHaveBeenCalled();
  });

  it("draws the hint after a refreshed sign-in and stays open", async () => {
    const hint = "Signed in to Work again. To add another account, sign out first.";
    const { onDone } = addForm("anthropic", {
      claudeLogin: signedIn("refreshed", hint),
    });
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Sign in" }));
    expect(await screen.findByText(hint)).toBeVisible();
    expect(onDone).not.toHaveBeenCalled();
  });

  it("keeps Sign in offered after a sign-in refreshes the original account", async () => {
    const hint = "This is the account already stored as Personal.";
    const { api, onDone } = addForm("anthropic", {
      claudeLogin: signedIn("refreshed", hint, null),
    });
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Sign in" }));
    expect(await screen.findByText(hint)).toBeVisible();
    expect(screen.queryByText("Account connected")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Sign in" })).toBeVisible();
    expect(onDone).not.toHaveBeenCalled();
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
  });

  it("says no account was added when a refresh has no hint", async () => {
    const { api, onDone } = addForm("anthropic", {
      claudeLogin: signedIn("refreshed", null, null),
    });
    await userEvent.click(await screen.findByRole("button", { name: "Sign in" }));
    expect(
      await screen.findByText(
        "This sign-in refreshed the account stored as Work. No account was added.",
      ),
    ).toBeVisible();
    expect(screen.getByRole("button", { name: "Sign in" })).toBeVisible();
    expect(onDone).not.toHaveBeenCalled();
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
  });

  it("closes after Retry save stores an added account", async () => {
    const work = {
      ...stored(KIND.anthropic),
      credentialId: "credential-work",
      label: "Work",
    };
    const { api, onDone } = addForm("anthropic", {
      listProviderAccounts: vi
        .fn()
        .mockResolvedValue([stored(KIND.anthropic), { ...work, pendingSave: true }]),
      retrySaveProviderAccount: vi
        .fn()
        .mockResolvedValue({ ...work, accountRef: "acct-2" }),
    });
    await userEvent.click(await screen.findByRole("button", { name: "Retry save" }));
    await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
    expect(api.retrySaveProviderAccount).toHaveBeenCalledWith(
      NODE_DID,
      "claude-subscription",
    );
    expect(screen.queryByText("Account connected")).not.toBeInTheDocument();
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
  });

  it("keeps Sign in offered after Retry save refreshes the original account", async () => {
    const personal = stored(KIND.anthropic);
    const { api, onDone } = addForm("anthropic", {
      listProviderAccounts: vi
        .fn()
        .mockResolvedValue([personal, { ...personal, pendingSave: true }]),
      retrySaveProviderAccount: vi.fn().mockResolvedValue(personal),
    });
    await userEvent.click(await screen.findByRole("button", { name: "Retry save" }));
    expect(
      await screen.findByText(
        "This sign-in refreshed the account stored as Personal. No account was added.",
      ),
    ).toBeVisible();
    expect(screen.queryByText("Account connected")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Sign in" })).toBeVisible();
    expect(
      screen.queryByRole("button", { name: "Retry save" }),
    ).not.toBeInTheDocument();
    expect(onDone).not.toHaveBeenCalled();
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
  });

  it("offers no Cancel while Retry save runs: Cancel stops a sign-in", async () => {
    let finish: (value: unknown) => void = () => {};
    const work = {
      ...stored(KIND.anthropic),
      credentialId: "credential-work",
      label: "Work",
    };
    const { api } = addForm("anthropic", {
      listProviderAccounts: vi
        .fn()
        .mockResolvedValue([stored(KIND.anthropic), { ...work, pendingSave: true }]),
      retrySaveProviderAccount: vi.fn(
        () => new Promise((resolve) => (finish = resolve)),
      ) as DesktopApiAdapter["retrySaveProviderAccount"],
      cancelClaudeLogin: vi.fn(),
    });
    await userEvent.click(await screen.findByRole("button", { name: "Retry save" }));
    expect(await screen.findByRole("button", { name: /Saving…/ })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
    expect(screen.queryByText("Waiting…")).toBeNull();
    finish({ ...work, accountRef: "acct-2" });
    await waitFor(() => expect(api.retrySaveProviderAccount).toHaveBeenCalledOnce());
    expect(api.cancelClaudeLogin).not.toHaveBeenCalled();
  });

  it("refuses a label another account of the provider shows", async () => {
    const { api } = addForm("anthropic", { claudeLogin: signedIn("added") });
    const user = userEvent.setup();
    await user.type(await screen.findByLabelText("Account label"), " Personal ");
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Personal");
    expect(api.claudeLogin).not.toHaveBeenCalled();
  });

  it.each(["openai", "anthropic", "grok"] as const)(
    "adds another %s account",
    async (provider) => {
      const name =
        provider === "openai"
          ? "codexLogin"
          : provider === "anthropic"
            ? "claudeLogin"
            : "grokLogin";
      const { api, onDone } = addForm(provider, { [name]: signedIn("added") });
      await userEvent.click(await screen.findByRole("button", { name: "Sign in" }));
      await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
      expect(login(api, provider)).toHaveBeenCalledWith(NODE_DID, null, null);
      expect(api.applyConfigComponents).not.toHaveBeenCalled();
    },
  );
});

describe("choosing a model in setup", () => {
  /* a node that is up, with `provider` chosen */
  async function choose(provider: ProviderId) {
    const harness = createDesktopUiHarness({ scenario: "empty-fleet" });
    const { nodeDid } = await harness.adapter.initLocalStandardRuntime({
      label: "Forge",
      dangerouslyOverwrite: false,
      reset: false,
    });
    const { api, app } = setup({}, harness);
    const onDone = vi.fn();
    renderIn(
      app,
      <SetupScreen initialStep="inference" nodeDid={nodeDid} onDone={onDone} />,
    );
    const user = userEvent.setup();
    await user.click(await screen.findByTestId(`setup-provider-${provider}`));
    return { api, onDone, user };
  }
  const connect = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(screen.getByRole("button", { name: "Connect and find models" }));
    await user.click(
      await screen.findByRole("option", { name: "GLM-5.3-Flash-NVFP4" }),
    );
  };
  const savedProfile = (api: DesktopApiAdapter) =>
    vi.mocked(api.applyConfigComponents).mock.calls.at(-1)![0].document
      .inference_profiles?.[0];

  it("starts a Claude model at its own token limits and saves the effort chosen", async () => {
    const { api, onDone, user } = await choose("anthropic");
    await user.click(await screen.findByRole("option", { name: "claude-sonnet-5" }));
    expect(screen.getByTestId("inference-settings-later")).toHaveTextContent(
      "Reasoning effort high",
    );
    expect(screen.queryByRole("combobox", { name: "Reasoning effort" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Advanced settings" }));
    await user.click(screen.getByRole("combobox", { name: "Reasoning effort" }));
    await user.click(await screen.findByRole("option", { name: "xhigh" }));
    expect(screen.getByLabelText("Context window")).toHaveValue(1_000_000);
    expect(screen.getByLabelText("Max output tokens")).toHaveValue(64_000);
    await user.click(screen.getByTestId("setup-save-inference"));
    await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
    expect(savedProfile(api)).toMatchObject({
      model_name: "claude-sonnet-5",
      reasoning_effort: "xhigh",
      context_window: 1_000_000,
      max_output_tokens: 64_000,
    });
  });

  it("refuses a Codex context window past the model's limit, and saves one at it", async () => {
    const { api, onDone, user } = await choose("openai");
    const sol = () => screen.findByRole("option", { name: "gpt-5.6-sol" });
    await user.click(await sol());
    expect(screen.queryByRole("listbox", { name: "Advertised models" })).toBeNull();
    expect(
      screen.queryByRole("textbox", { name: "Search advertised models" }),
    ).toBeNull();
    await user.click(screen.getByRole("button", { name: "Advanced settings" }));
    await user.click(screen.getByRole("combobox", { name: "Reasoning effort" }));
    await user.click(await screen.findByRole("option", { name: "high" }));
    expect(screen.getByRole("region", { name: "Model selection" })).toHaveTextContent(
      "max output set by the provider",
    );
    await user.click(screen.getByRole("button", { name: "Change model" }));
    expect(screen.getByRole("listbox", { name: "Advertised models" })).toBeVisible();
    await user.click(await sol());
    await user.click(screen.getByRole("button", { name: "Advanced settings" }));
    const context = screen.getByLabelText(/Context window/);
    expect(context).toHaveValue(272_000);
    expect(context).toHaveAttribute("max", "872000");
    await user.clear(context);
    await user.type(context, "872001");
    await user.click(screen.getByTestId("setup-save-inference"));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Context window must be between 1 and 872000",
    );
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
    expect(onDone).not.toHaveBeenCalled();
    await user.clear(context);
    await user.type(context, "872000");
    await user.click(screen.getByTestId("setup-save-inference"));
    await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
    expect(savedProfile(api)).toMatchObject({
      model_name: "gpt-5.6-sol",
      context_window: 872_000,
    });
  });

  it("drops the model and its defaults when another provider is chosen", async () => {
    const { user } = await choose("local");
    await connect(user);
    expect(screen.getByRole("region", { name: "Model defaults" })).toBeVisible();
    await user.click(screen.getByTestId("setup-provider-openrouter"));
    expect(screen.queryByRole("region", { name: "Model defaults" })).toBeNull();
    expect(screen.getByLabelText("API key")).toBeVisible();
    expect(
      screen.getByRole("button", { name: "Connect and find models" }),
    ).toBeDisabled();
    await user.click(screen.getByTestId("setup-provider-local"));
    expect(screen.getByRole("textbox", { name: "Endpoint" })).toBeVisible();
    expect(screen.queryByRole("heading", { name: "Choose a model" })).toBeNull();
    expect(screen.queryByTestId("setup-save-inference")).toBeNull();
  });

  it("keeps the model chosen when a save fails, and saves it on the next try", async () => {
    const { api, onDone, user } = await choose("local");
    vi.mocked(api.applyConfigComponents).mockRejectedValueOnce(
      new Error("The agent could not save inference. Please retry."),
    );
    await connect(user);
    await user.click(screen.getByTestId("setup-save-inference"));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "The agent could not save inference",
    );
    expect(onDone).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Change model" })).toBeVisible();
    await user.click(screen.getByTestId("setup-save-inference"));
    await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
  });
});

describe("setup save", () => {
  it("completes on the first click when readiness arrives after five seconds", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let appliedAt: number | null = null;
    const harness = createDesktopUiHarness({ scenario: "empty-fleet" });
    const initialized = await harness.adapter.initLocalStandardRuntime({
      label: "Forge",
      dangerouslyOverwrite: false,
      reset: false,
    });
    const { api, app } = setup(
      {
        async applyConfigComponents(request) {
          appliedAt = Date.now();
          return harness.adapter.applyConfigComponents(request);
        },
        async fetchDesktopSnapshot(): Promise<DesktopClientSnapshot> {
          const snapshot = await harness.adapter.fetchDesktopSnapshot();
          if (appliedAt === null || Date.now() - appliedAt >= 6_000) return snapshot;
          return {
            ...snapshot,
            client: snapshot.client && {
              ...snapshot.client,
              deployments: snapshot.client.deployments.map((deployment) => ({
                ...deployment,
                nodeReadiness: {
                  ...deployment.nodeReadiness,
                  agents: deployment.nodeReadiness.agents.map((agent) => ({
                    state: "unavailable" as const,
                    agentDid: agent.agentDid,
                    reason: "backend_disabled" as const,
                  })),
                },
              })),
            },
          };
        },
      },
      harness,
    );
    const onDone = vi.fn();
    renderIn(
      app,
      <SetupScreen
        initialStep="inference"
        nodeDid={initialized.nodeDid}
        onDone={onDone}
      />,
    );
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
    await user.click(await screen.findByTestId("setup-provider-local"));
    await user.click(screen.getByRole("button", { name: "Connect and find models" }));
    await user.click(
      await screen.findByRole("option", { name: "GLM-5.3-Flash-NVFP4" }),
    );
    await user.click(screen.getByTestId("setup-save-inference"));

    await vi.advanceTimersByTimeAsync(7_000);
    await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
    expect(api.applyConfigComponents).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });
});

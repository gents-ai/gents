import { StrictMode } from "react";
import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { DesktopApp } from "@/hooks/desktopApp";
import { publish, renderIn, testApp } from "./app-fixture";
import { deferred } from "./deferred";

import {
  BridgeInvokeError,
  type InferenceDiscoveryRequest,
  type ManagedServerStatus,
} from "@source-inc/gents-desktop-client";
import { setupErrorMessage } from "@/lib/setupErrors";
import { SetupScreen } from "@/ui/screens/setup/SetupScreen";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";
import { createDesktopUiHarness } from "./ui-harness/desktopHarness";

const CONNECTED = /^(Account connected|Connected as )/;

type MockApi = Record<string, ReturnType<typeof vi.fn>>;

const NODE_DID = deployment.nodeDid;
const RAW_FAILURE =
  "storing Claude credential: posting GraphQL mutation to http://127.0.0.1:9191/api/v0/graphql";

function status(overrides: Partial<ManagedServerStatus> = {}): ManagedServerStatus {
  return {
    state: "stopped",
    autoStart: true,
    nodeName: "Local Agent",
    nodeDid: NODE_DID,
    graphql: null,
    effectiveToolCeiling: "readwrite",
    effectiveToolRoot: "/tmp/work",
    suggestedToolRoot: "/tmp",
    pairingReady: false,
    error: null,
    ...overrides,
  } as ManagedServerStatus;
}

const claudeCatalog = {
  contractVersion: 1,
  defaultsVersion: "test",
  executionDefaults: {},
  providers: [
    {
      id: "anthropic",
      displayName: "Anthropic",
      description: "Claude subscription",
      authMethods: ["claude_oauth"],
      authOptions: [
        {
          method: "claude_oauth",
          displayName: "Claude sign-in",
          defaultEndpoint: "https://api.anthropic.com",
        },
      ],
      defaultAuthMethod: "claude_oauth",
      defaultEndpoint: "https://api.anthropic.com",
    },
  ],
};

const account = {
  credentialId: `claude-subscription:${NODE_DID}`,
  nodeDid: NODE_DID,
  provider: "claude-subscription",
  accountId: "acct-1",
  planType: null,
  accessTokenExpiresAt: "2099-01-01T00:00:00Z",
  lastRefresh: null,
  enabled: true,
  pendingSave: false,
  accountRef: null,
};

const NOT_SAVED = new BridgeInvokeError({
  code: "credentialNotSaved",
  message:
    "You are signed in to Claude, but Gents could not save the sign-in to the agent. Make sure the agent is running, then retry saving.",
  retryable: true,
  endpoint: null,
});

function holdFailedSignIn(api: MockApi) {
  let held = false;
  api.listProviderAccounts.mockImplementation(async () =>
    held ? [{ ...account, pendingSave: true }] : [],
  );
  api.claudeLogin.mockImplementation(async () => {
    held = true;
    throw NOT_SAVED;
  });
  api.retrySaveProviderAccount.mockImplementation(async () => {
    held = false;
    return account;
  });
}

function harness() {
  const desktopUi = createDesktopUiHarness({ scenario: "empty-fleet" });
  const api: MockApi = {
    getInferenceSetupCatalog: vi.fn().mockResolvedValue(claudeCatalog),
    listProviderAccounts: vi.fn().mockResolvedValue([]),
    fetchDesktopSnapshot: vi.fn().mockResolvedValue({
      bootstrap,
      client: { deployments: [deployment] },
    }),
    managedServerStatus: vi.fn(),
    startManagedServer: vi.fn(),
    claudeLogin: vi.fn(),
    cancelClaudeLogin: vi.fn().mockResolvedValue(undefined),
    retrySaveProviderAccount: vi.fn(),
    discoverInferenceModels: vi.fn((request: InferenceDiscoveryRequest) =>
      desktopUi.adapter.discoverInferenceModels(request),
    ),
  };
  const app = testApp({
    api,
    snapshot: { bootstrap, client: { deployments: [deployment] } },
  });
  return { api, app };
}

const providerChoice = () => screen.findByTestId("setup-provider-anthropic");

const unfinished = () => new Promise<never>(() => {});

function reenter(app: DesktopApp) {
  return renderIn(app, <SetupScreen initialStep="inference" onDone={vi.fn()} />);
}

beforeEach(() => vi.clearAllMocks());

describe("setup re-entry at the provider step", () => {
  it("starts the stopped managed runtime and waits for readiness before sign-in", async () => {
    const { api, app } = harness();
    let started = false;
    api.managedServerStatus.mockImplementation(async () =>
      started ? status({ state: "running", pairingReady: true }) : status(),
    );
    api.startManagedServer.mockImplementation(async () => {
      started = true;
      return status({ state: "running" });
    });
    api.claudeLogin.mockImplementation(unfinished);
    reenter(app);

    const choice = await providerChoice();
    expect(api.startManagedServer).toHaveBeenCalledTimes(1);
    expect(api.startManagedServer).toHaveBeenCalledWith("Local Agent");
    expect(choice).toHaveAttribute("aria-checked", "false");
    expect(screen.queryByRole("button", { name: "Sign in" })).not.toBeInTheDocument();
    expect(api.claudeLogin).not.toHaveBeenCalled();

    await userEvent.click(choice);
    await waitFor(() => expect(api.claudeLogin).toHaveBeenCalledTimes(1));
    expect(api.startManagedServer).toHaveBeenCalledTimes(1);
  });

  it("starts the stopped runtime once under StrictMode's second mount", async () => {
    const { api, app } = harness();
    let started = false;
    api.managedServerStatus.mockImplementation(async () =>
      started ? status({ state: "running", pairingReady: true }) : status(),
    );
    api.startManagedServer.mockImplementation(async () => {
      started = true;
      return status({ state: "running", pairingReady: true });
    });
    renderIn(
      app,
      <StrictMode>
        <SetupScreen initialStep="inference" onDone={vi.fn()} />
      </StrictMode>,
    );

    expect(await providerChoice()).toBeVisible();
    expect(api.startManagedServer).toHaveBeenCalledTimes(1);
  });

  it("shows macOS approval guidance on re-entry and continues once Gents is allowed", async () => {
    const { api, app } = harness();
    api.openManagedServerLoginItems = vi.fn().mockResolvedValue(undefined);
    let approved = false;
    api.managedServerStatus.mockImplementation(async () =>
      approved
        ? status({ state: "running", pairingReady: true })
        : status({ state: "stopped", approvalRequired: true }),
    );
    reenter(app);

    const wait = await screen.findByTestId("setup-managed-server-wait");
    expect(wait).toHaveTextContent("Login Items & Extensions");
    await userEvent.click(screen.getByTestId("setup-open-login-items"));
    expect(api.openManagedServerLoginItems).toHaveBeenCalledOnce();

    approved = true;
    expect(
      await screen.findByTestId("setup-provider-anthropic", {}, { timeout: 3_000 }),
    ).toBeVisible();
    expect(api.startManagedServer).not.toHaveBeenCalled();
  });

  it("waits past the pairing bound for a runtime that is still booting", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const { api, app } = harness();
      let booting = true;
      api.managedServerStatus.mockImplementation(async () =>
        booting
          ? status({ state: "starting" })
          : status({ state: "running", pairingReady: true }),
      );
      reenter(app);
      await screen.findByTestId("setup-managed-server-wait");
      await vi.advanceTimersByTimeAsync(45_000);
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
      expect(screen.getByTestId("setup-managed-server-wait")).toHaveTextContent(
        "has not reported ready",
      );
      booting = false;
      await vi.advanceTimersByTimeAsync(2_000);
      expect(await providerChoice()).toBeVisible();
      expect(api.startManagedServer).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not restart a runtime that is already serving", async () => {
    const { api, app } = harness();
    api.managedServerStatus.mockResolvedValue(
      status({ state: "running", pairingReady: true }),
    );
    reenter(app);
    expect(await providerChoice()).toBeVisible();
    expect(api.startManagedServer).not.toHaveBeenCalled();
  });

  it("refuses to offer OAuth when the runtime cannot be started, without leaking internals", async () => {
    const { api, app } = harness();
    api.managedServerStatus.mockResolvedValue(status({ state: "failed" }));
    api.startManagedServer.mockRejectedValue(new Error(RAW_FAILURE));
    api.claudeLogin.mockImplementation(unfinished);
    reenter(app);

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(/local node is not running/i);
    expect(alert.textContent).not.toMatch(/http|graphql|127\.0\.0\.1/i);
    expect(screen.queryByTestId("setup-provider-anthropic")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Sign in" })).not.toBeInTheDocument();
    expect(api.claudeLogin).not.toHaveBeenCalled();

    api.startManagedServer.mockResolvedValue(status({ state: "running" }));
    api.managedServerStatus
      .mockResolvedValueOnce(status({ state: "stopped" }))
      .mockResolvedValue(status({ state: "running", pairingReady: true }));
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Try again" }));
    const choice = await providerChoice();
    expect(api.claudeLogin).not.toHaveBeenCalled();
    await user.click(choice);
    await waitFor(() => expect(api.claudeLogin).toHaveBeenCalledTimes(1));
  });

  it("shows the bridge's reason when starting the runtime fails", async () => {
    const { api, app } = harness();
    api.managedServerStatus.mockResolvedValue(status({ state: "stopped" }));
    api.startManagedServer.mockRejectedValue(
      new Error(
        "the native Gents service keeps exiting before it publishes runtime readiness: it exited with code 78 (restarted 3 times)",
      ),
    );
    reenter(app);
    expect(await screen.findByRole("alert")).toHaveTextContent("exited with code 78");
  });

  it("keeps a completed sign-in whose save failed and retries the save without OAuth", async () => {
    const { api, app } = harness();
    api.managedServerStatus.mockResolvedValue(
      status({ state: "running", pairingReady: true }),
    );
    holdFailedSignIn(api);
    reenter(app);
    const user = userEvent.setup();

    await user.click(await providerChoice());
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "You are signed in to Claude",
    );
    await user.click(await screen.findByRole("button", { name: "Retry save" }));

    expect(await screen.findByText(CONNECTED)).toBeVisible();
    expect(api.retrySaveProviderAccount).toHaveBeenCalledWith(
      NODE_DID,
      "claude-subscription",
    );
    expect(api.claudeLogin).toHaveBeenCalledTimes(1);
    expect(
      screen.queryByRole("button", { name: "Retry save" }),
    ).not.toBeInTheDocument();
    expect(
      await screen.findByRole("option", { name: "claude-sonnet-5" }),
    ).toBeVisible();
    expect(api.discoverInferenceModels).toHaveBeenCalledTimes(1);
    expect(api.discoverInferenceModels).toHaveBeenCalledWith(
      expect.objectContaining({
        nodeDid: NODE_DID,
        provider: "anthropic",
        authMethod: "claude_oauth",
      }),
    );
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /find models/i }),
    ).not.toBeInTheDocument();
  });

  it("keeps the chosen model when the reopened provider is chosen again", async () => {
    const { api, app } = harness();
    api.managedServerStatus.mockResolvedValue(
      status({ state: "running", pairingReady: true }),
    );
    api.listProviderAccounts.mockResolvedValue([account]);
    reenter(app);
    const user = userEvent.setup();

    await user.click(await screen.findByRole("option", { name: "claude-sonnet-5" }));
    expect(await screen.findByRole("button", { name: "Change model" })).toBeVisible();
    const choice = await providerChoice();
    expect(choice).toHaveAttribute("aria-checked", "true");
    await user.click(choice);

    expect(screen.getByRole("button", { name: "Change model" })).toBeVisible();
    expect(screen.getByRole("region", { name: "Model defaults" })).toBeVisible();
    expect(api.discoverInferenceModels).toHaveBeenCalledTimes(1);
    expect(api.claudeLogin).not.toHaveBeenCalled();
  });

  it("offers Retry save again after leaving and re-entering setup", async () => {
    const { api, app } = harness();
    api.managedServerStatus.mockResolvedValue(
      status({ state: "running", pairingReady: true }),
    );
    holdFailedSignIn(api);
    const first = reenter(app);
    const user = userEvent.setup();
    await user.click(await providerChoice());
    expect(await screen.findByRole("button", { name: "Retry save" })).toBeVisible();
    first.unmount();

    reenter(app);
    const retry = await screen.findByRole("button", { name: "Retry save" });
    expect(await providerChoice()).toHaveAttribute("aria-checked", "true");
    expect(screen.getByRole("region", { name: "Set up Anthropic" })).toBeVisible();
    await user.click(retry);
    expect(await screen.findByText(CONNECTED)).toBeVisible();
    expect(api.claudeLogin).toHaveBeenCalledTimes(1);
    expect(api.retrySaveProviderAccount).toHaveBeenCalledWith(
      NODE_DID,
      "claude-subscription",
    );
  });

  it("shows a held sign-in on re-entry while the runtime is still down", async () => {
    const { api, app } = harness();
    api.managedServerStatus.mockResolvedValue(status({ state: "failed" }));
    api.startManagedServer.mockRejectedValue(new Error(RAW_FAILURE));
    api.listProviderAccounts.mockResolvedValue([{ ...account, pendingSave: true }]);
    reenter(app);

    expect(await screen.findByRole("button", { name: "Retry save" })).toBeVisible();
    expect(screen.queryByText(CONNECTED)).not.toBeInTheDocument();
    expect(api.claudeLogin).not.toHaveBeenCalled();
  });

  it("offers Retry save in the fixed-provider form opened from a catalog row", async () => {
    const { api, app } = harness();
    api.managedServerStatus.mockResolvedValue(
      status({ state: "running", pairingReady: true }),
    );
    let held = true;
    api.listProviderAccounts.mockImplementation(async () =>
      held ? [{ ...account, pendingSave: true }] : [account],
    );
    api.retrySaveProviderAccount.mockImplementation(async () => {
      held = false;
      return account;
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

    expect(
      await screen.findByRole("heading", { name: "Set up Anthropic" }),
    ).toBeVisible();
    expect(
      screen.queryByRole("radiogroup", { name: "Inference provider" }),
    ).not.toBeInTheDocument();
    expect(screen.queryByText(CONNECTED)).not.toBeInTheDocument();
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Retry save" }));
    expect(await screen.findByText(CONNECTED)).toBeVisible();
    expect(api.retrySaveProviderAccount).toHaveBeenCalledWith(
      NODE_DID,
      "claude-subscription",
    );
    expect(api.claudeLogin).not.toHaveBeenCalled();
    expect(
      screen.queryByRole("button", { name: "Retry save" }),
    ).not.toBeInTheDocument();
  });

  it("identifies the computer that tried model discovery for a remote node", async () => {
    const { api, app } = harness();
    const remote = { ...deployment, nodeDid: "did:key:zRemote", local: false };
    publish(app, [remote]);
    api.listProviderAccounts.mockResolvedValue([account]);
    api.discoverInferenceModels.mockRejectedValue(new Error("Provider unreachable"));
    renderIn(
      app,
      <SetupScreen initialStep="inference" nodeDid={remote.nodeDid} onDone={vi.fn()} />,
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Model discovery from this computer failed. Provider unreachable",
    );
    expect(api.discoverInferenceModels).toHaveBeenCalledWith(
      expect.objectContaining({ nodeDid: remote.nodeDid }),
    );
  });

  it("discards the old node's discovery failure and resumes on the new node", async () => {
    const { api, app } = harness();
    const remote = { ...deployment, nodeDid: "did:key:zRemote", local: false };
    const next = { ...remote, nodeDid: "did:key:zNext" };
    const pending = deferred();
    publish(app, [remote, next]);
    api.fetchDesktopSnapshot.mockResolvedValue({
      bootstrap,
      client: { deployments: [remote, next] },
    });
    api.listProviderAccounts.mockResolvedValue([account]);
    api.discoverInferenceModels
      .mockReturnValueOnce(pending.promise)
      .mockRejectedValueOnce(new Error("New node failure"));
    const screenFor = (nodeDid: string) => (
      <SetupScreen initialStep="inference" nodeDid={nodeDid} onDone={vi.fn()} />
    );
    const view = renderIn(app, screenFor(remote.nodeDid));
    await waitFor(() => expect(api.discoverInferenceModels).toHaveBeenCalledTimes(1));
    view.rerender(screenFor(next.nodeDid));
    expect(await screen.findByRole("alert")).toHaveTextContent("New node failure");
    await act(async () => pending.reject(new Error("Old node failure")));
    expect(screen.getByRole("alert")).toHaveTextContent("New node failure");
    expect(api.discoverInferenceModels).toHaveBeenLastCalledWith(
      expect.objectContaining({ nodeDid: next.nodeDid }),
    );
  });

  it("skips the runtime gate for a remote node", async () => {
    const { api, app } = harness();
    const remote = { ...deployment, nodeDid: "did:key:zRemote", local: false };
    publish(app, [remote]);
    renderIn(
      app,
      <SetupScreen
        initialStep="inference"
        nodeDid="did:key:zRemote"
        onDone={vi.fn()}
      />,
    );
    expect(await providerChoice()).toBeVisible();
    await waitFor(() => expect(api.getInferenceSetupCatalog).toHaveBeenCalled());
    expect(api.managedServerStatus).not.toHaveBeenCalled();
    expect(api.startManagedServer).not.toHaveBeenCalled();
  });
});

describe("setupErrorMessage", () => {
  it("replaces endpoint URLs and GraphQL internals with user-facing text", () => {
    expect(setupErrorMessage(new Error(RAW_FAILURE))).toBe(
      "Something went wrong. Try again.",
    );
    expect(
      setupErrorMessage(
        new BridgeInvokeError({
          code: "endpointUnreachable",
          message: "sending POST to http://127.0.0.1:9191/api/v0/graphql",
          retryable: true,
          endpoint: "http://127.0.0.1:9191",
        }),
      ),
    ).toBe("The node is not reachable. Make sure it is running, then try again.");
  });

  it("keeps messages that are already user-facing", () => {
    expect(setupErrorMessage(new Error("API key is required"))).toBe(
      "API key is required",
    );
  });
});

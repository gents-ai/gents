import { Profiler } from "react";
import * as nativeShell from "@/lib/nativeShell";
import {
  act,
  fireEvent,
  renderHook,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Toaster } from "sonner";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { selection } from "@/hooks/selectionStore";
import { href, type Route } from "@/ui/lib/router";
import {
  publishSnapshot,
  renderIn,
  renderRouted,
  testApp,
  withApp,
} from "./app-fixture";

import type { DesktopClientSnapshot } from "@source-inc/gents-desktop-client";
import { AgentPanel } from "@/ui/screens/agent/AgentPanel";
import { AgentEditor } from "@/ui/screens/agent/BehaviorEditor";
import { AgentsPanel } from "@/ui/screens/agent/BehaviorsPanel";
import { newAgentView } from "@/ui/screens/agent/behaviorDraft";
import { ContextsPanel } from "@/ui/screens/agent/ContextsPanel";
import { EventSourcesPanel } from "@/ui/screens/agent/EventSourcesPanel";
import { InferencePanel } from "@/ui/screens/agent/InferencePanel";
import { useAccounts } from "@/ui/hooks/useProviders";
import { ProfileEditor, newProfileDocument } from "@/ui/screens/agent/ProfileEditor";
import { ProfilesPanel } from "@/ui/screens/agent/ProfilesPanel";
import { ProfileSheet } from "@/ui/screens/agent/ProfileSheet";
import { SetupScreen } from "@/ui/screens/setup/SetupScreen";
import { SchedulesPanel } from "@/ui/screens/agent/SchedulesPanel";
import { SkillsPanel } from "@/ui/screens/agent/SkillsPanel";
import { TasksPanel } from "@/ui/screens/agent/TasksPanel";
import { ToolServicesPanel } from "@/ui/screens/agent/ToolServicesPanel";
import { ToolsPanel } from "@/ui/screens/agent/ToolsPanel";
import { TriggersPanel } from "@/ui/screens/agent/TriggersPanel";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";
import { deferred } from "./deferred";

type MockApi = Record<string, ReturnType<typeof vi.fn>>;

const nodeRoute = { name: "agent" as const, nodeDid: deployment.nodeDid };
const agentsRoute = { ...nodeRoute, section: "agents" };
const itemOf = (route: Route) => (route.name === "agent" ? route.item : undefined);
const openAiCatalog = {
  providers: [
    {
      id: "openai",
      displayName: "OpenAI",
      description: "OpenAI models",
      authMethods: ["api_key"],
      authOptions: [
        {
          method: "api_key",
          displayName: "API key",
          defaultEndpoint: "https://api.openai.com/v1",
        },
      ],
      defaultAuthMethod: "api_key",
      defaultEndpoint: "https://api.openai.com/v1",
    },
  ],
};

function harness() {
  const api: MockApi = {
    saveNodeConfig: vi.fn().mockResolvedValue({}),
    setDefaultAgent: vi.fn().mockResolvedValue({}),
    saveAgentConfig: vi.fn().mockResolvedValue({}),
    provisionAgentIdentity: vi.fn().mockResolvedValue({
      agent_did: "did:test:provisioned-agent",
      creation_nonce: "03".repeat(32),
    }),
    patchConfigComponents: vi.fn().mockResolvedValue({}),
    applyConfigComponents: vi.fn().mockResolvedValue({}),
    saveBackendConfig: vi.fn().mockResolvedValue({}),
    deleteBackendConfig: vi.fn().mockResolvedValue({}),
    probeInferenceEndpoint: vi
      .fn()
      .mockResolvedValue({ reachable: true, models: ["model-a"] }),
    getInferenceBackendRecommendation: vi.fn().mockResolvedValue({
      defaultsVersion: "test",
      summary: "Gents recommends balanced sampling.",
      contextWindow: null,
      maxOutputTokens: null,
      temperature: { recommended: 0.7, min: 0, max: 2, step: 0.05 },
      topP: { recommended: 1, min: 0, max: 1, step: 0.05 },
      reasoningEffort: null,
      maxConcurrent: { recommended: 1, min: 1, max: null },
    }),
    getInferenceSetupCatalog: vi.fn().mockResolvedValue({
      providers: [{ id: "grok", displayName: "Grok", authMethods: ["grok_oauth"] }],
    }),
    listProviderAccounts: vi.fn().mockResolvedValue([]),
    disconnectProviderAccount: vi.fn().mockResolvedValue(undefined),
    saveInferenceProfileConfig: vi.fn().mockResolvedValue({}),
    saveToolsConfig: vi.fn().mockResolvedValue({}),
    saveToolServiceConfig: vi.fn().mockResolvedValue({}),
    testToolService: vi.fn().mockResolvedValue({
      serviceId: "service-a",
      endpoint: "http://localhost:7331/mcp",
      status: "ok",
      toolCount: 0,
      tools: [],
      error: null,
    }),
    saveSkillConfig: vi.fn().mockResolvedValue({}),
    readSkillFile: vi.fn(),
    saveTaskConfig: vi.fn().mockResolvedValue({}),
    runTask: vi.fn().mockResolvedValue({ requestId: "request-a" }),
    saveScheduleConfig: vi.fn().mockResolvedValue({}),
    runSchedule: vi.fn().mockResolvedValue({ requestId: "request-schedule" }),
    saveEventSourceConfig: vi.fn().mockResolvedValue({}),
    saveTriggerConfig: vi.fn().mockResolvedValue({}),
    deleteAgentConfig: vi.fn().mockResolvedValue({}),
    deleteContextConfig: vi.fn().mockResolvedValue({}),
    deleteToolsConfig: vi.fn().mockResolvedValue({}),
    deleteToolServiceConfig: vi.fn().mockResolvedValue({}),
    deleteSkillConfig: vi.fn().mockResolvedValue({}),
    deleteTaskConfig: vi.fn().mockResolvedValue({}),
    deleteScheduleConfig: vi.fn().mockResolvedValue({}),
    deleteEventSourceConfig: vi.fn().mockResolvedValue({}),
    deleteTriggerConfig: vi.fn().mockResolvedValue({}),
    deleteInferenceProfileConfig: vi.fn().mockResolvedValue({}),
    fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
    fetchDesktopSnapshot: vi
      .fn()
      .mockResolvedValue({ bootstrap, client: { deployments: [deployment] } }),
  };
  const app = testApp({
    api,
    snapshot: { bootstrap, client: { deployments: [deployment] } },
  });
  return { api, app };
}

/* a node's or agent's name, description and tags open under its header */
function openIdentity() {
  const edit = screen.queryByRole("button", { name: "Edit", expanded: false });
  if (edit) fireEvent.click(edit);
}

async function replace(label: string, value: string) {
  const user = userEvent.setup();
  openIdentity();
  const field = screen.getByLabelText(label);
  await user.clear(field);
  await user.type(field, value);
  return user;
}

function expectFields(labels: string[]) {
  openIdentity();
  for (const label of labels) {
    expect(screen.getAllByText(label, { selector: "label" }).length).toBeGreaterThan(0);
  }
}

beforeEach(() => vi.clearAllMocks());

/* a limit window's row, found by how full its meter is */
const usedRow = async (pct: number) => {
  const meters = await screen.findAllByRole("meter");
  const meter = meters.find((m) => m.getAttribute("aria-valuenow") === String(pct));
  if (!meter) throw new Error(`no window at ${pct}%`);
  return meter.closest("li")!;
};

describe("configuration panels", () => {
  it.each([
    ["AnthropicApiKey", "https://api.anthropic.com/v1", "Anthropic"],
    ["AnthropicApiKey", "https://proxy.example/v1", "Anthropic"],
    ["OpenAiCompatible", "https://api.x.ai/v1", "Grok"],
    ["OpenAiCompatible", "HTTPS://API.X.AI/V1/", "Grok"],
    ["OpenAiCompatible", "https://api.x.ai.example/v1", "Local"],
    ["OpenAiCompatible", "https://proxy.example/api.x.ai/v1", "Local"],
  ])("groups %s at %s under %s", async (providerKind, endpoint, provider) => {
    const { api, app } = harness();
    api.getInferenceSetupCatalog = vi.fn().mockResolvedValue({
      providers: [
        { id: "anthropic", displayName: "Anthropic" },
        { id: "grok", displayName: "Grok" },
        { id: "local", displayName: "Local" },
      ],
    });
    renderIn(
      app,
      <InferencePanel
        deployment={{
          ...deployment,
          inferenceBackends: [
            {
              ...deployment.inferenceBackends[0]!,
              name: "My backend",
              providerKind,
              endpoint,
            },
          ],
        }}
      />,
    );
    const user = userEvent.setup();
    await user.click(
      await screen.findByRole("button", { name: "More for My backend" }),
    );
    expect(
      await screen.findByRole("menuitem", { name: `Add another ${provider}` }),
    ).toBeVisible();
  });

  it("continues an existing local Gents home instead of creating a new identity", async () => {
    const { app } = harness();
    renderIn(app, <SetupScreen onDone={vi.fn()} />);
    expect(
      screen.getByText("Continue the node already on this computer."),
    ).toBeVisible();
    expect(
      screen.getByText(/Found an existing Gents home for Local Agent/),
    ).toBeVisible();
    expect(screen.getByDisplayValue("Local Agent")).toBeVisible();
  });

  it("clears a prior agent sign-in while the next account lookup fails", async () => {
    const { api, app } = harness();
    api.getInferenceSetupCatalog = vi.fn().mockResolvedValue({
      contractVersion: 1,
      defaultsVersion: "test",
      executionDefaults: {},
      providers: [
        {
          id: "openai",
          displayName: "OpenAI",
          description: "OpenAI",
          authMethods: ["chat_gpt_oauth"],
          authOptions: [
            {
              method: "chat_gpt_oauth",
              displayName: "ChatGPT sign-in",
              defaultEndpoint: "https://chatgpt.com/backend-api/codex",
            },
          ],
          defaultAuthMethod: "chat_gpt_oauth",
          defaultEndpoint: "https://chatgpt.com/backend-api/codex",
        },
      ],
    });
    api.listProviderAccounts
      .mockResolvedValueOnce([
        {
          provider: "chatgpt-codex",
          enabled: true,
          credentialId: "agent-a-credential",
        },
      ])
      .mockRejectedValueOnce(new Error("agent B lookup failed"));
    const view = renderIn(
      app,
      <SetupScreen
        initialStep="inference"
        nodeDid="did:test:agent-a"
        onDone={vi.fn()}
      />,
    );
    expect(await screen.findByText("Account connected")).toBeVisible();
    view.rerender(
      <SetupScreen
        initialStep="inference"
        nodeDid="did:test:agent-b"
        onDone={vi.fn()}
      />,
    );
    await waitFor(() =>
      expect(screen.queryByText("Account connected")).not.toBeInTheDocument(),
    );
    await waitFor(() => expect(api.listProviderAccounts).toHaveBeenCalledTimes(2));
    expect(api.listProviderAccounts).toHaveBeenLastCalledWith("did:test:agent-b");
    expect(screen.getByTestId("setup-provider-openai")).toHaveAttribute(
      "aria-checked",
      "false",
    );
    expect(
      screen.queryByRole("region", { name: "Set up OpenAI" }),
    ).not.toBeInTheDocument();
    expect(screen.queryByText("Account connected")).not.toBeInTheDocument();
  });

  it("uses advertised context bounds when reopening a profile with a smaller saved override", async () => {
    const { api, app } = harness();
    api.getInferenceBackendRecommendation.mockResolvedValue({
      defaultsVersion: "fixture",
      summary: "",
      contextWindow: { recommended: 272000, min: 1, max: 872000 },
      maxOutputTokens: null,
      temperature: null,
      topP: null,
      reasoningEffort: null,
      maxConcurrent: { recommended: 8, min: 1, max: null },
    });
    const profile = deployment.inferenceProfiles.find(
      (row) => row.profile_id === "profile-a",
    )!;
    const configured = {
      ...deployment,
      inferenceProfiles: deployment.inferenceProfiles.map((row) => ({
        ...row,
        context_window: 300000,
      })),
      inferenceBackends: deployment.inferenceBackends.map((backend) => ({
        ...backend,
        advertisedModels: [
          {
            model_name: profile.model_name,
            display_name: null,
            context_window: 272000,
            max_context_window: 872000,
            max_output_tokens: null,
            reasoning_efforts: null,
          },
        ],
      })),
    };
    renderIn(app, <ProfilesPanel deployment={configured} item="profile-a" />);
    await waitFor(() =>
      expect(api.getInferenceBackendRecommendation).toHaveBeenCalledWith(
        expect.objectContaining({ contextWindow: 272000, maxContextWindow: 872000 }),
      ),
    );
    expect(api.saveInferenceProfileConfig).not.toHaveBeenCalled();
    expect(screen.getByLabelText("Context window", { exact: false })).toHaveValue(
      300000,
    );
    const user = userEvent.setup();
    await user.clear(screen.getByLabelText("Display name"));
    await user.type(screen.getByLabelText("Display name"), "Renamed profile");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.applyConfigComponents).toHaveBeenCalled());
    expect(
      api.applyConfigComponents.mock.calls[0]![0].document.inference_profiles[0]
        .context_window,
    ).toBe(300000);
  });

  it.each([false, true])(
    "does not backfill Grok sampling on rename (existing sampling=%s)",
    async (existingSampling) => {
      const { api, app } = harness();
      api.getInferenceBackendRecommendation.mockResolvedValue({
        defaultsVersion: "fixture",
        summary: "",
        contextWindow: null,
        maxOutputTokens: null,
        reasoningEffort: null,
        temperature: { recommended: 0.7, min: 0, max: 2, step: 0.05 },
        topP: { recommended: 0.95, min: 0, max: 1, step: 0.05 },
        maxConcurrent: { recommended: 8, min: 1, max: null },
      });
      const configured = {
        ...deployment,
        inferenceBackends: deployment.inferenceBackends.map((row) => ({
          ...row,
          providerKind: "XaiGrokOAuth",
        })),
        inferenceProfiles: deployment.inferenceProfiles.map((row) => ({
          ...row,
          sampling_id: existingSampling ? "sampling-custom" : null,
        })),
        inferenceSampling: existingSampling
          ? [
              {
                node_did: deployment.nodeDid,
                sampling_id: "sampling-custom",
                temperature: 0.4,
                top_p: null,
              },
            ]
          : [],
      };
      renderIn(app, <ProfilesPanel deployment={configured} item="profile-a" />);
      await waitFor(() =>
        expect(api.getInferenceBackendRecommendation).toHaveBeenCalled(),
      );
      const user = userEvent.setup();
      await user.clear(screen.getByLabelText("Display name"));
      await user.type(screen.getByLabelText("Display name"), "Renamed Grok");
      await user.click(screen.getByRole("button", { name: "Save" }));
      await waitFor(() => expect(api.applyConfigComponents).toHaveBeenCalled());
      const document = api.applyConfigComponents.mock.calls[0]![0].document;
      if (existingSampling) {
        expect(document.inference_sampling[0]).toMatchObject({
          temperature: 0.4,
          top_p: null,
        });
      } else {
        expect(document.inference_sampling).toBeUndefined();
        expect(document.inference_profiles[0].sampling_id).toBeNull();
      }
    },
  );

  it("shows an execution's loop limits and timeouts and saves edits to them", async () => {
    const { api, app } = harness();
    const configured = {
      ...deployment,
      inferenceProfiles: deployment.inferenceProfiles.map((row) => ({
        ...row,
        execution_id: "execution-a",
      })),
      inferenceExecution: [
        {
          node_did: deployment.nodeDid,
          execution_id: "execution-a",
          max_invalid_tool_calls: 5,
          repeated_tool_failure_limit: 2,
          max_request_retries: 0,
          title_timeout_secs: 7,
        },
      ],
    };
    renderIn(app, <ProfilesPanel deployment={configured} item="profile-a" />);
    await waitFor(() =>
      expect(api.getInferenceBackendRecommendation).toHaveBeenCalled(),
    );
    expect(screen.getByLabelText("Max invalid tool calls")).toHaveValue("5");
    expect(screen.getByLabelText("Repeated tool failure limit")).toHaveValue("2");
    expect(screen.getByLabelText("Max request retries")).toHaveValue("0");
    expect(screen.getByLabelText("Title timeout seconds")).toHaveValue("7");
    const user = await replace("Max invalid tool calls", "6");
    await replace("Title timeout seconds", "12");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.applyConfigComponents).toHaveBeenCalled());
    expect(
      api.applyConfigComponents.mock.calls[0]![0].document.inference_execution[0],
    ).toMatchObject({
      execution_id: "execution-a",
      max_invalid_tool_calls: 6,
      repeated_tool_failure_limit: 2,
      max_request_retries: 0,
      title_timeout_secs: 12,
    });
  });

  it("does not starve model defaults while equivalent snapshots refresh", async () => {
    const { api, app } = harness();
    const view = renderIn(
      app,
      <ProfilesPanel deployment={deployment} item="profile-a" />,
    );
    for (let refresh = 0; refresh < 5; refresh++) {
      await act(() => new Promise<void>((resolve) => setTimeout(resolve, 50)));
      view.rerender(
        <ProfilesPanel
          deployment={{
            ...deployment,
            inferenceBackends: deployment.inferenceBackends.map((backend) => ({
              ...backend,
            })),
          }}
          item="profile-a"
        />,
      );
    }
    expect(api.getInferenceBackendRecommendation).toHaveBeenCalledTimes(1);
    expect(screen.getByLabelText("Temperature")).toBeVisible();
  });

  it("refreshes subscription catalogs with authenticated discovery and hides credential IDs", async () => {
    const { api, app } = harness();
    api.listProviderAccounts.mockResolvedValue([
      {
        provider: "xai-oauth",
        enabled: true,
        accountId: "person@example.test",
        label: "Grok 2",
        accountRef: "g-2",
        credentialId: "private-credential-id",
        planType: null,
        accessTokenExpiresAt: new Date(Date.now() + 3600000).toISOString(),
      },
    ]);
    api.discoverInferenceModels = vi.fn().mockResolvedValue({
      reachable: true,
      models: [{ advertised: { model_name: "grok-4.6" } }],
    });
    renderIn(
      app,
      <InferencePanel
        item="backend-a"
        deployment={{
          ...deployment,
          inferenceBackends: [
            {
              ...deployment.inferenceBackends[0]!,
              providerKind: "XaiGrokOAuth",
              endpoint: "https://cli-chat-proxy.grok.com/v1",
              probeStatus: "healthy",
              models: ["grok-4.5"],
              accountRef: "g-2",
            },
          ],
        }}
      />,
    );
    expect(await screen.findByText("person@example.test")).toBeVisible();
    expect(screen.queryByText("private-credential-id")).not.toBeInTheDocument();
    /* a subscription's card names its account, not a key */
    expect(screen.getAllByText("Account")[0]).toBeVisible();
    expect(screen.queryByLabelText("OpenAI wire API")).not.toBeInTheDocument();
    expect(screen.getByLabelText("Connect timeout seconds")).toHaveValue("");
    await userEvent
      .setup()
      .click(screen.getByRole("button", { name: "Refresh models" }));
    expect(await screen.findByText("grok-4.6")).toBeVisible();
    expect(api.discoverInferenceModels).toHaveBeenCalledWith(
      expect.objectContaining({
        nodeDid: deployment.nodeDid,
        provider: "grok",
        authMethod: "grok_oauth",
        apiKey: null,
        accountRef: "g-2",
      }),
    );
    expect(api.probeInferenceEndpoint).not.toHaveBeenCalled();
  });

  it("discards subscription discovery when the edited connection changes", async () => {
    const { api, app } = harness();
    let resolveDiscovery!: (value: unknown) => void;
    api.discoverInferenceModels = vi.fn().mockReturnValue(
      new Promise((resolve) => {
        resolveDiscovery = resolve;
      }),
    );
    renderIn(
      app,
      <InferencePanel
        item="backend-a"
        deployment={{
          ...deployment,
          inferenceBackends: [
            {
              ...deployment.inferenceBackends[0]!,
              providerKind: "XaiGrokOAuth",
              endpoint: "https://old.example.test/v1",
              models: ["saved-model"],
            },
          ],
        }}
      />,
    );
    await userEvent
      .setup()
      .click(screen.getByRole("button", { name: "Refresh models" }));
    await replace("Endpoint", "https://new.example.test/v1");
    await act(async () => {
      resolveDiscovery({
        reachable: true,
        models: [{ advertised: { model_name: "stale-model" } }],
      });
    });
    expect(screen.queryByText("stale-model")).not.toBeInTheDocument();
    expect(screen.getByText("saved-model")).toBeVisible();
  });

  it("drops a probe's result in the frame the endpoint is edited", async () => {
    const { app } = harness();
    const frames: boolean[] = [];
    const result = () => screen.queryByText("reachable · 1 models");
    renderIn(
      app,
      <Profiler id="backend" onRender={() => frames.push(result() !== null)}>
        <InferencePanel item="backend-a" deployment={deployment} />
      </Profiler>,
    );
    await userEvent.setup().click(screen.getByRole("button", { name: "Probe" }));
    await waitFor(() => expect(result()).toBeVisible());
    frames.length = 0;
    fireEvent.change(screen.getByLabelText("Endpoint"), {
      target: { value: "http://127.0.0.1:9000/v1" },
    });
    expect([...new Set(frames)]).toEqual([false]);
  });

  describe("subscription backends and the account each references", () => {
    const claudeBackend = (backendId: string, accountRef: string | null) => ({
      ...deployment.inferenceBackends[0]!,
      backendId,
      name: backendId,
      providerKind: "ClaudeCliSubscription" as const,
      endpoint: "claude-cli://subscription",
      accountRef,
    });
    const claudeDeployment = {
      ...deployment,
      inferenceBackends: [
        claudeBackend("claude", null),
        claudeBackend("claude-2", "acct-2"),
        claudeBackend("claude-3", "acct-other"),
      ],
    };
    const claudeAccount = (
      credentialId: string,
      accountRef: string | null,
      accountId: string,
      enabled = true,
    ) => ({
      credentialId,
      nodeDid: deployment.nodeDid,
      provider: "claude-subscription",
      accountId,
      planType: null,
      accessTokenExpiresAt: "2099-01-01T00:00:00Z",
      lastRefresh: null,
      enabled,
      pendingSave: false,
      accountRef,
      label: `label-${credentialId}`,
    });

    it.each([
      ["credentials_required", "Sign in to continue", "reconnect"],
      ["subscription_not_entitled", "Subscription access unavailable", "API key"],
    ] as const)(
      "shows native account recovery in Inference for %s",
      async (reason, title, nextStep) => {
        const { api, app } = harness();
        api.listProviderAccounts.mockResolvedValue([
          claudeAccount("cred-original", null, "original-identity"),
        ]);
        const selectedAgent =
          claudeDeployment.node?.defaultAgentDid ??
          claudeDeployment.agents[0]!.agentDid;
        const blocked = {
          ...claudeDeployment,
          nodeReadiness: {
            ...claudeDeployment.nodeReadiness,
            source: { state: "current" as const },
            activeGeneration: 4,
            routerGeneration: 4,
            agents: [
              { state: "unavailable" as const, agentDid: selectedAgent, reason },
            ],
          },
        };
        renderIn(app, <InferencePanel deployment={blocked} />);
        const recovery = await screen.findByTestId("inference-account-recovery");
        expect(within(recovery).getByText(title)).toBeVisible();
        expect(recovery).toHaveTextContent(nextStep);
        expect(recovery).not.toHaveTextContent("temporarily unavailable");
      },
    );

    it("directs Codex recovery to desktop when OpenAI offers only API keys", async () => {
      const { api, app } = harness();
      api.getInferenceSetupCatalog.mockResolvedValue(openAiCatalog);
      const blocked = {
        ...deployment,
        inferenceBackends: [
          {
            ...deployment.inferenceBackends[0]!,
            providerKind: "ChatGptCodex" as const,
          },
        ],
        nodeReadiness: {
          ...deployment.nodeReadiness,
          source: { state: "current" as const },
          activeGeneration: 4,
          routerGeneration: 4,
          agents: [
            {
              state: "unavailable" as const,
              agentDid: deployment.agents[0]!.agentDid,
              reason: "credentials_required" as const,
            },
          ],
        },
      };
      renderIn(app, <InferencePanel deployment={blocked} />);
      const recovery = screen.getByTestId("inference-account-recovery");
      expect(
        await within(recovery).findByText(/Sign in from the desktop app/),
      ).toBeVisible();
      expect(recovery).not.toHaveTextContent("reconnect");
    });

    it("never borrows another account for a backend in the list", async () => {
      const { api, app } = harness();
      api.listProviderAccounts.mockResolvedValue([
        claudeAccount("cred-original", null, "original-identity", false),
        claudeAccount("cred-2", "acct-2", "second-identity"),
      ]);
      renderIn(app, <InferencePanel deployment={claudeDeployment} />);
      expect(await screen.findAllByText(/· login disabled$/)).toHaveLength(1);
      expect(screen.getByText(/· label-cred-2$/)).toBeVisible();
      expect(screen.getAllByText(/account not on this node/)).toHaveLength(1);
    });

    for (const [item, credentialId, identity] of [
      ["claude", "cred-original", "original-identity"],
      ["claude-2", "cred-2", "second-identity"],
    ] as const) {
      it(`shows and disconnects the account ${item} references`, async () => {
        const { api, app } = harness();
        api.listProviderAccounts.mockResolvedValue([
          claudeAccount("cred-original", null, "original-identity"),
          claudeAccount("cred-2", "acct-2", "second-identity"),
        ]);
        renderIn(app, <InferencePanel deployment={claudeDeployment} item={item} />);
        expect(await screen.findByText(identity)).toBeVisible();
        const user = userEvent.setup();
        await user.click(screen.getByRole("button", { name: "Disconnect" }));
        await user.click(screen.getByRole("button", { name: "Disconnect now" }));
        expect(api.disconnectProviderAccount).toHaveBeenCalledWith(
          deployment.nodeDid,
          credentialId,
        );
      });
    }

    for (const [item, auth] of [
      ["claude-2", { kind: "node_oauth", account_ref: "acct-2" }],
      ["claude", { kind: "node_oauth" }],
    ] as const) {
      it(`saving ${item} keeps its account reference`, async () => {
        const { api, app } = harness();
        api.listProviderAccounts.mockResolvedValue([]);
        renderIn(app, <InferencePanel deployment={claudeDeployment} item={item} />);
        const user = await replace("Name", `${item} edited`);
        await user.click(screen.getByRole("button", { name: "Save" }));
        await waitFor(() => expect(api.patchConfigComponents).toHaveBeenCalledTimes(1));
        const { patches } = api.patchConfigComponents.mock.calls[0][0];
        expect(patches[0].changes.auth).toEqual(auth);
      });
    }

    it("says a backend's account is not on this node and offers no reconnect", async () => {
      const { api, app } = harness();
      api.listProviderAccounts.mockResolvedValue([
        claudeAccount("cred-original", null, "original-identity"),
      ]);
      renderIn(app, <InferencePanel deployment={claudeDeployment} item="claude-3" />);
      expect(await screen.findByText(/account not on this node/)).toBeVisible();
      expect(
        screen.queryByRole("button", { name: /connect/i }),
      ).not.toBeInTheDocument();
      expect(screen.queryByText("original-identity")).not.toBeInTheDocument();
    });

    describe("each account is its own row with its label and state, never expired", () => {
      const row = (
        backendId: string,
        name: string,
        providerKind: "ClaudeCliSubscription" | "XaiGrokOAuth" | "ChatGptCodex",
        accountRef: string | null,
      ) => ({ ...claudeBackend(backendId, accountRef), name, providerKind });
      const keyed = (backendId: string, fields: object) => ({
        ...deployment.inferenceBackends[0]!,
        backendId,
        name: backendId,
        ...fields,
      });
      const rowsDeployment = {
        ...deployment,
        inferenceBackends: [
          row("claude", "Claude", "ClaudeCliSubscription", null),
          row("claude-work", "Work", "ClaudeCliSubscription", "acct-2"),
          row("grok", "Grok", "XaiGrokOAuth", null),
          row("grok-side", "Side", "XaiGrokOAuth", "g-2"),
          row("chatgpt", "ChatGPT", "ChatGptCodex", null),
          row("chatgpt-team", "Team", "ChatGptCodex", "c-2"),
          keyed("openrouter", { providerKind: "OpenRouter", apiKeyConfigured: true }),
          keyed("openrouter-env", {
            providerKind: "OpenRouter",
            apiKeyEnvVar: "OPENROUTER_API_KEY",
          }),
          keyed("local", {}),
          keyed("local-2", {}),
        ],
      };
      const account = (
        provider: string,
        accountRef: string | null,
        label: string,
        fields: object = {},
      ) => ({
        ...claudeAccount(
          `private-credential-id-${label}`,
          accountRef,
          `${label}-identity`,
        ),
        provider,
        label,
        ...fields,
      });
      const accounts = [
        account("claude-subscription", null, "Personal", {
          accessTokenExpiresAt: "2001-01-01T00:00:00Z",
        }),
        account("claude-subscription", "acct-2", "Work"),
        account("xai-oauth", null, "Grok"),
        account("xai-oauth", "g-2", "Side", { enabled: false }),
        account("chatgpt-codex", null, "Main"),
        account("chatgpt-codex", "c-2", "Team"),
      ];

      it("shows a saved sign-in before its backend or profile has been created", async () => {
        const { api, app } = harness();
        api.getInferenceSetupCatalog = vi.fn().mockResolvedValue({
          providers: [
            {
              id: "anthropic",
              displayName: "Anthropic",
              authMethods: ["claude_oauth"],
            },
          ],
        });
        api.listProviderAccounts.mockResolvedValue([
          account("claude-subscription", null, "Personal"),
        ]);
        renderIn(
          app,
          <InferencePanel
            deployment={{
              ...rowsDeployment,
              inferenceBackends: [],
              inferenceProfiles: [],
            }}
          />,
        );
        expect(await screen.findByText("Signed in · finish setup")).toBeVisible();
      });

      it("offers API-key setup when a saved Codex sign-in is unavailable here", async () => {
        const { api, app } = harness();
        api.getInferenceSetupCatalog.mockResolvedValue(openAiCatalog);
        api.listProviderAccounts.mockResolvedValue([
          account("chatgpt-codex", null, "Main"),
        ]);
        renderIn(
          app,
          <InferencePanel
            deployment={{
              ...rowsDeployment,
              inferenceBackends: [],
              inferenceProfiles: [],
            }}
          />,
        );
        expect(await screen.findByText("OpenAI")).toBeVisible();
        expect(screen.getByText("Not set up")).toBeVisible();
        expect(screen.queryByText("Signed in · finish setup")).toBeNull();
      });

      it("clears another agent's accounts and ignores its late response", async () => {
        const { api, app } = harness();
        let oldRead: (views: typeof accounts) => void = () => {};
        let newRead: (views: typeof accounts) => void = () => {};
        api.listProviderAccounts
          .mockResolvedValueOnce(accounts)
          .mockReturnValueOnce(new Promise((resolve) => (oldRead = resolve)))
          .mockReturnValueOnce(new Promise((resolve) => (newRead = resolve)));
        const { result, rerender } = renderHook(({ did }) => useAccounts(did), {
          initialProps: { did: "agent-a" },
          wrapper: withApp(app),
        });
        await waitFor(() => expect(result.current.accounts).toEqual(accounts));
        act(() => {
          void result.current.reload();
        });
        rerender({ did: "agent-b" });
        expect(result.current.accounts).toEqual([]);
        await act(async () => newRead([accounts[1]!]));
        await act(async () => oldRead(accounts));
        expect(result.current.accounts).toEqual([accounts[1]!]);
        expect(api.listProviderAccounts).toHaveBeenLastCalledWith("agent-b");
      });

      it("keeps the latest reload when a snapshot read fails later", async () => {
        const { api, app } = harness();
        let oldFailure: (error: Error) => void = () => {};
        let newRead: (views: typeof accounts) => void = () => {};
        api.listProviderAccounts
          .mockResolvedValueOnce(accounts)
          .mockReturnValueOnce(new Promise((_, reject) => (oldFailure = reject)))
          .mockReturnValueOnce(new Promise((resolve) => (newRead = resolve)));
        const { result } = renderHook(() => useAccounts("agent-a"), {
          wrapper: withApp(app),
        });
        await waitFor(() => expect(result.current.accounts).toEqual(accounts));
        /* a snapshot whose account backends for the node changed re-lists */
        const snapshot = app.stores.client.getState().snapshot!;
        act(() =>
          publishSnapshot(app, {
            ...snapshot,
            client: {
              ...snapshot.client!,
              deployments: [
                ...snapshot.client!.deployments,
                { ...rowsDeployment, nodeDid: "agent-a" },
              ],
            },
          }),
        );
        expect(result.current.accounts).toEqual(accounts);
        act(() => {
          void result.current.reload();
        });
        expect(result.current.accounts).toEqual(accounts);
        await act(async () => newRead([accounts[1]!]));
        await act(async () => oldFailure(new Error("older read failed")));
        expect(result.current.accounts).toEqual([accounts[1]!]);
      });

      it("draws each row's label and state", async () => {
        const { api, app } = harness();
        api.listProviderAccounts.mockResolvedValue(accounts);
        renderIn(app, <InferencePanel deployment={rowsDeployment} />);
        for (const meta of [
          "· Subscription · Personal",
          "· Subscription · login disabled",
          "· Subscription · Main",
          "· OpenRouter",
          "· OpenRouter · key from OPENROUTER_API_KEY",
        ])
          expect(await screen.findByText(meta)).toBeVisible();
        /* a usable login says nothing more */
        expect(screen.getAllByText("· Subscription")).toHaveLength(3);
        expect(screen.queryByText(/signed in|key stored/)).not.toBeInTheDocument();
        expect(screen.getAllByText("· OpenAI compatible · no key")).toHaveLength(2);
        expect(screen.queryByText(/private-credential-id/)).not.toBeInTheDocument();
      });

      it("opens a lapsed token's row as connected, with its label", async () => {
        const { api, app } = harness();
        api.listProviderAccounts.mockResolvedValue(accounts);
        renderIn(app, <InferencePanel deployment={rowsDeployment} item="claude" />);
        expect(await screen.findByText("Connected")).toBeVisible();
        expect(screen.getAllByText("Personal")[0]).toBeVisible();
        expect(screen.queryByText("Expired")).not.toBeInTheDocument();
        expect(screen.queryByText("Expires")).not.toBeInTheDocument();
        expect(screen.queryByText(/private-credential-id/)).not.toBeInTheDocument();
      });

      it("offers Add another on every subscription row", async () => {
        const { api, app } = harness();
        api.listProviderAccounts.mockResolvedValue(accounts);
        api.getInferenceSetupCatalog = vi.fn().mockResolvedValue({
          providers: [
            { id: "openai", displayName: "OpenAI" },
            { id: "anthropic", displayName: "Anthropic" },
            { id: "grok", displayName: "Grok" },
          ],
        });
        renderIn(app, <InferencePanel deployment={rowsDeployment} />);
        const user = userEvent.setup();
        for (const [row, item] of [
          ["Claude", "Add another Anthropic"],
          ["Side", "Add another Grok"],
          ["Team", "Add another OpenAI"],
        ] as const) {
          await user.click(
            (await screen.findAllByRole("button", { name: `More for ${row}` }))[0]!,
          );
          expect(await screen.findByRole("menuitem", { name: item })).toBeVisible();
          await user.keyboard("{Escape}");
        }
      });

      it("opens a disabled account's row with its identity and Reconnect", async () => {
        const { api, app } = harness();
        api.listProviderAccounts.mockResolvedValue(accounts);
        renderIn(app, <InferencePanel deployment={rowsDeployment} item="grok-side" />);
        expect(await screen.findByText("Disabled")).toBeVisible();
        expect(screen.getByText("Side-identity")).toBeVisible();
        expect(screen.getByRole("button", { name: "Reconnect" })).toBeVisible();
        expect(
          screen.queryByRole("button", { name: "Disconnect" }),
        ).not.toBeInTheDocument();
      });

      it("hides Add another when the bridge offers no sign-in for that provider", async () => {
        const { api, app } = harness();
        api.listProviderAccounts.mockResolvedValue(accounts);
        api.getInferenceSetupCatalog = vi.fn().mockResolvedValue({
          providers: [{ id: "grok", displayName: "Grok", authMethods: ["grok_oauth"] }],
        });
        renderIn(app, <InferencePanel deployment={rowsDeployment} />);
        const user = userEvent.setup();
        expect(screen.getAllByText("Anthropic / Claude").length).toBeGreaterThan(0);
        await user.click(
          (await screen.findAllByRole("button", { name: "More for Claude" }))[0]!,
        );
        expect(
          screen.queryByRole("menuitem", { name: /Add another/ }),
        ).not.toBeInTheDocument();
        await user.keyboard("{Escape}");
        await user.click(
          (await screen.findAllByRole("button", { name: "More for Side" }))[0]!,
        );
        expect(
          await screen.findByRole("menuitem", { name: "Add another Grok" }),
        ).toBeVisible();
      });

      it("keeps an existing account available without offering unsupported sign-in", async () => {
        const { api, app } = harness();
        api.listProviderAccounts.mockResolvedValue(accounts);
        api.getInferenceSetupCatalog = vi.fn().mockResolvedValue({ providers: [] });
        renderIn(app, <InferencePanel deployment={rowsDeployment} item="claude" />);
        expect(await screen.findByText("Connected")).toBeVisible();
        expect(await screen.findByText("Sign in from the desktop app.")).toBeVisible();
        expect(
          screen.queryByRole("button", { name: "Reconnect" }),
        ).not.toBeInTheDocument();
        expect(screen.getByRole("button", { name: "Disconnect" })).toBeEnabled();
        expect(screen.getAllByText("Personal")[0]).toBeVisible();
      });

      it("can cancel a sign-in started from the row", async () => {
        const { api, app } = harness();
        api.listProviderAccounts.mockResolvedValue(accounts);
        let endLogin!: (error: Error) => void;
        const login = {
          grokLogin: vi.fn(() => new Promise((_, fail) => (endLogin = fail))),
          cancelGrokLogin: vi.fn(async () => endLogin(new Error("login cancelled"))),
        };
        Object.assign(api, login);
        renderIn(app, <InferencePanel deployment={rowsDeployment} item="grok-side" />);
        const user = userEvent.setup();
        await user.click(await screen.findByRole("button", { name: "Reconnect" }));
        const signingIn = await screen.findByRole("button", { name: "Signing in…" });
        expect(signingIn).toBeDisabled();
        const row = within(signingIn.parentElement!);
        await user.click(row.getByRole("button", { name: "Cancel" }));
        expect(login.cancelGrokLogin).toHaveBeenCalledTimes(1);
        const reconnect = await screen.findByRole("button", { name: "Reconnect" });
        expect(reconnect).toBeEnabled();
        expect(
          within(reconnect.parentElement!).queryByRole("button", { name: "Cancel" }),
        ).not.toBeInTheDocument();
      });

      describe("rename, disconnect and remove an account from its row", () => {
        const usedDeployment = {
          ...rowsDeployment,
          inferenceBackends: [
            ...rowsDeployment.inferenceBackends,
            row("claude-work-spare", "Work spare", "ClaudeCliSubscription", "acct-2"),
          ],
          inferenceProfiles: [
            {
              ...deployment.inferenceProfiles[0]!,
              profile_id: "writer",
              display_name: "Writer",
              backend_id: "claude-work",
            },
          ],
        };
        const setup = (item?: string) => {
          const { api, app } = harness();
          api.listProviderAccounts.mockResolvedValue(accounts);
          api.renameProviderAccount = vi.fn().mockResolvedValue(undefined);
          api.removeProviderAccount = vi.fn().mockResolvedValue(undefined);
          renderIn(app, <InferencePanel deployment={usedDeployment} item={item} />);
          return { api, user: userEvent.setup() };
        };
        const openMenu = async (
          user: ReturnType<typeof userEvent.setup>,
          row: string,
        ) =>
          user.click(
            (await screen.findAllByRole("button", { name: `More for ${row}` }))[0]!,
          );
        const expectNoConfigWrite = (api: MockApi) => {
          expect(api.patchConfigComponents).not.toHaveBeenCalled();
          expect(api.applyConfigComponents).not.toHaveBeenCalled();
          expect(api.saveInferenceProfileConfig).not.toHaveBeenCalled();
          expect(api.deleteBackendConfig).not.toHaveBeenCalled();
        };

        it("offers the account items on account rows and Remove in place of Delete on an added account's", async () => {
          const { user } = setup();
          await openMenu(user, "Work");
          for (const item of ["Rename account…", "Disconnect…", "Remove account…"])
            expect(await screen.findByRole("menuitem", { name: item })).toBeVisible();
          expect(
            screen.queryByRole("menuitem", { name: "Delete backend…" }),
          ).not.toBeInTheDocument();
          await user.keyboard("{Escape}");

          await openMenu(user, "Claude");
          for (const item of [
            "Rename account…",
            "Disconnect…",
            "Remove account…",
            "Delete backend…",
          ])
            expect(await screen.findByRole("menuitem", { name: item })).toBeVisible();
          await user.keyboard("{Escape}");

          await openMenu(user, "openrouter");
          expect(
            await screen.findByRole("menuitem", { name: "Delete backend…" }),
          ).toBeVisible();
          for (const item of ["Rename account…", "Disconnect…", "Remove account…"])
            expect(
              screen.queryByRole("menuitem", { name: item }),
            ).not.toBeInTheDocument();
        });

        it("renames an account from its row and refuses a label another account shows", async () => {
          const { api, user } = setup();
          await openMenu(user, "Work");
          await user.click(
            await screen.findByRole("menuitem", { name: "Rename account…" }),
          );
          const dialog = await screen.findByRole("dialog");
          await user.clear(within(dialog).getByRole("textbox"));
          await user.type(within(dialog).getByRole("textbox"), "Personal");
          await user.click(within(dialog).getByRole("button", { name: "Save" }));
          expect(await within(dialog).findByRole("alert")).toHaveTextContent(
            "Personal",
          );
          expect(api.renameProviderAccount).not.toHaveBeenCalled();

          await user.clear(within(dialog).getByRole("textbox"));
          await user.type(within(dialog).getByRole("textbox"), "Work 2");
          await user.click(within(dialog).getByRole("button", { name: "Save" }));
          await waitFor(() =>
            expect(api.renameProviderAccount).toHaveBeenCalledTimes(1),
          );
          expect(api.renameProviderAccount).toHaveBeenCalledWith(
            deployment.nodeDid,
            "private-credential-id-Work",
            "Work 2",
          );
          await waitFor(() =>
            expect(screen.queryByRole("dialog")).not.toBeInTheDocument(),
          );
          expectNoConfigWrite(api);
        });

        it("disconnects an account from its row after naming its profiles", async () => {
          const { api, user } = setup();
          await openMenu(user, "Work");
          await user.click(
            await screen.findByRole("menuitem", { name: "Disconnect…" }),
          );
          let dialog = await screen.findByRole("dialog");
          expect(dialog).toHaveTextContent(
            "These profiles use this account and fail their next turn until moved to another backend: Writer",
          );
          await user.click(
            within(dialog).getByRole("button", { name: "Keep connected" }),
          );
          await waitFor(() =>
            expect(screen.queryByRole("dialog")).not.toBeInTheDocument(),
          );
          expect(api.disconnectProviderAccount).not.toHaveBeenCalled();

          await openMenu(user, "Work");
          await user.click(
            await screen.findByRole("menuitem", { name: "Disconnect…" }),
          );
          dialog = await screen.findByRole("dialog");
          await user.click(
            within(dialog).getByRole("button", { name: "Disconnect now" }),
          );
          await waitFor(() =>
            expect(api.disconnectProviderAccount).toHaveBeenCalledTimes(1),
          );
          expect(api.disconnectProviderAccount).toHaveBeenCalledWith(
            deployment.nodeDid,
            "private-credential-id-Work",
          );
          expectNoConfigWrite(api);
        });

        it("removes an account from its row after naming its profiles and backends", async () => {
          const { api, user } = setup();
          await openMenu(user, "Work");
          await user.click(
            await screen.findByRole("menuitem", { name: "Remove account…" }),
          );
          const dialog = await screen.findByRole("alertdialog");
          expect(dialog).toHaveTextContent(
            "These profiles use this account and fail their next turn until moved to another backend: Writer",
          );
          expect(dialog).toHaveTextContent("Deletes its unused backends: Work spare");
          expect(dialog).toHaveTextContent("Keeps the backends a profile uses: Work");
          const remove = within(dialog).getByRole("button", { name: /^Delete / });
          expect(remove).toBeDisabled();
          await user.type(within(dialog).getByRole("textbox"), "Work");
          await user.click(remove);
          await waitFor(() =>
            expect(api.removeProviderAccount).toHaveBeenCalledTimes(1),
          );
          expect(api.removeProviderAccount).toHaveBeenCalledWith(
            deployment.nodeDid,
            "private-credential-id-Work",
          );
          expectNoConfigWrite(api);
        });

        it("offers Remove account, not Delete backend, in an added account's Danger zone", async () => {
          const { user } = setup("claude-work");
          await screen.findByText("Work-identity");
          const zone = screen.getByTestId("danger-zone");
          expect(within(zone).queryByText(/Delete backend/)).not.toBeInTheDocument();
          await user.click(within(zone).getByRole("button", { name: /account/ }));
          expect(await screen.findByRole("alertdialog")).toHaveTextContent(
            "Deletes its unused backends: Work spare",
          );
        });
      });

      describe("rows draw reported usage only, read on open and on Refresh", () => {
        const at = (minutes: number) =>
          new Date(Date.now() + minutes * 60_000).toISOString();
        const window = (label: string, usedPct: number, fields: object = {}) => ({
          label,
          windowMinutes: null,
          usedPct,
          resetsAt: at(133),
          source: "header",
          observedAt: at(-3),
          lastKnown: false,
          ...fields,
        });
        const view_ = (backendId: string, fields: object = {}) => ({
          backendIds: [backendId],
          label: backendId,
          provider: "provider",
          windows: [],
          plan: null,
          note: null,
          readAt: null,
          readError: null,
          read: null,
          ...fields,
        });
        const usage = () => [
          view_("claude-work", {
            windows: [window("7d", 30), window("5h", 81), window("1h", 10)],
          }),
          view_("chatgpt-team", {
            windows: [window("5h", 20, { observedAt: at(-70), lastKnown: true })],
          }),
          view_("chatgpt", { note: "unknown" }),
          view_("local", { note: "not reported" }),
          view_("openrouter", {
            note: "no cap on this key",
            read: "unavailable: throttled",
          }),
          view_("claude", { note: "unknown" }),
          view_("grok-side", { windows: [window("5h", 50)] }),
        ];
        const setup = (item?: string) => {
          const { api, app } = harness();
          api.listProviderAccounts.mockResolvedValue(accounts);
          api.readProviderUsage = vi.fn().mockResolvedValue(usage());
          const view = renderIn(
            app,
            <InferencePanel deployment={rowsDeployment} item={item} />,
          );
          return { api, app, view, user: userEvent.setup() };
        };

        it("reads current usage once on open and not on a snapshot change", async () => {
          const { api, app } = setup();
          await waitFor(() => expect(api.readProviderUsage).toHaveBeenCalledTimes(1));
          expect(api.readProviderUsage).toHaveBeenCalledWith(
            deployment.nodeDid,
            false,
            null,
          );
          await act(async () =>
            publishSnapshot(app, { bootstrap } as unknown as DesktopClientSnapshot),
          );
          expect(api.readProviderUsage).toHaveBeenCalledTimes(1);
        });

        it("reads usage again when opening and reopening a provider page", async () => {
          const { api, view } = setup();
          await screen.findByText("5h 81%");
          view.rerender(
            <InferencePanel deployment={rowsDeployment} item="chatgpt-team" />,
          );
          await waitFor(() => expect(api.readProviderUsage).toHaveBeenCalledTimes(2));
          api.readProviderUsage.mockResolvedValueOnce([
            view_("chatgpt-team", { windows: [window("5h", 42)] }),
          ]);
          view.rerender(<InferencePanel deployment={rowsDeployment} />);
          await screen.findByText("5h 42%");
          view.rerender(
            <InferencePanel deployment={rowsDeployment} item="chatgpt-team" />,
          );
          await waitFor(() => expect(api.readProviderUsage).toHaveBeenCalledTimes(4));
          expect(api.readProviderUsage).toHaveBeenLastCalledWith(
            deployment.nodeDid,
            false,
            null,
          );
        });

        it("drops the previous agent's usage when the agent changes", async () => {
          const { api, view } = setup();
          expect(await screen.findByText("5h 81%")).toBeVisible();
          api.readProviderUsage.mockRejectedValue(new Error("agent not running"));
          view.rerender(
            <InferencePanel
              deployment={{ ...rowsDeployment, nodeDid: "did:key:z6MkTestOther" }}
            />,
          );
          await waitFor(() => expect(api.readProviderUsage).toHaveBeenCalledTimes(2));
          await act(async () => {});
          expect(screen.queryByText("5h 81%")).not.toBeInTheDocument();
        });

        it("keeps a Refresh result over an open read that lands later", async () => {
          const { api, app } = harness();
          api.listProviderAccounts.mockResolvedValue(accounts);
          let land: (views: unknown) => void = () => {};
          api.readProviderUsage = vi
            .fn()
            .mockReturnValueOnce(new Promise((resolve) => (land = resolve)))
            .mockResolvedValueOnce([view_("claude", { windows: [window("5h", 12)] })]);
          renderIn(app, <InferencePanel deployment={rowsDeployment} item="claude" />);
          const user = userEvent.setup();
          await user.click(
            await screen.findByRole("button", { name: "Refresh usage" }),
          );
          expect(await usedRow(12)).toBeVisible();
          await act(async () => land(usage()));
          expect(await usedRow(12)).toBeVisible();
        });

        it("draws the most-used window on a row and no percent without a window", async () => {
          setup();
          expect(await screen.findByText("5h 81%")).toBeVisible();
          expect(screen.getByText("5h 20%")).toBeVisible();
          expect(screen.getAllByText(/^\S+ \d+%$/).map((e) => e.textContent)).toEqual([
            "5h 81%",
            "5h 20%",
          ]);
        });

        it("opens a row with each window's percent, reset, source and age", async () => {
          setup("claude-work");
          for (const pct of [30, 81, 10]) {
            const row = await usedRow(pct);
            expect(row).toHaveTextContent(/resets in 2h1[23]m/);
            expect(row.title).toMatch(/^Resets .+ · from response headers, 3m ago$/);
          }
        });

        it("marks a stale window as last known", async () => {
          setup("chatgpt-team");
          expect((await usedRow(20)).title).toMatch(
            / · from response headers, 1h10m ago · last known$/,
          );
        });

        for (const [item, texts] of [
          ["chatgpt", ["unknown"]],
          ["local", ["not reported"]],
          ["openrouter", ["no cap on this key", "Not read: throttled"]],
        ] as const)
          it(`says why ${item} has no number`, async () => {
            setup(item);
            for (const text of texts)
              expect(await screen.findByText(text)).toBeVisible();
            expect(screen.queryByRole("meter")).not.toBeInTheDocument();
          });

        it("draws no usage for a disabled account", async () => {
          setup("grok-side");
          expect(await screen.findByText("Disabled")).toBeVisible();
          expect(screen.queryByText(/50%/)).not.toBeInTheDocument();
          expect(
            screen.queryByRole("button", { name: "Refresh usage" }),
          ).not.toBeInTheDocument();
        });

        it("Refresh reads the row's provider and redraws from the result", async () => {
          const { api, user, view } = setup("claude");
          await screen.findByText("unknown");
          api.readProviderUsage.mockResolvedValueOnce([
            view_("claude", { windows: [window("5h", 12)] }),
          ]);
          await user.click(screen.getByRole("button", { name: "Refresh usage" }));
          expect(api.readProviderUsage).toHaveBeenLastCalledWith(
            deployment.nodeDid,
            true,
            "claude-subscription",
          );
          expect(await usedRow(12)).toBeVisible();
          view.unmount();

          const openrouter = setup("openrouter");
          await screen.findByText("no cap on this key");
          await openrouter.user.click(
            screen.getByRole("button", { name: "Refresh usage" }),
          );
          expect(openrouter.api.readProviderUsage).toHaveBeenLastCalledWith(
            deployment.nodeDid,
            true,
            null,
          );
        });
      });

      describe("profiles pick accounts by provider and label", () => {
        const pickDeployment = {
          ...rowsDeployment,
          inferenceBackends: [
            ...rowsDeployment.inferenceBackends,
            row("claude-gone", "Gone", "ClaudeCliSubscription", "acct-gone"),
          ],
        };
        const editProfileOn = (backendId: string) => {
          const { api, app } = harness();
          api.listProviderAccounts.mockResolvedValue(accounts);
          renderIn(
            app,
            <ProfileEditor
              deployment={pickDeployment}
              profile={{ ...deployment.inferenceProfiles[0]!, backend_id: backendId }}
            />,
          );
          return userEvent.setup();
        };

        it("the profile backend field names accounts and skips unusable ones", async () => {
          const user = editProfileOn("openrouter");
          await user.click(screen.getByRole("combobox", { name: "Backend" }));
          expect(
            await screen.findByRole("option", { name: /^Work\s*Anthropic \/ Claude$/ }),
          ).toBeVisible();
          expect(
            screen.getByRole("option", { name: /^Personal\s*Anthropic \/ Claude$/ }),
          ).toBeVisible();
          expect(
            screen.getByRole("option", { name: /^Grok\s*Grok \/ xAI$/ }),
          ).toBeVisible();
          expect(
            screen.queryByRole("option", { name: /^Side/ }),
          ).not.toBeInTheDocument();
          expect(
            screen.queryByRole("option", { name: /^Gone/ }),
          ).not.toBeInTheDocument();
        });

        it("the profile backend field keeps an unusable backend that is the current one", async () => {
          const user = editProfileOn("grok-side");
          await user.click(screen.getByRole("combobox", { name: "Backend" }));
          await screen.findByRole("option", { name: /^Work/ });
          expect(screen.getByRole("option", { name: /^Side/ })).toBeVisible();
          expect(
            screen.queryByRole("option", { name: /^Gone/ }),
          ).not.toBeInTheDocument();
        });

        const personalOff = accounts.map((a) =>
          a.label === "Personal" ? { ...a, enabled: false } : a,
        );
        it("new profile preselects the first enabled account, skipping a disabled first one", () => {
          expect(
            newProfileDocument(rowsDeployment, undefined, personalOff).backend_id,
          ).toBe("claude-work");
        });

        it("new profile preselects the asked backend when its account is usable", () => {
          expect(
            newProfileDocument(rowsDeployment, "claude-work", personalOff).backend_id,
          ).toBe("claude-work");
        });

        it("new profile preselects another backend when the asked one's account is disabled", () => {
          expect(
            newProfileDocument(rowsDeployment, "claude", personalOff).backend_id,
          ).toBe("claude-work");
        });

        it("a new profile sheet drafts from the accounts loaded before it opens", async () => {
          const { api, app } = harness();
          api.listProviderAccounts.mockResolvedValue(personalOff);
          const sheet = (open: boolean) => (
            <ProfileSheet deployment={rowsDeployment} open={open} onClose={vi.fn()} />
          );
          const view = renderIn(app, sheet(false));
          await waitFor(() => expect(api.listProviderAccounts).toHaveBeenCalled());
          await act(async () => {});
          view.rerender(sheet(true));
          expect(
            await screen.findByRole("combobox", { name: "Backend" }),
          ).toHaveTextContent(/^Work/);
        });

        it("new profile preselects the provider's first account in resolver order", () => {
          const workFirst = [accounts[1]!, accounts[0]!, ...accounts.slice(2)];
          expect(
            newProfileDocument(rowsDeployment, undefined, workFirst).backend_id,
          ).toBe("claude-work");
        });
      });
    });
  });

  it("does not treat a disabled subscription credential as signed in", async () => {
    const { api, app } = harness();
    api.listProviderAccounts.mockResolvedValue([
      {
        provider: "xai-oauth",
        enabled: false,
        credentialId: "disabled-credential",
      },
    ]);
    renderIn(
      app,
      <InferencePanel
        deployment={{
          ...deployment,
          inferenceBackends: [
            {
              ...deployment.inferenceBackends[0]!,
              providerKind: "XaiGrokOAuth",
            },
          ],
        }}
      />,
    );
    expect(await screen.findByText(/disabled/)).toBeVisible();
  });

  it("says nothing of the login for a switched-off backend, its switch says it", async () => {
    const { api, app } = harness();
    api.listProviderAccounts.mockResolvedValue([
      { provider: "xai-oauth", enabled: true, credentialId: "signed-in-credential" },
    ]);
    renderIn(
      app,
      <InferencePanel
        deployment={{
          ...deployment,
          inferenceBackends: [
            {
              ...deployment.inferenceBackends[0]!,
              providerKind: "XaiGrokOAuth",
              enabled: false,
            },
          ],
        }}
      />,
    );
    expect(await screen.findByText("· Subscription")).toBeVisible();
    expect(screen.queryByText(/signed in|· off/)).not.toBeInTheDocument();
  });

  it("shows runtime execution defaults and backend model choices without expanding advanced settings", async () => {
    const { api, app } = harness();
    api.getInferenceSetupCatalog = vi.fn().mockResolvedValue({
      executionDefaults: {
        maxTurns: 250,
        maxTotalTokens: null,
        streamBatchMs: 100,
        streamLivenessSecs: 1800,
        providerIdleSecs: 300,
        deadlineSecs: 86400,
      },
    });
    renderIn(app, <ProfilesPanel deployment={deployment} item="profile-a" />);
    await waitFor(() => expect(screen.getByLabelText("Max turns")).toHaveValue("250"));
    await replace("Max turns", "200");
    expect(screen.getByLabelText("Max turns")).toHaveValue("200");
    expect(screen.getByRole("combobox", { name: "Model" })).toBeVisible();
    expect(
      screen.queryByRole("button", { name: "Advanced settings" }),
    ).not.toBeInTheDocument();
  });

  it("keeps a profile whose backend is gone on the Providers page", async () => {
    const { api, app } = harness();
    api.getInferenceSetupCatalog = vi.fn().mockResolvedValue({ providers: [] });
    const orphan = {
      ...deployment.inferenceProfiles[0]!,
      profile_id: "profile-orphan",
      display_name: "Orphaned profile",
      backend_id: "backend-deleted",
    };
    renderIn(
      app,
      <ProfilesPanel
        deployment={{
          ...deployment,
          inferenceProfiles: [...deployment.inferenceProfiles, orphan],
        }}
      />,
    );
    expect(await screen.findByText("Orphaned profile")).toBeInTheDocument();
    expect(screen.getAllByText("Backend is missing").length).toBeGreaterThan(0);
  });

  it("says when the provider catalog cannot be read and reads it again on Retry", async () => {
    const { api, app } = harness();
    api.getInferenceSetupCatalog = vi
      .fn()
      .mockRejectedValueOnce(new Error("catalog offline"))
      .mockResolvedValueOnce({ providers: [] });
    renderIn(app, <InferencePanel deployment={deployment} />);
    expect(await screen.findByRole("alert")).toHaveTextContent("catalog offline");
    await userEvent.setup().click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    expect(api.getInferenceSetupCatalog).toHaveBeenCalledTimes(2);
  });

  it("opens shared provider setup without eagerly creating a blank backend", async () => {
    const { api, app } = harness();
    api.getInferenceSetupCatalog = vi.fn().mockResolvedValue(openAiCatalog);
    renderRouted(app, { ...nodeRoute, section: "inference" }, (route) => (
      <InferencePanel deployment={deployment} item={itemOf(route)} />
    ));
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "New backend" }));
    await user.click(await screen.findByRole("menuitem", { name: "OpenAI" }));
    expect(await screen.findByRole("heading", { name: "Set up OpenAI" })).toBeVisible();
    expect(api.getInferenceSetupCatalog).toHaveBeenCalled();
    expect(api.saveBackendConfig).not.toHaveBeenCalled();
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
  });

  it("opens setup only for a provider it knows, whatever the route names", () => {
    const { app } = harness();
    renderIn(app, <InferencePanel deployment={deployment} item="~add:constructor" />);
    expect(screen.queryByTestId("inference-setup-panel")).toBeNull();
  });

  it("leaves a provider's setup with Back, to the providers it was opened from", async () => {
    const { api, app } = harness();
    api.getInferenceSetupCatalog = vi.fn().mockResolvedValue(openAiCatalog);
    const providers = { ...nodeRoute, section: "profiles" };
    const view = renderRouted(app, providers, (route) => (
      <InferencePanel deployment={deployment} item={itemOf(route)} />
    ));
    const user = userEvent.setup();
    const open = async () => {
      await user.click(screen.getByRole("button", { name: "New backend" }));
      await user.click(await screen.findByRole("menuitem", { name: "OpenAI" }));
      await screen.findByRole("heading", { name: "Set up OpenAI" });
    };

    await open();
    act(() => view.nav().back());
    expect(view.nav().route).toEqual(providers);
    expect(screen.queryByRole("heading", { name: "Set up OpenAI" })).toBeNull();
    act(() => view.nav().forward());
    expect(await screen.findByRole("heading", { name: "Set up OpenAI" })).toBeVisible();

    await user.click(screen.getByRole("button", { name: "Back" }));
    expect(view.nav().route).toEqual(providers);
    expect(view.nav().canBack).toBe(false);
    await open();
    expect(view.nav().canBack).toBe(true);
  });

  it("counts session-starting background rows apart from background jobs", async () => {
    const { api, app } = harness();
    api.fetchOperationsSnapshot.mockResolvedValue({
      backgroundedTools: [
        { toolCallId: "call-session", toolName: "agent", startsSession: true },
        { toolCallId: "call-job-a", toolName: "shell", startsSession: false },
        { toolCallId: "call-job-b", toolName: "shell", startsSession: false },
      ],
    });
    renderIn(app, <AgentPanel deployment={deployment} />);
    expect(await screen.findByText(/1 session call · 2 background jobs/)).toBeVisible();
  });

  it("requires the node identity fields and saves editable node tags", async () => {
    const { api, app } = harness();
    renderIn(app, <AgentPanel deployment={deployment} />);
    expectFields(["Display name", "Default agent", "Enabled", "Tags"]);

    const user = await replace("Display name", " ");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Display name is required",
    );
    expect(api.saveNodeConfig).not.toHaveBeenCalled();

    await replace("Display name", "Acceptance Agent");
    await replace("Tags", "acceptance");
    /* an input method's Enter only confirms its text */
    fireEvent.keyDown(screen.getByLabelText("Tags"), { key: "Enter", keyCode: 229 });
    expect(screen.getByLabelText("Tags")).toHaveValue("acceptance");
    await user.type(screen.getByLabelText("Tags"), "{Enter}desktop{Enter}");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveNodeConfig).toHaveBeenCalledWith(
      expect.objectContaining({
        document: expect.objectContaining({
          display_name: "Acceptance Agent",
          tags: ["acceptance", "desktop"],
        }),
      }),
    );
  });

  it("keeps the node's avatar when its settings are saved", async () => {
    const { api, app } = harness();
    renderIn(
      app,
      <AgentPanel
        deployment={{
          ...deployment,
          nodeConfig: { node_did: deployment.nodeDid, avatar: "12" },
        }}
      />,
    );
    const user = await replace("Display name", "Renamed node");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveNodeConfig).toHaveBeenLastCalledWith(
      expect.objectContaining({
        document: expect.objectContaining({ avatar: "12" }),
      }),
    );
  });

  it("rolls the node's portrait into the form, to save with it or set aside", async () => {
    vi.stubGlobal(
      "Image",
      class {
        src = "";
        decode = () => Promise.resolve();
      },
    );
    const { api, app } = harness();
    renderIn(
      app,
      <AgentPanel
        deployment={{
          ...deployment,
          nodeConfig: { node_did: deployment.nodeDid, avatar: "12" },
        }}
      />,
    );
    const user = userEvent.setup();
    const portrait = screen.getByRole("button", { name: "Roll a new avatar" });
    const rolled = async () => {
      await user.click(portrait);
      return waitFor(() => {
        const reel = portrait.querySelectorAll("img");
        expect(reel.length).toBeGreaterThan(2);
        return reel[reel.length - 1].getAttribute("src")!.replace(/\D/g, "");
      });
    };

    await rolled();
    expect(api.saveNodeConfig).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveNodeConfig).not.toHaveBeenCalled();

    const kept = await rolled();
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveNodeConfig).toHaveBeenCalledTimes(1);
    expect(api.saveNodeConfig).toHaveBeenCalledWith(
      expect.objectContaining({ document: expect.objectContaining({ avatar: kept }) }),
    );
    vi.unstubAllGlobals();
  });

  it("preserves the node chunking and edits its request-hop limit", async () => {
    const { api, app } = harness();
    renderIn(
      app,
      <AgentPanel
        deployment={{
          ...deployment,
          nodeConfig: {
            node_did: deployment.nodeDid,
            max_request_hop: 4,
            memory_chunking: { session_chars: 1500 },
          },
        }}
      />,
    );
    expect(screen.getByLabelText("Maximum request hop")).toHaveValue("4");
    const user = await replace("Display name", "Renamed node");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveNodeConfig).toHaveBeenLastCalledWith(
      expect.objectContaining({
        document: expect.objectContaining({
          max_request_hop: 4,
          memory_chunking: { session_chars: 1500 },
        }),
      }),
    );
    await replace("Maximum request hop", "-1");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(screen.getByRole("alert")).toHaveTextContent("Enter a whole number");
    expect(api.saveNodeConfig).toHaveBeenCalledTimes(1);
    await replace("Maximum request hop", "0");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveNodeConfig).toHaveBeenLastCalledWith(
      expect.objectContaining({
        document: expect.objectContaining({ max_request_hop: 0 }),
      }),
    );
  });

  it("validates and saves every behavior-owned setting without changing Setup", async () => {
    const { api, app } = harness();
    renderIn(app, <AgentsPanel deployment={deployment} agentDid="ops" />);
    expectFields([
      "Display name",
      "Description",
      "System prompt",
      "Inference profile",
      "Request workers",
      "Wait cap",
      "Tags",
    ]);
    const user = await replace("Display name", " ");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Give the agent a name.",
    );
    expect(api.saveAgentConfig).not.toHaveBeenCalled();
  });

  it("rejects out-of-range request worker counts and saves a valid one", async () => {
    const { api, app } = harness();
    renderIn(app, <AgentsPanel deployment={deployment} agentDid="ops" />);
    expect(screen.getByPlaceholderText("Default (16)")).toBeInTheDocument();
    const user = await replace("Request workers", "0");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Enter a whole number from 1 to 256.",
    );
    await replace("Request workers", "257");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Enter a whole number from 1 to 256.",
    );
    expect(api.patchConfigComponents).not.toHaveBeenCalled();
    expect(api.saveAgentConfig).not.toHaveBeenCalled();
    await replace("Request workers", "24");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      const calls = [
        ...api.patchConfigComponents.mock.calls,
        ...api.saveAgentConfig.mock.calls,
      ];
      expect(JSON.stringify(calls)).toContain('"request_workers":24');
    });
  });

  it("rejects an out-of-range wait cap and saves a valid one", async () => {
    const { api, app } = harness();
    renderIn(app, <AgentsPanel deployment={deployment} agentDid="ops" />);
    expect(screen.getByPlaceholderText("Default (the workers)")).toBeInTheDocument();
    const user = await replace("Wait cap", "257");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Enter a whole number from 0 to 256.",
    );
    expect(api.patchConfigComponents).not.toHaveBeenCalled();
    expect(api.saveAgentConfig).not.toHaveBeenCalled();
    await replace("Wait cap", "0");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      const calls = [
        ...api.patchConfigComponents.mock.calls,
        ...api.saveAgentConfig.mock.calls,
      ];
      expect(JSON.stringify(calls)).toContain('"wait_cap":0');
    });
  });

  it("opens a new behavior as an unsaved draft and saves it with the Agent document's enabled default", async () => {
    const { api, app } = harness();
    renderRouted(app, agentsRoute, (route) => (
      <AgentsPanel deployment={deployment} agentDid={itemOf(route)} />
    ));
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "New agent" }));

    expect(screen.getByLabelText("Display name")).toHaveValue("");
    expect(api.saveAgentConfig).not.toHaveBeenCalled();
    expect(api.applyConfigComponents).not.toHaveBeenCalled();

    await user.type(screen.getByLabelText("Display name"), "Reviewer");
    await user.click(screen.getByRole("button", { name: "Create" }));
    await waitFor(() => expect(api.applyConfigComponents).toHaveBeenCalledTimes(1));
    const request = api.applyConfigComponents.mock.calls[0][0];
    expect(request.document.agents).toEqual([
      expect.objectContaining({
        display_name: "Reviewer",
        context_id: request.document.contexts[0].context_id,
      }),
    ]);
    expect(request.document.agents[0]).not.toHaveProperty("enabled");
    expect(api.saveAgentConfig).not.toHaveBeenCalled();
  });

  it("keeps a new agent's draft in the history until it is saved", async () => {
    const { app } = harness();
    const view = renderRouted(app, agentsRoute, (route) => (
      <AgentsPanel deployment={deployment} agentDid={itemOf(route)} />
    ));
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "New agent" }));
    act(() => view.nav().back());
    expect(view.nav().route).toEqual(agentsRoute);
    expect(screen.queryByLabelText("Display name")).toBeNull();
    act(() => view.nav().forward());
    expect(screen.getByLabelText("Display name")).toHaveValue("");

    await user.click(screen.getByRole("button", { name: "Agents" }));
    expect(view.nav().route).toEqual(agentsRoute);
    expect(view.nav().canBack).toBe(false);

    await user.click(screen.getByRole("button", { name: "New agent" }));
    await user.type(screen.getByLabelText("Display name"), "Reviewer");
    await user.click(screen.getByRole("button", { name: "Create" }));
    await waitFor(() =>
      expect(view.nav().route).toEqual({
        ...agentsRoute,
        item: expect.not.stringMatching(/^~/),
      }),
    );
    act(() => view.nav().back());
    expect(view.nav().route).toEqual(agentsRoute);
    expect(view.nav().canBack).toBe(false);
  });

  it("keeps a new behavior's draft open on a failed save and retries the same context", async () => {
    const { api, app } = harness();
    api.applyConfigComponents
      .mockRejectedValueOnce(new Error("bridge offline"))
      .mockResolvedValueOnce({});
    const onSaved = vi.fn();
    renderIn(
      app,
      <AgentEditor
        deployment={deployment}
        agent={newAgentView(deployment)}
        draft={{ onSaved, onCancel: vi.fn() }}
      />,
    );
    const user = userEvent.setup();
    await user.type(screen.getByLabelText("Display name"), "Reviewer");
    await user.click(screen.getByRole("button", { name: "Create" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("bridge offline");
    expect(onSaved).not.toHaveBeenCalled();
    expect(screen.getByLabelText("Display name")).toHaveValue("Reviewer");

    await user.click(screen.getByRole("button", { name: "Create" }));
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1));
    const [first, second] = api.applyConfigComponents.mock.calls.map(
      (call) => call[0].document.contexts[0].context_id,
    );
    expect(second).toBe(first);
    expect(api.provisionAgentIdentity).toHaveBeenCalledTimes(1);
    const [firstAgent, secondAgent] = api.applyConfigComponents.mock.calls.map(
      (call) => call[0].document.agents[0],
    );
    expect(secondAgent.agent_did).toBe(firstAgent.agent_did);
    expect(secondAgent.creation_nonce).toBe(firstAgent.creation_nonce);
  });

  it("creates a prefilled new profile as it stands, and closes only on success", async () => {
    const { api, app } = harness();
    api.applyConfigComponents
      .mockRejectedValueOnce(new Error("write refused"))
      .mockResolvedValueOnce({});
    const onSaved = vi.fn();
    const profile = {
      ...newProfileDocument(deployment, "backend-a"),
      model_name: deployment.inferenceProfiles[0]!.model_name,
      backend_id: deployment.inferenceProfiles[0]!.backend_id,
    };
    renderIn(
      app,
      <ProfileEditor
        deployment={deployment}
        profile={profile}
        draft={{ onSaved, onCancel: vi.fn() }}
        embedded
      />,
    );
    const user = userEvent.setup();
    await waitFor(() =>
      expect(api.getInferenceBackendRecommendation).toHaveBeenCalled(),
    );
    await act(async () => {
      await Promise.resolve();
    });
    const create = screen.getByRole("button", { name: "Create" });
    expect(create).toBeEnabled();

    await user.click(create);
    expect(await screen.findByRole("alert")).toHaveTextContent("write refused");
    expect(onSaved).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "Create" }));
    await waitFor(() => expect(onSaved).toHaveBeenCalledWith(profile.profile_id));
    expect(api.applyConfigComponents).toHaveBeenCalledTimes(2);
    expect(
      api.applyConfigComponents.mock.calls[1][0].document.inference_profiles,
    ).toEqual([expect.objectContaining({ profile_id: profile.profile_id })]);
  });

  it("turns an agent on or off from its row with a patch of enabled alone", async () => {
    const { api, app } = harness();
    renderIn(app, <AgentsPanel deployment={deployment} />);
    const ops = deployment.agents.find((b) => b.agentDid === "ops")!;
    const toggle = screen.getAllByRole("switch", {
      name: `${ops.displayName} is ${ops.enabled ? "enabled" : "disabled"}`,
    })[0]!;
    await userEvent.setup().click(toggle);
    await waitFor(() =>
      expect(api.patchConfigComponents).toHaveBeenCalledWith({
        nodeDid: deployment.nodeDid,
        patches: [
          {
            collection: "Agent",
            id: "ops",
            changes: { enabled: !ops.enabled },
          },
        ],
      }),
    );
    expect(api.saveAgentConfig).not.toHaveBeenCalled();
  });

  it("makes an agent the node's default from its row menu", async () => {
    const { api, app } = harness();
    renderIn(app, <AgentsPanel deployment={deployment} />);
    const user = userEvent.setup();
    const ops = deployment.agents.find((b) => b.agentDid === "ops")!;
    await user.click(
      screen.getAllByRole("button", { name: `More for ${ops.displayName}` })[0]!,
    );
    await user.click(await screen.findByRole("menuitem", { name: "Make default" }));
    await waitFor(() =>
      expect(api.setDefaultAgent).toHaveBeenCalledWith({
        nodeDid: deployment.nodeDid,
        agentDid: "ops",
      }),
    );
    expect(api.saveNodeConfig).not.toHaveBeenCalled();
  });

  it("says what an agent and a context each control, and links between them", () => {
    const { app } = harness();
    const agents = renderIn(app, <AgentsPanel deployment={deployment} />);
    const agentsIntro = screen.getByTestId("agents-intro");
    expect(agentsIntro).toHaveTextContent("An agent chooses the model and a context");
    expect(within(agentsIntro).getByRole("link", { name: "Contexts" })).toHaveAttribute(
      "href",
      href({ name: "agent", nodeDid: deployment.nodeDid, section: "contexts" }),
    );
    agents.unmount();
    renderIn(app, <ContextsPanel deployment={deployment} />);
    expect(screen.getByTestId("contexts-intro")).toHaveTextContent(
      "its system prompt is sent with every request",
    );
    expect(screen.getByRole("link", { name: "Agents" })).toHaveAttribute(
      "href",
      href({ name: "agent", nodeDid: deployment.nodeDid, section: "agents" }),
    );
  });

  describe("a default agent is enabled", () => {
    const withOps = (changes: Partial<(typeof deployment.agents)[number]>) => ({
      ...deployment,
      agents: deployment.agents.map((b) =>
        b.agentDid === "ops" ? { ...b, ...changes } : b,
      ),
    });

    it("makes a disabled agent the default and enables it in one call", async () => {
      const { api, app } = harness();
      renderIn(app, <AgentsPanel deployment={withOps({ enabled: false })} />);
      const user = userEvent.setup();
      await user.click(screen.getAllByRole("button", { name: "More for Ops" })[0]!);
      const item = await screen.findByRole("menuitem", { name: /^Make default/ });
      expect(item).toHaveTextContent("Also enables it");
      await user.click(item);
      await waitFor(() =>
        expect(api.setDefaultAgent).toHaveBeenCalledWith({
          nodeDid: deployment.nodeDid,
          agentDid: "ops",
        }),
      );
      expect(api.patchConfigComponents).not.toHaveBeenCalled();
      expect(api.saveNodeConfig).not.toHaveBeenCalled();
    });

    it("offers Default to a disabled agent with no instructions", async () => {
      const { api, app } = harness();
      renderIn(
        app,
        <AgentsPanel deployment={withOps({ enabled: false, contextId: null })} />,
      );
      const user = userEvent.setup();
      await user.click(screen.getAllByRole("button", { name: "More for Ops" })[0]!);
      const item = await screen.findByRole("menuitem", { name: /^Make default/ });
      expect(item).not.toHaveAttribute("aria-disabled");
      await user.click(item);
      await waitFor(() =>
        expect(api.setDefaultAgent).toHaveBeenCalledWith({
          nodeDid: deployment.nodeDid,
          agentDid: "ops",
        }),
      );
    });

    it("refuses to turn off the current default and explains why", async () => {
      const { api, app } = harness();
      renderIn(app, <AgentsPanel deployment={deployment} />);
      const toggle = screen.getAllByRole("switch", { name: "Default is enabled" })[0]!;
      expect(toggle).toHaveAttribute("aria-disabled", "true");
      expect(toggle).toHaveAttribute(
        "aria-description",
        "The default agent stays enabled. Choose another default before turning it off.",
      );
      await userEvent.setup().click(toggle);
      expect(api.patchConfigComponents).not.toHaveBeenCalled();
      expect(
        screen.getAllByRole("switch", { name: "Ops is enabled" })[0],
      ).toBeEnabled();
    });

    it("sets a new node default in one call before saving the other fields", async () => {
      const { api, app } = harness();
      renderIn(app, <AgentPanel deployment={withOps({ enabled: false })} />);
      const user = userEvent.setup();
      await user.click(screen.getByRole("combobox", { name: "Default agent" }));
      await user.click(await screen.findByRole("option", { name: /^Ops/ }));
      await user.click(screen.getByRole("button", { name: "Save" }));
      await waitFor(() => expect(api.saveNodeConfig).toHaveBeenCalled());
      expect(api.setDefaultAgent).toHaveBeenCalledWith({
        nodeDid: deployment.nodeDid,
        agentDid: "ops",
      });
      expect(api.setDefaultAgent.mock.invocationCallOrder[0]).toBeLessThan(
        api.saveNodeConfig.mock.invocationCallOrder[0]!,
      );
      expect(api.patchConfigComponents).not.toHaveBeenCalled();
    });

    it("shows the publication refusal when a default cannot be set", async () => {
      const { api, app } = harness();
      api.setDefaultAgent.mockRejectedValue(
        new Error(
          'Agent ops field context_id references missing AgentContext "gone" within node_did did:key:z6MkAgent',
        ),
      );
      renderIn(app, <AgentPanel deployment={withOps({ enabled: false })} />);
      const user = userEvent.setup();
      await user.click(screen.getByRole("combobox", { name: "Default agent" }));
      await user.click(await screen.findByRole("option", { name: /^Ops/ }));
      await user.click(screen.getByRole("button", { name: "Save" }));
      expect(await screen.findByRole("alert")).toHaveTextContent(
        "references missing AgentContext",
      );
      expect(api.saveNodeConfig).not.toHaveBeenCalled();
    });
  });

  it("patches only the changed context field and the agent in one call", async () => {
    const { api, app } = harness();
    renderIn(app, <AgentsPanel deployment={deployment} agentDid="ops" />);
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Raw" }));
    const prompt = screen.getByLabelText("System prompt");
    await user.clear(prompt);
    await user.type(prompt, "Watch the fleet");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.patchConfigComponents).toHaveBeenCalledTimes(1));
    const { patches } = api.patchConfigComponents.mock.calls[0][0];
    expect(patches[0]).toEqual({
      collection: "AgentContext",
      id: "context-b",
      changes: { system_prompt: "Watch the fleet" },
    });
    expect(patches[1]).toEqual(
      expect.objectContaining({ collection: "Agent", id: "ops" }),
    );
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
    expect(api.saveAgentConfig).not.toHaveBeenCalled();
  });

  it("says when the runtime's execution defaults cannot be read", async () => {
    const { api, app } = harness();
    api.getInferenceSetupCatalog = vi.fn().mockRejectedValue(new Error("no catalog"));
    renderIn(app, <ProfilesPanel deployment={deployment} item="profile-a" />);
    expect(
      await screen.findByText(
        /Couldn’t read the runtime’s execution defaults: no catalog/,
      ),
    ).toBeInTheDocument();
  });

  it("creates an automation off when the bridge says its behavior cannot run", async () => {
    const { app } = harness();
    const blocked = {
      ...deployment,
      nodeReadiness: {
        ...deployment.nodeReadiness,
        agents: [
          {
            state: "unavailable",
            agentDid: "default",
            reason: "credentials_required",
          },
          { state: "ready", agentDid: "ops" },
        ],
      },
    } as typeof deployment;
    renderIn(app, <TasksPanel deployment={blocked} item="task-a" />);
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Schedule" }));
    const dialog = await screen.findByRole("dialog", { name: "When it runs" });
    expect(
      within(dialog).getByRole("checkbox", { name: "Turn on now" }),
    ).toHaveAttribute("aria-disabled", "true");
  });

  it.each([
    {
      section: "skills",
      label: "New skill",
      save: "Create skill",
      write: "saveSkillConfig",
      fill: "Name",
      panel: (item?: string) => <SkillsPanel deployment={deployment} item={item} />,
    },
    {
      section: "tools",
      label: "New tools",
      save: "Create",
      write: "saveToolsConfig",
      panel: (item?: string) => <ToolsPanel deployment={deployment} item={item} />,
    },
    {
      section: "schedules",
      label: "New schedule",
      save: "Create schedule",
      write: "saveScheduleConfig",
      panel: (item?: string) => <SchedulesPanel deployment={deployment} item={item} />,
    },
    {
      section: "event-sources",
      label: "New event source",
      save: "Create event source",
      write: "saveEventSourceConfig",
      panel: (item?: string) => (
        <EventSourcesPanel deployment={deployment} item={item} />
      ),
    },
    {
      section: "tool-services",
      label: "New remote tools",
      save: "Add remote tools",
      write: "saveToolServiceConfig",
      panel: (item?: string) => (
        <ToolServicesPanel deployment={deployment} item={item} />
      ),
    },
  ] as const)(
    "$label opens a draft that writes nothing until it is saved",
    async ({ section, label, save, write, fill, panel }) => {
      const { api, app } = harness();
      const list = { ...nodeRoute, section };
      const view = renderRouted(app, list, (route) => panel(itemOf(route)));
      const user = userEvent.setup();

      await user.click(screen.getByRole("button", { name: label }));
      expect(screen.getByTestId("new-item-page")).toBeTruthy();
      expect(api[write]).not.toHaveBeenCalled();

      await user.click(screen.getByRole("button", { name: "Cancel" }));
      expect(view.nav().route).toEqual(list);
      expect(api[write]).not.toHaveBeenCalled();

      await user.click(screen.getByRole("button", { name: label }));
      if (fill) await user.type(screen.getByLabelText(fill), "Made here");
      await user.click(screen.getByRole("button", { name: save }));
      await waitFor(() => expect(api[write]).toHaveBeenCalledTimes(1));
      await waitFor(() =>
        expect(view.nav().route).toEqual({
          ...list,
          item: expect.not.stringMatching(/^~/),
        }),
      );
    },
  );

  it("uses the real context delete command and never a replacement-list apply", async () => {
    const { api, app } = harness();
    renderIn(app, <ContextsPanel deployment={deployment} item="context-b" />);
    expect(screen.getByRole("link", { name: "Ops" })).toHaveAttribute(
      "href",
      href({
        name: "agent",
        nodeDid: deployment.nodeDid,
        section: "agents",
        item: "ops",
      }),
    );
    expectFields([
      "Display name",
      "Description",
      "System prompt",
      "Tools",
      "Compaction",
      "Tags",
    ]);
    expect(screen.getByRole("combobox", { name: "Skills" })).toBeInTheDocument();
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Delete context" }));
    expect(api.deleteContextConfig).not.toHaveBeenCalled();
    expect(
      screen.getByText(/Ops uses it and will be left without a context/),
    ).toBeInTheDocument();
    const confirm = screen.getByRole("textbox", {
      name: "Type Ops context to confirm",
    });
    await user.type(confirm, "wrong");
    expect(screen.getByRole("button", { name: "Delete context" })).toBeDisabled();
    await user.clear(confirm);
    await user.type(confirm, "Ops context");
    /* an input method's Enter only confirms its text */
    fireEvent.keyDown(confirm, { key: "Enter", keyCode: 229 });
    expect(api.deleteContextConfig).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Delete context" }));
    expect(api.deleteContextConfig).toHaveBeenCalledWith({
      contextId: "context-b",
      nodeDid: deployment.nodeDid,
    });
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
  });

  it("creates only the new behavior's context and represents empty lists as null", async () => {
    const { api, app } = harness();
    renderRouted(app, agentsRoute, (route) => (
      <AgentsPanel deployment={deployment} agentDid={itemOf(route)} />
    ));
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "New agent" }));
    await user.type(screen.getByLabelText("Display name"), "Reviewer");
    await user.click(screen.getByRole("button", { name: "Create" }));

    await waitFor(() => expect(api.applyConfigComponents).toHaveBeenCalledTimes(1));
    const request = api.applyConfigComponents.mock.calls[0][0];
    expect(request.document.contexts).toHaveLength(1);
    expect(request.document.contexts[0]).toEqual(
      expect.objectContaining({ skill_ids: null, tags: null }),
    );
  });

  it("labels unnamed agent tools readably and persists an inline rename", async () => {
    const { api, app } = harness();
    const ownerDid = "did:key:z6MkToolsOwner";
    const tools: (typeof deployment.tools)[number] = {
      ...deployment.tools[0]!,
      tools_id: `${ownerDid}:tools`,
      display_name: null,
    };
    const orphanTools: (typeof deployment.tools)[number] = {
      ...deployment.tools[1]!,
      tools_id: "did:key:z6MkMissingOwner:tools",
      display_name: null,
    };
    const agent = {
      ...deployment.agents[0]!,
      agentDid: ownerDid,
      displayName: "Owner agent",
      contextId: "context-owner",
    };
    const context = {
      ...deployment.contexts[0]!,
      context_id: "context-owner",
      tools_id: tools.tools_id,
    };
    const view = {
      ...deployment,
      agents: [agent],
      agentConfigs: [
        {
          ...deployment.agentConfigs[0]!,
          agent_did: ownerDid,
          display_name: "Owner agent",
          context_id: "context-owner",
        },
      ],
      contexts: [context],
      tools: [tools, orphanTools],
    };
    api.patchConfigComponents.mockImplementation(async (request) => {
      for (const patch of request.patches) {
        if (patch.collection === "Tools" && patch.id === tools.tools_id) {
          tools.display_name = patch.changes.display_name as string;
        }
      }
      return {};
    });

    const rendered = renderIn(app, <AgentEditor deployment={view} agent={agent} />);
    const user = userEvent.setup();
    const picker = screen.getByRole("combobox", { name: "Tools" });
    expect(picker).toHaveTextContent("Owner agent");
    expect(picker).not.toHaveTextContent("did:key");

    await user.click(picker);
    const options = await screen.findAllByRole("option");
    const optionText = options.map((option) => option.textContent ?? "").join(" ");
    expect(optionText).not.toContain("did:key");
    expect(optionText).toContain("Unnamed tools");
    await user.keyboard("{Escape}");

    await user.click(screen.getByRole("button", { name: "Rename Owner agent" }));
    const field = screen.getByRole("textbox", { name: "Rename Owner agent" });
    await user.clear(field);
    await user.type(field, "Owner tools");
    /* an input method's Enter only confirms its text */
    fireEvent.keyDown(field, { key: "Enter", keyCode: 229 });
    expect(field).toHaveFocus();
    await user.keyboard("{Enter}");
    await waitFor(() =>
      expect(api.patchConfigComponents).toHaveBeenCalledWith({
        nodeDid: view.nodeDid,
        patches: [
          {
            collection: "Tools",
            id: tools.tools_id,
            changes: { display_name: "Owner tools" },
          },
        ],
      }),
    );
    rendered.rerender(
      <AgentEditor
        deployment={{
          ...view,
          tools: [{ ...tools, display_name: "Owner tools" }, orphanTools],
        }}
        agent={agent}
      />,
    );
    expect(screen.getByRole("combobox", { name: "Tools" })).toHaveTextContent(
      "Owner tools",
    );
  });

  it("rejects invalid backend endpoints and capacity before writing", async () => {
    const { api, app } = harness();
    renderIn(app, <InferencePanel deployment={deployment} item="backend-a" />);
    expectFields([
      "Name",
      "Provider kind",
      "OpenAI wire API",
      "API key env var",
      "API key",
      "Endpoint",
      "Connect timeout seconds",
      "Discovery timeout seconds",
      "Plugin request timeout seconds",
      "Client version",
      "Max concurrent",
      "Max queue depth",
      "Enabled",
      "Tags",
    ]);
    const user = await replace("Endpoint", "file:///tmp/model");
    await replace("Max concurrent", "0");
    await user.click(screen.getByRole("button", { name: "Save" }));
    const alerts = screen.getAllByRole("alert").map((alert) => alert.textContent);
    expect(alerts).toEqual([
      "Endpoint must use http or https",
      "Max concurrent must be 1 or more",
    ]);
    expect(screen.getByLabelText("Endpoint")).toHaveFocus();
    expect(api.patchConfigComponents).not.toHaveBeenCalled();
  });

  it("shows a backend's configured client version and request timeout and saves edits to them", async () => {
    const { api, app } = harness();
    renderIn(
      app,
      <InferencePanel
        item="backend-a"
        deployment={{
          ...deployment,
          inferenceBackends: [
            {
              ...deployment.inferenceBackends[0]!,
              clientVersion: "1.2.3",
              requestTimeoutSecs: 45,
            },
          ],
        }}
      />,
    );
    expect(screen.getByLabelText("Client version")).toHaveValue("1.2.3");
    expect(screen.getByLabelText("Plugin request timeout seconds")).toHaveValue("45");
    const user = await replace("Client version", "1.2.4");
    await replace("Plugin request timeout seconds", "90");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.patchConfigComponents).toHaveBeenCalledTimes(1));
    const { patches } = api.patchConfigComponents.mock.calls[0][0];
    expect(patches[0].changes).toEqual(
      expect.objectContaining({ client_version: "1.2.4", request_timeout_secs: 90 }),
    );
  });

  it("asks in the shared dialog before disconnecting a subscription from its account row", async () => {
    const { api, app } = harness();
    api.listProviderAccounts.mockResolvedValue([
      {
        credentialId: "credential-a",
        nodeDid: deployment.nodeDid,
        provider: "xai-oauth",
        accountId: "account-a",
        planType: "supergrok",
        accessTokenExpiresAt: "2099-01-01T00:00:00Z",
        lastRefresh: null,
        enabled: true,
        accountRef: null,
        label: "Grok",
      },
    ]);
    const subscriptionDeployment = {
      ...deployment,
      inferenceBackends: deployment.inferenceBackends.map((backend) =>
        backend.backendId === "backend-a"
          ? { ...backend, providerKind: "XaiGrokOAuth" as const }
          : backend,
      ),
    };
    renderIn(
      app,
      <InferencePanel deployment={subscriptionDeployment} item="backend-a" />,
    );

    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Disconnect" }));
    expect(api.disconnectProviderAccount).not.toHaveBeenCalled();
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent("Disconnect Grok?");
    expect(dialog).toHaveTextContent("fail their next turn");
    await user.click(within(dialog).getByRole("button", { name: "Keep connected" }));
    expect(api.disconnectProviderAccount).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Disconnect" }));
    await user.click(
      within(await screen.findByRole("dialog")).getByRole("button", {
        name: "Disconnect now",
      }),
    );
    expect(api.disconnectProviderAccount).toHaveBeenCalledWith(
      deployment.nodeDid,
      "credential-a",
    );
  });

  it("validates model-supported profile defaults and execution settings", async () => {
    const { api, app } = harness();
    renderIn(app, <ProfilesPanel deployment={deployment} item="profile-a" />);
    await screen.findByLabelText("Temperature");
    expect(screen.queryByText("Gents recommends balanced sampling.")).toBeNull();
    const user = userEvent.setup();
    expect(screen.queryByRole("button", { name: "Advanced settings" })).toBeNull();
    await user.click(screen.getByText("Description", { selector: "summary" }));
    expectFields([
      "Display name",
      "Description",
      "Backend",
      "Model",
      "Execution document ID",
      "Max turns",
      "Max total tokens",
      "Max invalid tool calls",
      "Repeated tool failure limit",
      "Max request retries",
      "Stream batch ms",
      "Execution lease seconds",
      "Provider idle seconds",
      "Title timeout seconds",
      "Deadline seconds",
      "Retry policy ID",
      "Tags",
    ]);
    expect(
      screen.getByLabelText("Execution lease seconds"),
    ).toHaveAccessibleDescription(
      "Execution ownership expires if the runtime cannot renew this lease.",
    );
    expect(screen.getByLabelText("Provider idle seconds")).toHaveAccessibleDescription(
      "Limits silence while opening or reading a single provider stream.",
    );
    expect(screen.getByLabelText("Deadline seconds")).toHaveAccessibleDescription(
      "Default wall-clock budget for a request. An explicit request deadline takes precedence.",
    );
    expect(screen.getByLabelText("Temperature")).toHaveValue(0.7);
    expect(screen.getByLabelText("Top-p")).toHaveValue(1);
    const topP = screen.getByLabelText("Top-p");
    await user.clear(topP);
    await user.type(topP, "1.5");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Top-p must be between 0 and 1",
    );
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
  });

  it("submits the remote node's path without offering a local folder picker", async () => {
    const { api, app } = harness();
    const picker = vi.spyOn(nativeShell, "canPickDirectory").mockReturnValue(true);
    try {
      const remote = { ...deployment, local: false, nodeDid: "did:key:remote" };
      renderIn(app, <ToolsPanel deployment={remote} item="tools-a" />);
      expect(screen.queryByRole("button", { name: "Choose a folder" })).toBeNull();
      const path = String.raw`\\fileserver\share\repo`;
      const user = await replace("Workspace root", path);
      await user.click(screen.getByRole("button", { name: "Save" }));
      expect(api.saveToolsConfig).toHaveBeenCalledWith({
        document: expect.objectContaining({
          node_did: remote.nodeDid,
          host: expect.objectContaining({ root: path }),
        }),
      });
    } finally {
      picker.mockRestore();
    }
  });

  it("keeps local path checks when enrollment clears the initialized node's local flag", async () => {
    const { api, app } = harness();
    const home = { ...deployment, local: false };
    const picker = vi.spyOn(nativeShell, "canPickDirectory").mockReturnValue(true);
    try {
      renderIn(app, <ToolsPanel deployment={home} item="tools-a" />);
      expect(screen.getByRole("button", { name: "Choose a folder" })).toBeVisible();
      const user = await replace("Workspace root", "relative/repo");
      await user.click(screen.getByRole("button", { name: "Save" }));
      expect(await screen.findByRole("alert")).toHaveTextContent(
        "must be an absolute path",
      );
      expect(api.saveToolsConfig).not.toHaveBeenCalled();
    } finally {
      picker.mockRestore();
    }
  });

  it("rejects relative roots and malformed advanced tool configuration", async () => {
    const { api, app } = harness();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    expectFields([
      "Display name",
      "Workspace root",
      "Files",
      "Bash",
      "Background processes",
      "Can change this node's configuration",
      "Install packs",
      "Canonical JSON",
    ]);
    const user = await replace("Workspace root", "relative/repo");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Workspace root must be an absolute path",
    );
    expect(api.saveToolsConfig).not.toHaveBeenCalled();
  });

  it("validates and tests the complete MCP service address", async () => {
    const { api, app } = harness();
    renderIn(app, <ToolServicesPanel deployment={deployment} item="service-a" />);
    expectFields([
      "Display name",
      "Description",
      "Hostname",
      "Tailscale IP",
      "LAN IP",
      "MCP port",
      "MCP path",
      "Send node DID",
      "Enabled",
      "Tags",
    ]);
    const user = await replace("MCP port", "70000");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "MCP port must be 65535 or less",
    );
    expect(api.saveToolServiceConfig).not.toHaveBeenCalled();

    await replace("MCP port", "7331");
    await user.click(screen.getByRole("button", { name: "Test connection" }));
    expect(api.testToolService).toHaveBeenCalledWith(
      expect.objectContaining({ mcpPort: 7331, mcpPath: "/mcp" }),
    );
  });

  it("ignores old MCP tests after a newer test or a node switch", async () => {
    const { api, app } = harness();
    const first = deferred();
    const second = deferred();
    api.testToolService
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    const panel = (node: typeof deployment) => (
      <>
        <Toaster />
        <ToolServicesPanel deployment={node} item="service-a" />
      </>
    );
    const view = renderIn(app, panel({ ...deployment, local: false }));
    const user = userEvent.setup();
    const button = screen.getByRole("button", { name: "Test connection" });
    await user.click(button);
    await user.click(button);
    await act(async () => first.reject(new Error("First test failed")));
    view.rerender(panel({ ...deployment, nodeDid: "did:key:remote", local: false }));
    await act(async () => second.reject(new Error("Old node failed")));
    await user.click(
      screen.getByRole("button", { name: "Test connection from this computer" }),
    );
    expect(await screen.findByText("ok from this computer · 0 tools")).toBeVisible();
    expect(screen.queryByText(/First test failed|Old node failed/)).toBeNull();
  });

  it("preserves and validates skill interface metadata", async () => {
    const { api, app } = harness();
    renderIn(app, <SkillsPanel deployment={deployment} item="skill-a" />);
    expectFields([
      "Name",
      "Display name",
      "Enabled",
      "Description",
      "Instructions",
      "Tool dependencies",
      "Interface JSON",
      "Tags",
    ]);
    const user = await replace("Interface JSON", "not-json");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Interface JSON must be valid JSON",
    );
    expect(api.saveSkillConfig).not.toHaveBeenCalled();
  });

  it("reads a skill's instructions rendered or raw, with who uses it and where it came from", async () => {
    const user = userEvent.setup();
    const { api, app } = harness();
    const withSkill = {
      ...deployment,
      contexts: deployment.contexts.map((c) =>
        c.context_id === "context-a" ? { ...c, skill_ids: ["skill-a"] } : c,
      ),
      skills: deployment.skills.map((s) => ({
        ...s,
        instructions: "## Steps\n\nRun skill A things.",
      })),
    };
    renderIn(app, <SkillsPanel deployment={withSkill} item="skill-a" />);
    expect(screen.getByRole("link", { name: "Default" })).toHaveAttribute(
      "href",
      href({ ...nodeRoute, section: "agents", item: "default" }),
    );
    expect(screen.getByText(/From/)).toHaveTextContent("From Your own");

    expect(screen.getByRole("heading", { name: "Steps" })).toBeInTheDocument();
    expect(
      screen.queryByRole("textbox", { name: "Instructions" }),
    ).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Raw" }));
    const field = screen.getByRole("textbox", { name: "Instructions" });
    await user.clear(field);
    await user.type(field, "Run skill A");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(api.saveSkillConfig).toHaveBeenCalledWith({
        document: expect.objectContaining({ instructions: "Run skill A" }),
      }),
    );
  });

  it("imports a skill file through the bridge's reader, saved with the rest of the form", async () => {
    const user = userEvent.setup();
    const { api, app } = harness();
    const contents = "---\nname: release-notes\n---\n## Imported";
    api.readSkillFile.mockResolvedValueOnce({
      name: "release-notes",
      description: "Drafts release notes",
      instructions: "## Imported\n\nFollow the imported steps.",
      warnings: [],
    });
    renderIn(app, <SkillsPanel deployment={deployment} item="skill-a" />);
    const file = screen.getByTestId("import-text-file");
    await user.upload(
      file,
      new File([contents], "SKILL.md", { type: "text/markdown" }),
    );
    expect(api.readSkillFile).toHaveBeenCalledWith({ contents });
    expect(
      await screen.findByRole("heading", { name: "Imported" }),
    ).toBeInTheDocument();
    expect(api.saveSkillConfig).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(api.saveSkillConfig).toHaveBeenCalledWith({
        document: expect.objectContaining({
          name: "release-notes",
          description: "Drafts release notes",
          instructions: "## Imported\n\nFollow the imported steps.",
        }),
      }),
    );

    api.readSkillFile.mockRejectedValueOnce(new Error("the runtime is not reachable"));
    await user.upload(
      file,
      new File(["---\nname: x"], "broken.md", { type: "text/markdown" }),
    );
    expect(
      await screen.findByText(
        "Could not import broken.md: the runtime is not reachable",
      ),
    ).toBeInTheDocument();
  });

  it("asks before importing a file that is not a well-formed skill", async () => {
    const user = userEvent.setup();
    const { api, app } = harness();
    const warning = "Its frontmatter has no description.";
    const notASkill = {
      name: "notes",
      description: null,
      instructions: "## Loose notes",
      warnings: [warning],
    };
    renderIn(app, <SkillsPanel deployment={deployment} item="skill-a" />);
    const file = screen.getByTestId("import-text-file");
    const upload = () =>
      user.upload(file, new File(["notes"], "notes.md", { type: "text/markdown" }));

    api.readSkillFile.mockResolvedValueOnce(notASkill);
    await upload();
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog).toHaveTextContent("notes.md is not a well-formed skill");
    expect(dialog).toHaveTextContent(warning);
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(
      screen.queryByRole("heading", { name: "Loose notes" }),
    ).not.toBeInTheDocument();

    api.readSkillFile.mockResolvedValueOnce(notASkill);
    await upload();
    await user.click(await screen.findByRole("button", { name: "Import anyway" }));
    expect(
      await screen.findByRole("heading", { name: "Loose notes" }),
    ).toBeInTheDocument();
    expect(api.saveSkillConfig).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(api.saveSkillConfig).toHaveBeenCalledWith({
        document: expect.objectContaining({
          name: "notes",
          instructions: "## Loose notes",
        }),
      }),
    );
  });

  it("clears a skill's instructions, saved with the rest of the form", async () => {
    const user = userEvent.setup();
    const { api, app } = harness();
    const withSkill = {
      ...deployment,
      skills: deployment.skills.map((s) => ({
        ...s,
        instructions: "## Steps\n\nRun skill A things.",
      })),
    };
    renderIn(app, <SkillsPanel deployment={withSkill} item="skill-a" />);
    const clear = screen.getByRole("button", { name: "Clear Instructions" });
    await user.click(clear);
    expect(screen.getByText("No instructions yet.")).toBeInTheDocument();
    expect(clear).toBeDisabled();
    expect(api.saveSkillConfig).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(api.saveSkillConfig).toHaveBeenCalledWith({
        document: expect.objectContaining({ instructions: "" }),
      }),
    );
  });

  it("validates task prompts, goal budgets, hooks, and manual-run args", async () => {
    const { api, app } = harness();
    renderIn(app, <TasksPanel deployment={deployment} item="task-a" />);
    expectFields([
      "Name",
      "Agent",
      "Enabled",
      "Description",
      "Prompt template",
      "Durable goal objective",
      "Goal token budget",
      "Output schema ref",
      "Tags",
      "Args",
    ]);
    expect(screen.getByText("Hooks")).toBeInTheDocument();
    const user = await replace("Prompt template", " ");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Prompt template is required",
    );
    expect(api.saveTaskConfig).not.toHaveBeenCalled();
  });

  it("adds a schedule to a task only on Create, as one apply with the trigger off", async () => {
    const { api, app } = harness();
    api.applyConfigComponents
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce({});
    renderIn(app, <TasksPanel deployment={deployment} item="task-a" />);
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "Schedule" }));
    const dialog = await screen.findByRole("dialog", { name: "When it runs" });
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
    expect(api.saveScheduleConfig).not.toHaveBeenCalled();
    expect(api.saveTriggerConfig).not.toHaveBeenCalled();

    await user.click(within(dialog).getByRole("radio", { name: "Daily · 9:00" }));
    await user.click(within(dialog).getByRole("button", { name: "Create" }));
    expect(await within(dialog).findByText("offline")).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Create" }));
    await waitFor(() => expect(api.applyConfigComponents).toHaveBeenCalledTimes(2));

    const [first, second] = api.applyConfigComponents.mock.calls.map(
      (call) => call[0].document,
    );
    expect(second.schedules).toHaveLength(1);
    expect(second.triggers).toEqual([
      expect.objectContaining({
        task_id: "task-a",
        enabled: false,
        source: { kind: "schedule", schedule_id: second.schedules[0].schedule_id },
      }),
    ]);
    expect(second.tasks).toBeUndefined();
    expect(second.schedules[0].schedule_id).toBe(first.schedules[0].schedule_id);
    expect(second.triggers[0].trigger_id).toBe(first.triggers[0].trigger_id);
    expect(api.saveScheduleConfig).not.toHaveBeenCalled();
    expect(api.saveTriggerConfig).not.toHaveBeenCalled();
  });

  it("asks which collection an event watches instead of defaulting to requests", async () => {
    const { api, app } = harness();
    renderIn(app, <TasksPanel deployment={deployment} item="task-a" />);
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "Event" }));
    const dialog = await screen.findByRole("dialog", { name: "When it runs" });
    expect(within(dialog).getByLabelText("When something new is added to")).toHaveValue(
      "",
    );
    await user.click(within(dialog).getByRole("button", { name: "Create" }));
    expect(
      await within(dialog).findByText("Choose what to watch."),
    ).toBeInTheDocument();
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
    expect(api.saveEventSourceConfig).not.toHaveBeenCalled();

    await user.click(within(dialog).getByLabelText("When something new is added to"));
    await user.click(await screen.findByRole("option", { name: /Agent requests/ }));
    const turnOn = within(dialog).getByRole("checkbox", { name: "Turn on now" });
    expect(turnOn).toHaveAttribute("aria-checked", "false");
    await user.click(within(dialog).getByText("Turn on now"));
    expect(turnOn).toHaveAttribute("aria-checked", "true");
    await user.click(within(dialog).getByRole("button", { name: "Create" }));
    await waitFor(() => expect(api.applyConfigComponents).toHaveBeenCalledTimes(1));
    const document = api.applyConfigComponents.mock.calls[0][0].document;
    expect(document.event_sources).toEqual([
      expect.objectContaining({
        source_collection: "AgentRequest",
        event_kind: "created",
      }),
    ]);
    expect(document.triggers[0].enabled).toBe(true);
  });

  it("does not publish a task result after the user changes compose intent", async () => {
    const { api, app } = harness();
    let resolve!: (result: { requestId: string; sessionId: string }) => void;
    const pending = new Promise<{ requestId: string; sessionId: string }>((next) => {
      resolve = next;
    });
    api.runTask.mockReturnValueOnce(pending);
    renderIn(app, <TasksPanel deployment={deployment} item="task-a" />);

    await act(async () => {
      screen.getByRole("button", { name: "Run" }).click();
      await Promise.resolve();
    });
    expect(api.runTask).toHaveBeenCalledWith({
      taskId: "task-a",
      nodeDid: deployment.nodeDid,
      args: {},
    });
    act(() => selection.advanceIntent(app.stores.selection));
    await act(async () => {
      resolve({ requestId: "stale-request", sessionId: "stale-session" });
      await pending;
    });

    expect(screen.queryByText("Running…")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Run" })).toBeEnabled();
  });

  it("runs a task from its header, or asks for args its template names first", async () => {
    const { api, app } = harness();
    api.runTask.mockResolvedValue({ requestId: "run-1", sessionId: "session-run" });
    const withArgs = {
      ...deployment,
      tasks: deployment.tasks.map((t) =>
        t.taskId === "task-a" ? { ...t, promptTemplate: "Check {{host}}" } : t,
      ),
    };
    const view = renderIn(
      app,
      <>
        <Toaster />
        <TasksPanel deployment={withArgs} item="task-a" />
      </>,
    );
    await act(async () => {
      screen.getByRole("button", { name: "Run" }).click();
      await new Promise((r) => requestAnimationFrame(r));
    });
    expect(api.runTask).not.toHaveBeenCalled();
    expect(screen.getByLabelText("Args")).toHaveFocus();
    expect(
      await screen.findByText("Fill in host under Args to run this task"),
    ).toBeInTheDocument();

    view.unmount();
    renderIn(
      app,
      <>
        <Toaster />
        <TasksPanel deployment={deployment} item="task-a" />
      </>,
    );
    await act(async () => {
      screen.getByRole("button", { name: "Run" }).click();
      await Promise.resolve();
    });
    expect(api.runTask).toHaveBeenCalledTimes(1);
    expect(await screen.findByText("Running…")).toBeVisible();
    expect(screen.getByText("Running…").closest("a")).toHaveAttribute(
      "href",
      expect.stringContaining("session-run"),
    );
    expect(await screen.findByText(/ started$/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Open session" })).toBeInTheDocument();
  });

  it("preserves interval cadence and rejects non-positive intervals", async () => {
    const { api, app } = harness();
    renderIn(app, <SchedulesPanel deployment={deployment} item="timer-a" />);
    expectFields(["Display name", "Cadence", "Interval seconds", "Tags"]);
    const user = await replace("Interval seconds", "0");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Interval seconds must be 1 or more",
    );
    expect(api.saveScheduleConfig).not.toHaveBeenCalled();

    await replace("Interval seconds", "90");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveScheduleConfig).toHaveBeenCalledWith(
      expect.objectContaining({
        document: expect.objectContaining({
          cadence: { kind: "interval", interval_secs: 90 },
        }),
      }),
    );
  });

  it("says a schedule's problem at its field, and Save goes there instead of saving", async () => {
    const { api, app } = harness();
    renderIn(app, <SchedulesPanel deployment={deployment} item="timer-a" />);
    const user = await replace("Interval seconds", "ninety");

    expect(screen.getByRole("alert")).toHaveTextContent(
      "Interval seconds must be a whole number",
    );
    expect(screen.getByLabelText("Interval seconds")).toHaveAttribute(
      "aria-invalid",
      "true",
    );
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(screen.getByLabelText("Interval seconds")).toHaveFocus();
    expect(api.saveScheduleConfig).not.toHaveBeenCalled();
  });

  it("runs a configured schedule through the typed bridge command", async () => {
    const { api, app } = harness();
    renderIn(app, <SchedulesPanel deployment={deployment} item="timer-a" />);

    await userEvent
      .setup()
      .click(screen.getByRole("button", { name: "Run schedule now" }));

    expect(api.runSchedule).toHaveBeenCalledWith({
      scheduleId: "timer-a",
      nodeDid: deployment.nodeDid,
    });
    expect(await screen.findByText("request-schedule")).toBeInTheDocument();
    expect(api.fetchDesktopSnapshot).toHaveBeenCalledTimes(1);
  });

  it("validates grouped event invariants before persistence", async () => {
    const { api, app } = harness();
    renderIn(app, <EventSourcesPanel deployment={deployment} item="source-a" />);
    expectFields([
      "Display name",
      "Source collection",
      "Event kind",
      "Filter",
      "Correlation field",
      "Workspace authority",
      "Expected count",
      "Expected count source field",
      "Timeout seconds",
      "Minimum count",
      "Tags",
    ]);
    const user = await replace("Expected count", "2");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Grouped events require a correlation field",
    );
    expect(api.saveEventSourceConfig).not.toHaveBeenCalled();
  });

  it("shows every trigger field and requires existing task/source references", () => {
    const { app } = harness();
    renderIn(app, <TriggersPanel deployment={deployment} item="trigger-a" />);
    expectFields([
      "Display name",
      "Description",
      "Task",
      "Source",
      "Schedule",
      "Concurrency",
      "Enabled",
      "Tags",
    ]);
  });

  describe("routes valid edits through each panel's canonical save command", () => {
    const cases: Array<{
      renderPanel: () => React.ReactElement;
      field: string;
      value: string;
      method: string;
    }> = [
      {
        renderPanel: () => <AgentsPanel deployment={deployment} agentDid="ops" />,
        field: "Display name",
        value: "Ops edited",
        method: "saveAgentConfig",
      },
      {
        renderPanel: () => <ContextsPanel deployment={deployment} item="context-b" />,
        field: "Description",
        value: "Edited context",
        method: "patchConfigComponents",
      },
      {
        renderPanel: () => <InferencePanel deployment={deployment} item="backend-a" />,
        field: "Name",
        value: "Backend edited",
        method: "patchConfigComponents",
      },
      {
        renderPanel: () => <ProfilesPanel deployment={deployment} item="profile-a" />,
        field: "Display name",
        value: "Profile edited",
        method: "applyConfigComponents",
      },
      {
        renderPanel: () => <ToolsPanel deployment={deployment} item="tools-a" />,
        field: "Display name",
        value: "Tools edited",
        method: "saveToolsConfig",
      },
      {
        renderPanel: () => (
          <ToolServicesPanel deployment={deployment} item="service-a" />
        ),
        field: "Display name",
        value: "Service edited",
        method: "saveToolServiceConfig",
      },
      {
        renderPanel: () => <SkillsPanel deployment={deployment} item="skill-a" />,
        field: "Display name",
        value: "Skill edited",
        method: "saveSkillConfig",
      },
      {
        renderPanel: () => <TasksPanel deployment={deployment} item="task-a" />,
        field: "Description",
        value: "Task edited",
        method: "saveTaskConfig",
      },
      {
        renderPanel: () => (
          <EventSourcesPanel deployment={deployment} item="source-a" />
        ),
        field: "Display name",
        value: "Source edited",
        method: "saveEventSourceConfig",
      },
      {
        renderPanel: () => <TriggersPanel deployment={deployment} item="trigger-a" />,
        field: "Display name",
        value: "Trigger edited",
        method: "saveTriggerConfig",
      },
    ];

    it.each(cases)("$value", async (testCase) => {
      const { api, app } = harness();
      const view = renderIn(app, testCase.renderPanel());
      if (testCase.method === "applyConfigComponents") {
        await screen.findByLabelText("Temperature");
      }
      const user = await replace(testCase.field, testCase.value);
      await user.click(screen.getByRole("button", { name: "Save" }));
      expect(api[testCase.method], testCase.method).toHaveBeenCalledTimes(1);
      if (testCase.method === "saveSkillConfig") {
        expect(api.saveSkillConfig).toHaveBeenCalledWith(
          expect.objectContaining({
            document: expect.objectContaining({
              source_directory: "/skills/skill-a",
            }),
          }),
        );
      }
      view.unmount();
    });
  });

  it("blocks delete up front and lists dependents when a backend, profile, or schedule is still in use", async () => {
    const user = userEvent.setup();
    const { api, app } = harness();
    const profileLabel =
      deployment.inferenceProfiles.find((p) => p.backend_id === "backend-a")
        ?.display_name ?? "profile-a";
    const cases: Array<[React.ReactElement, RegExp, string]> = [
      [
        <InferencePanel key="backend" deployment={deployment} item="backend-a" />,
        /Still used by \d+ inference profiles?\. Repoint or delete (?:it|them) first\./,
        profileLabel,
      ],
      [
        <ProfilesPanel key="profile" deployment={deployment} item="profile-a" />,
        /Still used by \d+ agents?\. Repoint or delete (?:it|them) first\./,
        deployment.agents.find((a) => a.inferenceProfileId === "profile-a")!
          .displayName,
      ],
      [
        <SchedulesPanel key="schedule" deployment={deployment} item="timer-a" />,
        /Still used by 1 trigger\. Repoint or delete it first\./,
        deployment.triggers[0]!.config.display_name ??
          deployment.triggers[0]!.config.trigger_id,
      ],
    ];
    for (const [panel, summary, dependentName] of cases) {
      const view = renderIn(app, panel);
      await user.click(
        screen.getByTestId("danger-zone").getElementsByTagName("button")[0]!,
      );
      const dialog = screen.getByRole("alertdialog");
      expect(within(dialog).getByText(summary)).toBeVisible();
      expect(within(dialog).getByText(dependentName)).toBeVisible();
      expect(within(dialog).queryByRole("textbox")).not.toBeInTheDocument();
      expect(
        within(dialog).queryByRole("button", { name: /^Delete / }),
      ).not.toBeInTheDocument();
      view.unmount();
    }
    expect(api.deleteBackendConfig).not.toHaveBeenCalled();
    expect(api.deleteInferenceProfileConfig).not.toHaveBeenCalled();
    expect(api.deleteScheduleConfig).not.toHaveBeenCalled();
  });

  it("blocks a referenced list row's delete and asks for the name before an unused one runs", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    const view = renderIn(app, <TasksPanel deployment={deployment} />);
    const name = deployment.tasks[0]!.name ?? deployment.tasks[0]!.taskId;
    await user.click(screen.getAllByRole("button", { name: `More for ${name}` })[0]!);
    await user.click(await screen.findByRole("menuitem", { name: /Delete/ }));
    const blockedDialog = screen.getByRole("alertdialog");
    expect(
      within(blockedDialog).getByText(
        /Still used by 1 trigger\. Repoint or delete it first\./,
      ),
    ).toBeVisible();
    expect(within(blockedDialog).queryByRole("textbox")).not.toBeInTheDocument();
    expect(api.deleteTaskConfig).not.toHaveBeenCalled();
    view.unmount();

    const unreferenced = { ...deployment, triggers: [] };
    renderIn(app, <TasksPanel deployment={unreferenced} />);
    await user.click(screen.getAllByRole("button", { name: `More for ${name}` })[0]!);
    await user.click(await screen.findByRole("menuitem", { name: /Delete/ }));
    const dialog = screen.getByRole("alertdialog");
    const button = within(dialog).getByRole("button", { name: /^Delete / });
    await waitFor(() => expect(within(dialog).getByRole("textbox")).toHaveFocus());
    expect(button).toBeDisabled();
    await user.type(within(dialog).getByRole("textbox"), name);
    await user.click(button);
    expect(api.deleteTaskConfig).toHaveBeenCalledWith({
      taskId: deployment.tasks[0]!.taskId,
      nodeDid: deployment.nodeDid,
    });
  });

  it("deletes nothing when a delete is cancelled after its name was typed", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(
      app,
      <AgentsPanel
        deployment={{
          ...deployment,
          node: { ...deployment.node, defaultAgentDid: null },
          agentTargets: [],
          tasks: [],
        }}
        agentDid="ops"
      />,
    );
    await user.click(screen.getByRole("button", { name: "Delete agent" }));
    const dialog = screen.getByRole("alertdialog");
    await user.type(within(dialog).getByRole("textbox"), "Ops");
    expect(within(dialog).getByRole("button", { name: "Delete agent" })).toBeEnabled();
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(api.deleteAgentConfig).not.toHaveBeenCalled();
  });

  describe("routes every destructive panel action through its typed delete command", () => {
    const unreferenced = {
      ...deployment,
      node: { ...deployment.node, defaultAgentDid: null },
      agentTargets: [],
    };
    const cases: Array<{
      renderPanel: () => React.ReactElement;
      method: string;
      request: Record<string, string>;
    }> = [
      {
        renderPanel: () => (
          <AgentsPanel deployment={{ ...unreferenced, tasks: [] }} agentDid="ops" />
        ),
        method: "deleteAgentConfig",
        request: { agentDid: "ops", nodeDid: deployment.nodeDid },
      },
      {
        renderPanel: () => (
          <InferencePanel
            deployment={{ ...unreferenced, inferenceProfiles: [] }}
            item="backend-a"
          />
        ),
        method: "deleteBackendConfig",
        request: { backendId: "backend-a", nodeDid: deployment.nodeDid },
      },
      {
        renderPanel: () => (
          <ProfilesPanel
            deployment={{ ...unreferenced, agents: [] }}
            item="profile-a"
          />
        ),
        method: "deleteInferenceProfileConfig",
        request: { profileId: "profile-a", nodeDid: deployment.nodeDid },
      },
      {
        renderPanel: () => (
          <ToolsPanel deployment={{ ...unreferenced, contexts: [] }} item="tools-b" />
        ),
        method: "deleteToolsConfig",
        request: { toolsId: "tools-b", nodeDid: deployment.nodeDid },
      },
      {
        renderPanel: () => (
          <ToolServicesPanel
            deployment={{ ...unreferenced, tools: [] }}
            item="service-a"
          />
        ),
        method: "deleteToolServiceConfig",
        request: { serviceId: "service-a", nodeDid: deployment.nodeDid },
      },
      {
        renderPanel: () => (
          <SkillsPanel deployment={{ ...unreferenced, contexts: [] }} item="skill-a" />
        ),
        method: "deleteSkillConfig",
        request: { skillId: "skill-a", nodeDid: deployment.nodeDid },
      },
      {
        renderPanel: () => (
          <TasksPanel deployment={{ ...unreferenced, triggers: [] }} item="task-b" />
        ),
        method: "deleteTaskConfig",
        request: { taskId: "task-b", nodeDid: deployment.nodeDid },
      },
      {
        renderPanel: () => (
          <SchedulesPanel
            deployment={{ ...unreferenced, triggers: [] }}
            item="timer-a"
          />
        ),
        method: "deleteScheduleConfig",
        request: { scheduleId: "timer-a", nodeDid: deployment.nodeDid },
      },
      {
        renderPanel: () => (
          <EventSourcesPanel
            deployment={{ ...unreferenced, triggers: [] }}
            item="source-a"
          />
        ),
        method: "deleteEventSourceConfig",
        request: { eventSourceId: "source-a", nodeDid: deployment.nodeDid },
      },
      {
        renderPanel: () => <TriggersPanel deployment={unreferenced} item="trigger-a" />,
        method: "deleteTriggerConfig",
        request: { triggerId: "trigger-a", nodeDid: deployment.nodeDid },
      },
    ];

    it.each(cases)("confirms and dispatches $method", async (testCase) => {
      const { api, app } = harness();
      const view = renderIn(app, testCase.renderPanel());
      const user = userEvent.setup();
      await user.click(
        screen.getByTestId("danger-zone").getElementsByTagName("button")[0]!,
      );
      expect(api[testCase.method], testCase.method).not.toHaveBeenCalled();
      const confirmation = screen.getByRole("textbox", {
        name: /^Type .+ to confirm$/,
      });
      const accessibleName = confirmation.getAttribute("aria-label")!;
      expect(
        within(screen.getByRole("alertdialog")).getByRole("button", {
          name: /^Delete /,
        }),
        testCase.method,
      ).toBeDisabled();
      await user.type(
        confirmation,
        accessibleName.replace(/^Type /, "").replace(/ to confirm$/, ""),
      );
      await user.click(
        within(screen.getByRole("alertdialog")).getByRole("button", {
          name: /^Delete /,
        }),
      );
      expect(api[testCase.method], testCase.method).toHaveBeenCalledWith(
        testCase.request,
      );
      view.unmount();
    });
  });
});

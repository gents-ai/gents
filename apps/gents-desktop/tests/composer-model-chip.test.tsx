import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { MemoryNavProvider } from "@gents/shell";
import type {
  DesktopClientSnapshot,
  DesktopSessionSnapshot,
} from "@source-inc/gents-desktop-client";

import { href } from "@/ui/lib/router";
import { SessionScreen } from "@/ui/screens/SessionScreen";
import { node, publishSnapshot, testApp, withApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";

afterEach(cleanup);

const NODE = deployment.nodeDid;
const [defaultEnv, opsEnv] = deployment.agentEnvironments;

function environments(defaultOverrides: Record<string, unknown>) {
  return [{ ...defaultEnv!, ...defaultOverrides }, opsEnv!];
}

function show(
  overrides: Record<string, unknown>,
  {
    session = null,
    configRead = true,
  }: { session?: DesktopSessionSnapshot | null; configRead?: boolean } = {},
) {
  const app = testApp({
    api: {
      sessionProvenance: vi.fn().mockResolvedValue(null),
      fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
    },
    snapshot: {
      bootstrap: {},
      client: {
        clientDid: "test-client",
        operatorConfigAuthoritativeNodeDids: configRead ? [NODE] : [],
        deployments: [node(overrides)],
      },
    },
    session,
    selection: { nodeDid: NODE, sessionId: session?.sessionId ?? null },
  });
  render(
    <MemoryNavProvider
      initial={{ name: "session", sessionId: session?.sessionId ?? null }}
    >
      <SessionScreen />
    </MemoryNavProvider>,
    { wrapper: withApp(app) },
  );
  return app;
}

const chip = () => screen.getByTestId("composer-model");
const CONFIGURE = href({
  name: "agent",
  nodeDid: NODE,
  section: "agents",
  item: "default",
});

describe("the composer's model chip", () => {
  it("shows the chosen agent's model and its reasoning effort", () => {
    show({ agentEnvironments: environments({ reasoningEffort: "high" }) });
    expect(chip()).toHaveTextContent(/^model-aHigh$/);
  });

  it("names the model as its catalog does, beside its provider's logo", async () => {
    show({
      agentEnvironments: environments({ reasoningEffort: "xhigh" }),
      inferenceBackends: [
        {
          ...deployment.inferenceBackends[0]!,
          providerKind: "AnthropicApiKey",
          advertisedModels: [
            {
              model_name: "model-a",
              display_name: "Opus 5.5",
              context_window: null,
              max_context_window: null,
              max_output_tokens: null,
              reasoning_efforts: null,
            },
          ],
        },
        deployment.inferenceBackends[1]!,
      ],
    });
    expect(chip()).toHaveTextContent(/^Opus 5\.5Extra high$/);
    expect(chip().querySelector("img")).toHaveAttribute("src", "/logos/claude.svg");
    fireEvent.click(chip());
    const popover = await screen.findByRole("dialog", { name: "Model and effort" });
    expect(popover).toHaveTextContent(/^Opus 5\.5ConfigureExtra high effort$/);
    expect(popover.querySelector("img")).toHaveAttribute("src", "/logos/claude.svg");
  });

  it.each([
    ["AnthropicApiKey", "Sonnet 5.6"],
    /* another provider's logo doesn't say whose model it is */
    ["OpenRouter", "Claude Sonnet 5.6"],
  ])("leaves out a name the logo of %s says already", async (providerKind, name) => {
    show({
      agentEnvironments: environments({ reasoningEffort: "high" }),
      inferenceBackends: [
        {
          ...deployment.inferenceBackends[0]!,
          providerKind,
          advertisedModels: [
            {
              model_name: "model-a",
              display_name: "Claude Sonnet 5.6",
              context_window: null,
              max_context_window: null,
              max_output_tokens: null,
              reasoning_efforts: null,
            },
          ],
        },
        deployment.inferenceBackends[1]!,
      ],
    });
    expect(chip()).toHaveTextContent(new RegExp(`^${name}High$`));
    expect(chip()).toHaveAccessibleName(/^Model Claude Sonnet 5\.6, /);
    fireEvent.click(chip());
    const popover = await screen.findByRole("dialog", { name: "Model and effort" });
    expect(popover).toHaveTextContent(/^Claude Sonnet 5\.6Configure/);
  });

  it("shows the model alone when the effort is the provider's default", () => {
    show({ agentEnvironments: environments({ reasoningEffort: null }) });
    expect(chip()).toHaveTextContent(/^model-a$/);
  });

  it("says an agent without a model has none, and leads to its settings", () => {
    show({ agentEnvironments: environments({ modelName: null }) });
    expect(chip()).toHaveTextContent("No model");
    expect(chip()).toHaveAttribute("href", CONFIGURE);
  });

  it("keeps the model and effort when the node shares only what chat needs", () => {
    show({
      agentConfigs: [],
      inferenceProfiles: [],
      contexts: [],
      agents: deployment.agents.map((agent) => ({
        ...agent,
        contextId: null,
        inferenceProfileId: null,
      })),
      agentEnvironments: environments({
        inferenceProfileName: null,
        workspaceRoot: null,
        reasoningEffort: "low",
      }),
    });
    /* without the profile there is no backend to name the model or its provider */
    expect(chip()).toHaveTextContent(/^model-aLow$/);
    expect(chip().querySelector("img, svg")).toBeNull();
  });

  it("names nothing it can't see on a node whose configuration isn't read here", () => {
    show(
      { local: false, agentEnvironments: environments({ modelName: null }) },
      { configRead: false },
    );
    expect(screen.queryByTestId("composer-model")).toBeNull();
  });

  it("shows such a node's model without a way to change it from here", async () => {
    show(
      { local: false, agentEnvironments: environments({ reasoningEffort: null }) },
      { configRead: false },
    );
    expect(chip()).toHaveTextContent(/^model-a$/);
    fireEvent.click(chip());
    const popover = await screen.findByRole("dialog", { name: "Model and effort" });
    expect(popover).toHaveTextContent(/^model-aProvider default effort$/);
    expect(within(popover).queryByRole("link", { name: "Configure" })).toBeNull();
  });

  it("is gone while a reason box stands in the input's place", () => {
    show({
      agentEnvironments: environments({ reasoningEffort: "high" }),
      nodeReadiness: {
        ...deployment.nodeReadiness,
        agents: [
          {
            state: "unavailable",
            agentDid: "default",
            reason: "backend_not_configured",
          },
          { state: "ready", agentDid: "ops" },
        ],
      },
    });
    expect(screen.getByTestId("composer-reason")).toBeInTheDocument();
    expect(screen.queryByTestId("composer-model")).toBeNull();
  });

  it("keeps a raw model id whole in its tooltips, with Configure beside it", async () => {
    const id = "acme/large-model-5.5:beta";
    show({ agentEnvironments: environments({ modelName: id }) });
    expect(within(chip()).getByText(id)).toHaveAttribute("title", id);
    fireEvent.click(chip());
    const popover = await screen.findByRole("dialog", { name: "Model and effort" });
    expect(within(popover).getByText(id)).toHaveAttribute("title", id);
    expect(within(popover).getByRole("link", { name: "Configure" })).toBeVisible();
  });

  it("shows the model and effort in its popover, with the way to change them", async () => {
    show({ agentEnvironments: environments({ reasoningEffort: "high" }) });
    fireEvent.click(chip());
    const popover = await screen.findByRole("dialog", { name: "Model and effort" });
    expect(popover).toHaveTextContent(/^model-aConfigureHigh effort$/);
    expect(within(popover).getByRole("link", { name: "Configure" })).toHaveAttribute(
      "href",
      CONFIGURE,
    );
  });

  it("leaves its popover closed when the model goes and comes back", async () => {
    const app = show({ agentEnvironments: environments({ reasoningEffort: "high" }) });
    fireEvent.click(chip());
    await screen.findByRole("dialog", { name: "Model and effort" });
    const republish = (modelName: string | null) =>
      act(() =>
        publishSnapshot(app, {
          bootstrap: {},
          client: {
            clientDid: "test-client",
            operatorConfigAuthoritativeNodeDids: [NODE],
            deployments: [node({ agentEnvironments: environments({ modelName }) })],
          },
        } as unknown as DesktopClientSnapshot),
      );
    republish(null);
    expect(chip()).toHaveTextContent("No model");
    republish("model-a");
    expect(chip()).toHaveTextContent(/^model-a/);
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Model and effort" })).toBeNull(),
    );
    expect(chip()).toHaveAttribute("aria-expanded", "false");
  });

  it("names the effort in its accessible name as its popover does", () => {
    show({ agentEnvironments: environments({ reasoningEffort: "none" }) });
    expect(chip()).toHaveAccessibleName("Model model-a, No reasoning");
  });

  it("shows an open session its own agent's model", () => {
    showOpenSession(null);
    expect(chip()).toHaveTextContent(/^model-bMedium$/);
  });

  it("is gone from an open session that takes no messages from here", () => {
    showOpenSession("Read-only. Message the session that started it.");
    expect(screen.getByTestId("composer-reason")).toBeInTheDocument();
    expect(screen.queryByTestId("composer-model")).toBeNull();
  });
});

/* a session with the agent that isn't the new chat's choice */
function showOpenSession(unsendableReason: string | null) {
  show(
    {
      agentEnvironments: [
        { ...defaultEnv!, reasoningEffort: "high" },
        { ...opsEnv!, reasoningEffort: "medium" },
      ],
      sessions: [
        {
          sessionId: "chat",
          nodeDid: NODE,
          requesterDid: NODE,
          agentDid: "ops",
          turnState: "completed",
          latestRequestId: "request",
          unsendableReason,
        },
      ],
    },
    {
      session: {
        sessionId: "chat",
        nodeDid: NODE,
        agentDid: "ops",
        title: "Chat",
        turnState: "completed",
        timelineItems: [],
        timelinePage: { hasOlder: false },
        latestRequestId: "request",
        latestRequestOutcome: null,
        goal: null,
        context: null,
        queuedTurns: [],
        foldedInputs: [],
      } as unknown as DesktopSessionSnapshot,
    },
  );
}

import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MemoryNavProvider } from "@gents/shell";
import type { DesktopSessionSnapshot } from "@source-inc/gents-desktop-client";

import { href } from "../src/ui/lib/router";
import { SessionScreen } from "../src/ui/screens/SessionScreen";
import { node, testApp, withApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";

beforeEach(() => {
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
});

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
    expect(popover).toHaveTextContent("ModelOpus 5.5");
    expect(popover.querySelector("img")).toHaveAttribute("src", "/logos/claude.svg");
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
    expect(popover).toHaveTextContent("EffortProvider default");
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

  it("says in its popover that the choice belongs to the agent", async () => {
    show({ agentEnvironments: environments({ reasoningEffort: "high" }) });
    fireEvent.click(chip());
    const popover = await screen.findByRole("dialog", { name: "Model and effort" });
    expect(popover).toHaveTextContent("Modelmodel-a");
    expect(popover).toHaveTextContent("EffortHigh");
    expect(popover).toHaveTextContent("Applies to every session with Default");
    expect(within(popover).getByRole("link", { name: "Configure" })).toHaveAttribute(
      "href",
      CONFIGURE,
    );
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

describe("the composer's attach button", () => {
  const precedes = (a: Element, b: Element) =>
    Boolean(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING);

  function attachesFirst(before: Element) {
    const attach = screen.getAllByRole("button", { name: "Attach files" });
    expect(attach).toHaveLength(1);
    expect(precedes(attach[0]!, before)).toBe(true);
    const click = vi.spyOn(screen.getByLabelText("Choose attachments"), "click");
    fireEvent.click(attach[0]!);
    expect(click).toHaveBeenCalledOnce();
  }

  it("leads a new chat's action row, before the agent picker, and still attaches", () => {
    show({});
    attachesFirst(screen.getByRole("button", { name: "Agent" }));
  });

  it("leads an open session's action row, and still attaches", () => {
    showOpenSession(null);
    attachesFirst(chip());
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

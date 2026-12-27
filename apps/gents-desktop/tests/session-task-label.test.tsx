import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SessionSummary } from "@source-inc/gents-desktop-client";

import { resetListViews } from "../src/ui/app/listViews";
import { href, type Route } from "../src/ui/lib/router";
import { sessionTask } from "../src/ui/lib/session-task";
import { StartedByAutomation } from "../src/ui/screens/SessionHeader";
import { SessionsScreen } from "../src/ui/screens/SessionsScreen";
import { node, publish, renderRouted, testApp } from "./app-fixture";
import { createDesktopUiHarness } from "./ui-harness/desktopHarness";

const NODE = "did:key:node";

const session = (overrides: Partial<SessionSummary>): SessionSummary => ({
  sessionId: "run",
  nodeDid: NODE,
  requesterDid: null,
  startedBy: null,
  latestRequestDocId: "doc-run",
  latestRequestId: "request-run",
  closedAt: null,
  archivedAt: null,
  archiveRevision: "0",
  tags: [],
  provenance: null,
  title: "Nightly review",
  previewText: null,
  status: "processing",
  agentDid: null,
  taskId: null,
  taskName: null,
  triggerId: null,
  triggerKind: null,
  createdAt: null,
  updatedAt: null,
  turnState: "running",
  messageCount: null,
  toolCallCount: null,
  ...overrides,
});

const ranTask = (taskName: string, triggerKind: string | null = "schedule") =>
  session({
    taskId: "review",
    taskName,
    taskOrigin: { nodeDid: NODE, taskId: "review", taskName },
    triggerId: triggerKind && triggerKind !== "manual" ? "nightly" : null,
    triggerKind,
  });
const removedTask = session({ taskId: "review", triggerKind: "manual" });
const noTask = session({});
// A person-opened session that later ran a goal continuation.
const goalContinued = session({ triggerId: "goal-1", triggerKind: "goal" });

const TASK_MARK = /^(Started by|From task) /;

afterEach(cleanup);

describe("the task on a session's header", () => {
  it("names the task a session ran, linked to it, with what started the run", () => {
    render(<StartedByAutomation summary={ranTask("Review")} />);
    expect(screen.getByText("Started by")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Review" })).toHaveAttribute(
      "href",
      href({ name: "agent", nodeDid: NODE, section: "tasks", item: "review" }),
    );
    expect(screen.getByText("· on a schedule")).toBeInTheDocument();
  });

  it.each([
    ["event", "· by an event"],
    ["manual", "· by hand"],
    ["goal", "· by a goal"],
  ])("says what started a %s run", (kind, words) => {
    render(<StartedByAutomation summary={ranTask("Review", kind)} />);
    expect(screen.getByText(words)).toBeInTheDocument();
  });

  it("shows nothing for a session no task started", () => {
    const { container } = render(<StartedByAutomation summary={noTask} />);
    expect(container).toBeEmptyDOMElement();
  });

  it("shows nothing for a session a goal continued but no task started", () => {
    const { container } = render(<StartedByAutomation summary={goalContinued} />);
    expect(container).toBeEmptyDOMElement();
  });

  it("shows nothing for a worker whose own trigger names no task", () => {
    const { container } = render(
      <StartedByAutomation summary={session({ triggerId: "nightly" })} inherited />,
    );
    expect(container).toBeEmptyDOMElement();
  });

  it("keeps the words but no link once the task is removed", () => {
    render(<StartedByAutomation summary={removedTask} />);
    expect(screen.getByText("a task")).toBeInTheDocument();
    expect(screen.getByText("· by hand")).toBeInTheDocument();
    expect(screen.queryByRole("link")).toBeNull();
  });

  it("follows the task's new name", () => {
    const { rerender } = render(<StartedByAutomation summary={ranTask("Review")} />);
    rerender(<StartedByAutomation summary={ranTask("Audit")} />);
    expect(screen.getByRole("link", { name: "Audit" })).toBeInTheDocument();
    expect(screen.queryByText("Review")).toBeNull();
  });
});

describe("the task on a session's row", () => {
  const page = (route: Route) =>
    route.name === "sessions" ? <SessionsScreen entry={route} /> : <p>elsewhere</p>;
  const deploymentWith = (sessions: SessionSummary[]) =>
    node({
      nodeDid: NODE,
      sessions,
      behaviors: [],
      agentConfigs: [],
      behaviorEnvironments: [],
    });
  const showSessions = (sessions: SessionSummary[]) => {
    const app = testApp({ deployments: [deploymentWith(sessions)] });
    renderRouted(app, { name: "sessions" }, page);
    return app;
  };

  beforeEach(() => {
    vi.stubGlobal("localStorage", {
      getItem: () => null,
      setItem: vi.fn(),
      removeItem: vi.fn(),
    });
    resetListViews();
  });
  afterEach(() => vi.unstubAllGlobals());

  it("marks a session with the task it ran and what started the run", () => {
    showSessions([ranTask("Review")]);
    expect(
      screen.getByRole("img", { name: "Started by Review · on a schedule" }),
    ).toBeInTheDocument();
  });

  it("adds no words for a kind of run it does not know", () => {
    showSessions([ranTask("Review", "toString")]);
    expect(screen.getByRole("img", { name: "Started by Review" })).toBeInTheDocument();
  });

  it("leaves a session no task started unmarked", () => {
    showSessions([noTask]);
    expect(screen.getByTestId("session-run")).toBeInTheDocument();
    expect(screen.queryByRole("img", { name: TASK_MARK })).toBeNull();
  });

  it("leaves a session a goal continued but no task started unmarked", () => {
    showSessions([goalContinued]);
    expect(screen.getByTestId("session-run")).toBeInTheDocument();
    expect(screen.queryByRole("img", { name: TASK_MARK })).toBeNull();
  });

  it("still marks a session whose task is removed", () => {
    showSessions([removedTask]);
    expect(
      screen.getByRole("img", { name: "Started by a task · by hand" }),
    ).toBeInTheDocument();
  });

  it("follows the task's new name", () => {
    const app = showSessions([ranTask("Review")]);
    act(() => publish(app, [deploymentWith([ranTask("Audit")])]));
    expect(
      screen.getByRole("img", { name: "Started by Audit · on a schedule" }),
    ).toBeInTheDocument();
    expect(screen.queryByRole("img", { name: /Review/ })).toBeNull();
  });
});

describe("the task on a harness session", () => {
  const HARNESS_NODE = "did:key:z6MkBombadilAgent";
  const ranHostCheck = async () => {
    const api = createDesktopUiHarness().adapter;
    const { sessionId } = await api.runTask({
      nodeDid: HARNESS_NODE,
      taskId: "host-check",
    });
    const read = async () =>
      (await api.fetchDesktopSnapshot()).client!.deployments[0]!.sessions.find(
        (row) => row.sessionId === sessionId,
      )!;
    return { api, read };
  };

  it("follows the task's new name", async () => {
    const { api, read } = await ranHostCheck();
    expect(sessionTask(await read(), false)?.label).toBe("Started by Host check");
    await api.saveTaskConfig({
      document: {
        node_did: HARNESS_NODE,
        task_id: "host-check",
        display_name: "Host audit",
        emit_outcome: false,
      },
    });
    const renamed = sessionTask(await read(), false);
    expect(renamed?.label).toBe("Started by Host audit");
    expect(renamed?.task).toEqual({ nodeDid: HARNESS_NODE, taskId: "host-check" });
  });

  it("keeps the words but no link once the task is removed", async () => {
    const { api, read } = await ranHostCheck();
    await api.deleteTaskConfig({ nodeDid: HARNESS_NODE, taskId: "host-check" });
    const removed = sessionTask(await read(), false);
    expect(removed?.label).toBe("Started by a task");
    expect(removed?.task).toBeNull();
  });
});

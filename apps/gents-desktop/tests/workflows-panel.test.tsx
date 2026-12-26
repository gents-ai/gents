import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { DynamicWorkflowSummary } from "@source-inc/gents-desktop-client";
import type { JobView } from "@source-inc/gents-desktop-client/generated/JobView";

import { sessionDraftKey } from "../src/hooks/shellView";
import { href } from "../src/ui/lib/router";
import { WorkflowsPanel } from "../src/ui/screens/agent/WorkflowsPanel";
import { node, publish, renderIn, testApp } from "./app-fixture";
import { harnessWorkflowRuns } from "./ui-harness/desktopHarness";

const NODE = "did:key:z6MkAgent";
const [running] = harnessWorkflowRuns();
const runOn = (over: Partial<JobView> = {}): JobView => ({
  ...running,
  scope: { ...running.scope, node_did: NODE },
  ...over,
});
const sessionsOf = (title: string) => [
  { sessionId: "session-intro", nodeDid: NODE, requesterDid: null, title },
];
const noRuns = () => vi.fn().mockResolvedValue([]);

const summary = (over: Partial<DynamicWorkflowSummary>): DynamicWorkflowSummary => ({
  script_id: "sha256:a",
  handle: "rome_debate",
  runs: 3,
  last_run_at: 1_760_000_000_000,
  agent_did: "agent-1",
  latest_address: "session-1:call-1",
  promoted_as: [],
  ...over,
});

describe("WorkflowsPanel", () => {
  it("renders one row per group with its runs and every promoted name", async () => {
    const listDynamicWorkflows = vi.fn().mockResolvedValue({
      workflows: [
        summary({}),
        summary({
          script_id: "sha256:b",
          handle: "triage",
          runs: 1,
          promoted_as: ["gents/triage", "gents/triage_v2"],
        }),
      ],
      installed: [
        {
          plugin: "gents/review_changes",
          version: "2.0.0",
          description: "Review a diff through four lenses.",
          pack: "gents/code_review",
        },
      ],
    });
    renderIn(
      testApp({ api: { listDynamicWorkflows, listJobs: noRuns() } }),
      <WorkflowsPanel deployment={node()} />,
    );
    const rows = await screen.findAllByTestId("workflow-row");
    expect(rows).toHaveLength(2);
    expect(screen.queryByText("Running")).toBeNull();
    expect(screen.queryByTestId("running-empty")).toBeNull();
    expect(rows[0]!.textContent).toContain("rome_debate");
    expect(rows[0]!.textContent).toContain("3 runs");
    expect(rows[0]!.textContent).toContain("agent-1");
    expect(rows[1]!.textContent).toContain("1 run");
    expect(within(rows[0]!).getByRole("button", { name: /Promote/ })).toBeTruthy();
    expect(within(rows[1]!).queryByRole("button", { name: /Promote/ })).toBeNull();
    const installed = screen.getAllByTestId("installed-workflow-row");
    expect(installed).toHaveLength(1);
    expect(installed[0]!.textContent).toContain("gents/review_changes");
    expect(installed[0]!.textContent).not.toContain("gents/code_review");
    expect(
      screen.getByRole("button", { name: /gents\/code_review · 1 from this pack/ }),
    ).toHaveAttribute("aria-expanded", "true");
    expect(
      within(installed[0]!)
        .getAllByRole("button")
        .map((b) => b.textContent),
    ).toEqual(["Runs"]);
    expect(rows[1]!.textContent).toContain("promoted as gents/triage, gents/triage_v2");
  });

  const ALL = [
    "running",
    "paused",
    "awaiting_user",
    "completed",
    "failed",
    "cancelled",
    "timed_out",
  ];
  const installedOnly = () =>
    vi.fn().mockResolvedValue({
      workflows: [],
      installed: [
        {
          plugin: "gents/review",
          version: "1.0.0",
          description: "",
          pack: "gents/code",
        },
      ],
    });

  it("opens an installed workflow's past runs, each opening its run view", async () => {
    const failed = runOn({
      row_doc_id: "doc-failed",
      state: "failed",
      outcome: { code: "plugin_job_budget", message: "spent" },
      completed_at: running.created_at + 125_000,
    });
    const listJobs = vi.fn(async (request: { plugin?: string }) =>
      request.plugin ? [failed, runOn()] : [],
    );
    const getJobView = vi.fn().mockResolvedValue(failed);
    renderIn(
      testApp({ api: { listDynamicWorkflows: installedOnly(), listJobs, getJobView } }),
      <WorkflowsPanel deployment={node()} />,
    );
    const row = await screen.findByTestId("installed-workflow-row");
    expect(within(row).queryByTestId("run-history")).toBeNull();
    fireEvent.click(within(row).getByRole("button", { name: "Runs" }));
    expect(listJobs).toHaveBeenCalledWith({
      nodeDid: NODE,
      states: ALL,
      plugin: "gents/review",
    });
    const runs = await within(row).findAllByTestId("history-run");
    expect(runs).toHaveLength(2);
    expect(within(runs[0]!).getByTestId("job-state").textContent).toBe("failed");
    expect(runs[0]!.textContent).toContain("2m 5s");
    expect(runs[0]!.textContent).toContain("plugin_job_budget");
    expect(within(runs[1]!).getByTestId("job-state").textContent).toBe("running");
    expect(runs[1]!.textContent).not.toContain("plugin_job_budget");
    fireEvent.click(runs[0]!);
    const sheet = await screen.findByRole("dialog");
    expect(await within(sheet).findByTestId("run-outcome")).toBeTruthy();
    expect(getJobView).toHaveBeenCalledWith({ nodeDid: NODE, rowDocId: "doc-failed" });
  });

  it("says when a workflow has no runs yet", async () => {
    renderIn(
      testApp({ api: { listDynamicWorkflows: installedOnly(), listJobs: noRuns() } }),
      <WorkflowsPanel deployment={node()} />,
    );
    const row = await screen.findByTestId("installed-workflow-row");
    fireEvent.click(within(row).getByRole("button", { name: "Runs" }));
    expect((await within(row).findByTestId("history-empty")).textContent).toBe(
      "No runs yet.",
    );
    fireEvent.click(within(row).getByRole("button", { name: "Runs" }));
    expect(within(row).queryByTestId("history-empty")).toBeNull();
  });

  it("keeps a one-off script's runs to that script", async () => {
    const script = (row: string, script_id: string, origin: "dynamic" | "installed") =>
      runOn({
        row_doc_id: row,
        state: "completed",
        completed_at: running.created_at + 1_000,
        pin: { ...running.pin, origin, script_id },
      });
    const listJobs = vi.fn(async (request: { states?: string[] }) =>
      request.states?.length === ALL.length
        ? [
            script("doc-a1", "sha256:a", "dynamic"),
            script("doc-b1", "sha256:b", "dynamic"),
            script("doc-a2", "sha256:a", "installed"),
            script("doc-a3", "sha256:a", "dynamic"),
          ]
        : [],
    );
    renderIn(
      testApp({
        api: {
          listDynamicWorkflows: vi
            .fn()
            .mockResolvedValue({ workflows: [summary({})], installed: [] }),
          listJobs,
        },
      }),
      <WorkflowsPanel deployment={node()} />,
    );
    const row = await screen.findByTestId("workflow-row");
    fireEvent.click(within(row).getByRole("button", { name: "Runs" }));
    expect(listJobs).toHaveBeenLastCalledWith({ nodeDid: NODE, states: ALL });
    expect(await within(row).findAllByTestId("history-run")).toHaveLength(2);
  });

  it("shows a remote node's running runs, but not this desktop's workflows", async () => {
    const listDynamicWorkflows = vi.fn();
    const listJobs = noRuns();
    renderIn(
      testApp({ api: { listDynamicWorkflows, listJobs } }),
      <WorkflowsPanel
        deployment={node({ nodeDid: "did:test:remote", local: false })}
      />,
    );
    expect((await screen.findByTestId("running-empty")).textContent).toBe(
      "No workflows running on this node.",
    );
    expect(listJobs).toHaveBeenCalledWith({
      nodeDid: "did:test:remote",
      states: ["running", "paused", "awaiting_user"],
    });
    expect(listDynamicWorkflows).not.toHaveBeenCalled();
    expect(screen.queryByText("Dynamic workflows")).toBeNull();
    expect(screen.queryByText(/No workflow scripts yet/)).toBeNull();
  });

  it("lists every run that is running, paused or waiting, across sessions", async () => {
    const listJobs = vi.fn().mockResolvedValue([
      runOn(),
      runOn({
        row_doc_id: "doc-waiting",
        session_id: "session-other",
        state: "awaiting_user",
        progress: null,
        handle: "triage",
      }),
    ]);
    renderIn(
      testApp({
        api: { listDynamicWorkflows: vi.fn(), listJobs },
        deployments: [node({ nodeDid: NODE, sessions: sessionsOf("Fix the build") })],
      }),
      <WorkflowsPanel deployment={node({ nodeDid: NODE, local: false })} />,
    );
    const rows = await screen.findAllByTestId("running-run");
    expect(rows).toHaveLength(2);
    const [first, second] = rows as [HTMLElement, HTMLElement];
    expect(within(first).getByRole("button", { name: "Review the diff" })).toBeTruthy();
    expect(within(first).getByTestId("job-state").textContent).toBe("running");
    expect(first.textContent).toContain("review · 2 of 4 agents · started");
    const session = within(first).getByRole("link", { name: "Fix the build" });
    expect(session.getAttribute("href")).toBe(
      href({ name: "session", sessionId: "session-intro", nodeDid: NODE }),
    );

    expect(within(second).getByRole("button", { name: "triage" })).toBeTruthy();
    expect(within(second).getByTestId("job-state").textContent).toBe("awaiting user");
    expect(second.textContent).not.toContain("agents");
    expect(within(second).getByRole("link", { name: "Untitled session" })).toBeTruthy();
  });

  it("opens a running run's sheet from its row", async () => {
    const getJobView = vi.fn().mockResolvedValue(runOn());
    renderIn(
      testApp({
        api: {
          listDynamicWorkflows: vi.fn(),
          listJobs: vi.fn().mockResolvedValue([runOn()]),
          getJobView,
        },
      }),
      <WorkflowsPanel deployment={node({ nodeDid: NODE, local: false })} />,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Review the diff" }));
    const sheet = await screen.findByRole("dialog");
    expect(await within(sheet).findByTestId("run-what")).toBeTruthy();
    expect(getJobView).toHaveBeenCalledWith({
      nodeDid: NODE,
      rowDocId: running.row_doc_id,
    });
  });

  it("answers a waiting run in its own session's draft", async () => {
    const waiting = runOn({
      state: "awaiting_user",
      progress: { ...running.progress!, question: "Which branch?" },
    });
    const app = testApp({
      api: {
        listDynamicWorkflows: vi.fn(),
        listJobs: vi.fn().mockResolvedValue([waiting]),
        getJobView: vi.fn().mockResolvedValue(waiting),
      },
      selection: { nodeDid: NODE, sessionId: null },
    });
    renderIn(
      app,
      <WorkflowsPanel deployment={node({ nodeDid: NODE, local: false })} />,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Review the diff" }));
    const sheet = await screen.findByRole("dialog");
    fireEvent.click(await within(sheet).findByRole("button", { name: "Answer" }));
    const key = sessionDraftKey(NODE, "session-intro");
    expect(app.drafts.getState().drafts[key]).toBe("Answer for review: ");
    expect(app.drafts.getState().focus).toBe(key);
  });

  it("reads again when the node's sessions change, and not otherwise", async () => {
    const listJobs = noRuns();
    const app = testApp({
      api: { listDynamicWorkflows: vi.fn(), listJobs },
      deployments: [node({ nodeDid: NODE, sessions: sessionsOf("one") })],
    });
    const view = renderIn(
      app,
      <WorkflowsPanel deployment={node({ nodeDid: NODE, local: false })} />,
    );
    await screen.findByTestId("running-empty");
    expect(listJobs).toHaveBeenCalledTimes(1);
    view.rerender(
      <WorkflowsPanel deployment={node({ nodeDid: NODE, local: false })} />,
    );
    expect(listJobs).toHaveBeenCalledTimes(1);
    await act(async () => {
      publish(app, [node({ nodeDid: NODE, sessions: sessionsOf("two") })]);
    });
    await waitFor(() => expect(listJobs).toHaveBeenCalledTimes(2));
  });
});

describe("installed workflows from packs", () => {
  afterEach(() => vi.unstubAllGlobals());

  const installed = (plugin: string, pack: string | null) => ({
    plugin,
    version: "1.0.0",
    description: "",
    pack,
  });
  const show = () =>
    renderIn(
      testApp({
        api: {
          listDynamicWorkflows: vi.fn().mockResolvedValue({
            workflows: [],
            installed: [
              installed("gents/review_summary", "gents/code_review"),
              installed("acme/deploy", "acme/ops"),
              installed("local/notes", null),
              installed("gents/review_changes", "gents/code_review"),
            ],
          }),
          listJobs: noRuns(),
        },
      }),
      <WorkflowsPanel deployment={node()} />,
    );
  const shownPlugins = () =>
    screen
      .getAllByTestId("installed-workflow-row")
      .map((row) => row.textContent?.split("1.0.0")[0]);

  it("lists the node's own first and folds each pack's under its header", async () => {
    const user = userEvent.setup();
    /* a fold chosen in another list is not this list's */
    const store = new Map([
      ["gents.config.packGroups.ux-plugins", JSON.stringify({ "acme/ops": true })],
    ]);
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => store.set(key, value),
    });
    const view = show();
    await screen.findByTestId("installed-workflow-row");
    expect(shownPlugins()).toEqual(["local/notes"]);
    expect(
      screen
        .getAllByRole("button", { name: /from this pack/ })
        .map((header) => header.textContent),
    ).toEqual(["acme/ops· 1 from this pack", "gents/code_review· 2 from this pack"]);
    for (const link of screen.getAllByRole("link", { name: /Packs/ }))
      expect(link).toHaveAttribute(
        "href",
        href({ name: "agent", nodeDid: NODE, section: "packs" }),
      );

    const header = screen.getByRole("button", { name: /gents\/code_review/ });
    expect(header).toHaveAttribute("aria-expanded", "false");
    await user.click(header);
    expect(shownPlugins()).toEqual([
      "local/notes",
      "gents/review_summary",
      "gents/review_changes",
    ]);
    expect(screen.getAllByText(/gents\/code_review/)).toHaveLength(1);
    expect(JSON.parse(store.get("gents.config.packGroups.workflows")!)).toEqual({
      "gents/code_review": true,
    });

    view.unmount();
    show();
    await screen.findAllByTestId("installed-workflow-row");
    expect(shownPlugins()).toHaveLength(3);
  });
});

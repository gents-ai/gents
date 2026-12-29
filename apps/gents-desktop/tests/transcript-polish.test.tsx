import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import type { ReactElement } from "react";
import { describe, expect, it, vi } from "vitest";

import type {
  DesktopSessionSnapshot,
  RenderedTimelineItem,
  RenderedToolCallView,
} from "@source-inc/gents-desktop-client";

vi.mock("@/ui/screens/Markdown", () => ({
  CopyButton: () => null,
  Markdown: ({ children }: { children: string }) => <div>{children}</div>,
}));

import { messagePlaces, openAt } from "@/ui/app/messagePlaces";
import { BackgroundToolButton } from "@/ui/screens/BackgroundToolButton";
import { TranscriptPanel } from "@/ui/screens/Transcript";
import { ToolBody } from "@/ui/screens/tool-views";
import { diffText, lineCount, toolSummary } from "@/ui/screens/tool-summary";
import { activityStatus } from "@/ui/screens/activity-status";
import { NO_WORKERS } from "@/ui/screens/workers";
import { NO_PARENT } from "@/ui/screens/parentWork";
import { renderIn, testApp } from "./app-fixture";
import { liveAssistant, pendingUserTurn } from "./timeline-fixture";

const render = (ui: ReactElement) => renderIn(testApp(), ui);

function tool(
  presentation: RenderedToolCallView["presentation"],
  statusKind = "success",
): RenderedToolCallView {
  return {
    itemKey: "tool-1",
    toolName: "tool",
    statusKind,
    presentation,
    reconstruction: { state: "ready" },
  };
}

const edit = tool({
  kind: "fileEdit",
  operation: "edit",
  path: "src/lib.rs",
  created: false,
  replacementsApplied: 1,
  diff: [
    { kind: "context", text: "fn b() {}" },
    { kind: "removed", text: "fn c() {}" },
    { kind: "added", text: "fn c2() {}" },
  ],
  fallbackOutput: null,
});

function session(overrides: Partial<DesktopSessionSnapshot>): DesktopSessionSnapshot {
  return {
    sessionId: "session-1",
    nodeDid: "did:test:node",
    agentDid: "agent-default",
    title: "Session",
    previewText: null,
    status: "processing",
    goal: null,
    turnState: "running",
    latestRequestId: "request-1",
    retryEligibility: { eligible: false, denialReason: null },
    latestRequestOutcome: null,
    pendingTurn: null,
    queuedTurns: [],
    foldedInputs: [],
    context: {
      estimatedDurableTokens: 0,
      estimatedConversationTokens: 0,
      contextWindow: 1,
      compactionThreshold: 0,
      compactionThresholdTokens: 0,
      compactionStrategy: "StripThenSummarize",
      durableMessageCount: 0,
      providerMessageCount: 0,
      totalCompactedMessages: 0,
      sessionCompactionCount: null,
      requestReductionHistoryLoaded: false,
      compactions: [],
      lastRequest: null,
    },
    timelineItems: [],
    ...overrides,
  };
}

const panel = (
  snapshot: DesktopSessionSnapshot,
  inFlight: boolean,
  stopping = false,
) => (
  <TranscriptPanel
    inFlight={inFlight}
    stopping={stopping}
    scroller={null}
    session={snapshot}
    workers={NO_WORKERS}
    parentWork={NO_PARENT}
    workerActions={{} as never}
  />
);

const interruptEvidence = {
  cause: "userCancelled",
  source: "requestInterrupt",
  confidence: "direct",
  at: "2026-09-23T03:03:34Z",
  evidence: [
    'root AgentRequest.lifecycle_state = "interrupted" at 2026-09-23T03:03:34Z',
  ],
};

describe("file edit diff", () => {
  it("keeps a unified diff's gutter, in the diff colours", () => {
    render(<ToolBody tool={edit} />);
    const mark = (text: string) =>
      screen.getByText(text).closest("[data-diff]")?.querySelector("[aria-hidden]")
        ?.textContent;
    expect([mark("fn b() {}"), mark("fn c() {}"), mark("fn c2() {}")]).toEqual([
      " ",
      "\u2212",
      "+",
    ]);
    expect(screen.getByText("fn c2() {}").closest("[data-diff]")).toHaveClass(
      "bg-diff-added",
    );
    expect(screen.getByText("fn c() {}").closest("[data-diff]")).toHaveClass(
      "bg-diff-removed",
    );
  });

  it("marks added, removed and unchanged lines by kind", () => {
    const { container } = render(<ToolBody tool={edit} />);
    const kind = (text: string) =>
      screen.getByText(text).closest("[data-diff]")?.getAttribute("data-diff");
    expect(kind("fn c2() {}")).toBe("added");
    expect(kind("fn c() {}")).toBe("removed");
    expect(kind("fn b() {}")).toBe("context");
    expect(container.querySelectorAll("[data-diff=removed]")).toHaveLength(1);
    expect(
      diffText(edit.presentation.kind === "fileEdit" ? edit.presentation.diff : []),
    ).toBe(" fn b() {}\n-fn c() {}\n+fn c2() {}");
  });
});

function command(
  fields: Partial<Extract<RenderedToolCallView["presentation"], { kind: "command" }>>,
): RenderedToolCallView["presentation"] {
  return {
    kind: "command",
    command: "cargo test",
    exitCode: 0,
    timedOut: false,
    failed: false,
    durationMs: null,
    cwd: null,
    executionMode: null,
    networkMode: null,
    stdout: "",
    stderr: "",
    fallbackOutput: null,
    ...fields,
  };
}

describe("long command output", () => {
  it("labels output only where two need telling apart, and tints errors", () => {
    const stdout =
      Array.from({ length: 1200 }, (_, i) => `line ${i}`).join("\n") + "\n";
    const { rerender } = render(
      <ToolBody tool={tool(command({ stdout, stderr: "" }))} />,
    );
    /* output alone reads as itself, like a terminal's */
    expect(screen.queryByText(/^stdout$/i)).toBeNull();
    expect(screen.queryByText(/ lines$/)).toBeNull();
    rerender(<ToolBody tool={tool(command({ stdout: "", stderr: "a\nb\nc" }))} />);
    expect(screen.queryByText(/^stderr$|^errors/i)).toBeNull();
    expect(
      document.querySelector("pre")!.closest("[data-slot=scroll-area]"),
    ).toHaveClass("border-destructive/30");
    rerender(<ToolBody tool={tool(command({ stdout, stderr: "a\nb\nc" }))} />);
    expect(screen.getByText(/^Errors/)).toHaveTextContent("Errors · 3 lines");
    expect(screen.getAllByText(/ lines$/)).toHaveLength(1);
  });

  it("counts lines without an extra one for the final newline", () => {
    expect(lineCount("")).toBe(0);
    expect(lineCount("a")).toBe(1);
    expect(lineCount("a\n")).toBe(1);
    expect(lineCount("a\r\nb\r\n")).toBe(2);
  });

  it("keeps a running command's live output at its newest line until the reader scrolls up", () => {
    const observers = new Set<() => void>();
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(private readonly callback: () => void) {}
        observe() {
          observers.add(this.callback);
        }
        disconnect() {
          observers.delete(this.callback);
        }
      },
    );
    const grow = () => act(() => observers.forEach((notify) => notify()));
    const running = (tail: string) => ({
      ...tool(command({}), "running"),
      partialOutputTail: tail,
    });
    const { rerender } = render(<ToolBody tool={running("a")} />);
    const viewport = screen
      .getByTestId("tool-live-output-tool-1")
      .querySelector<HTMLElement>("[data-slot=scroll-area-viewport]")!;
    let scrollHeight = 500;
    Object.defineProperties(viewport, {
      clientHeight: { configurable: true, get: () => 160 },
      scrollHeight: { configurable: true, get: () => scrollHeight },
    });

    rerender(<ToolBody tool={running("a\nb")} />);
    grow();
    expect(viewport.scrollTop).toBe(500 - 160);

    act(() => {
      viewport.dispatchEvent(new Event("wheel"));
      viewport.scrollTop = 0;
      viewport.dispatchEvent(new Event("scroll"));
    });
    scrollHeight = 900;
    rerender(<ToolBody tool={running("a\nb\nc")} />);
    grow();
    expect(viewport.scrollTop).toBe(0);
    vi.unstubAllGlobals();
  });
});

describe("command content", () => {
  it("shows a command and its output as they ran", () => {
    const run = tool(
      command({
        command: "curl -H 'Authorization: Bearer x' example.com",
        stdout: "API_KEY=abc",
      }),
    );
    expect(toolSummary(run).primary).toBe(
      "curl -H 'Authorization: Bearer x' example.com",
    );
    render(<ToolBody tool={run} />);
    expect(screen.getByText("API_KEY=abc")).toBeInTheDocument();
  });
});

describe("activity status", () => {
  const running = tool(edit.presentation, "running");
  const group = (tools: RenderedToolCallView[]): RenderedTimelineItem => ({
    kind: "toolGroup",
    itemKey: "group",
    messageSequence: 1,
    tools,
  });

  it("keeps a running command visible behind a pending follow-up for another request", () => {
    const commandGroup = group([
      { ...running, requestId: "request-1", presentation: command({}) },
      { ...edit, itemKey: "second" },
    ]);
    const label = (requestId: string) =>
      activityStatus(
        [commandGroup, pendingUserTurn({ itemKey: "pending", requestId })],
        false,
        session({}),
      )?.label;
    expect(label("request-2")).toBe("Running command…");
    expect(label("request-1")).toBe("Working…");
    const timelineItems = [
      commandGroup,
      pendingUserTurn({ itemKey: "pending", requestId: "request-2", content: "Next" }),
    ];
    const view = render(panel(session({ timelineItems }), true));
    expect(screen.getByRole("button", { name: /Running cargo test/ })).toBeVisible();
    view.rerender(
      panel(session({ timelineItems, latestRequestId: "request-2" }), true),
    );
    expect(screen.queryByRole("button", { name: /Running cargo test/ })).toBeNull();
  });

  it("shows activity only while a read-only eval trial is in flight", () => {
    const trial = (inFlight: boolean, turnState?: string | null) => (
      <TranscriptPanel
        readOnly
        inFlight={inFlight}
        scroller={null}
        session={{
          sessionId: "eval:test",
          nodeDid: "node",
          timelineItems: [],
          turnState,
        }}
        workers={NO_WORKERS}
        parentWork={NO_PARENT}
        workerActions={{} as never}
      />
    );
    const view = render(trial(true));
    expect(screen.getByTestId("activity-status")).toHaveTextContent("Working…");
    view.rerender(trial(true, null));
    expect(screen.getByTestId("activity-status")).toHaveTextContent("Working…");
    view.rerender(trial(true, "completed"));
    expect(screen.queryByTestId("activity-status")).toBeNull();
    view.rerender(trial(false));
    expect(screen.queryByTestId("activity-status")).toBeNull();
  });

  it("opens live command output from the transcript while the command runs", async () => {
    const active = {
      ...tool(command({}), "running"),
      partialOutputTail: "compiling package",
    };
    render(panel(session({ timelineItems: [group([active])] }), true));
    expect(screen.queryByText("compiling package")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Show detail" }));
    expect(await screen.findByText("compiling package")).toBeVisible();
  });

  it("keeps an opened command visible when a parallel step joins, then clears live status on stop", async () => {
    const active = {
      ...tool(command({}), "running"),
      partialOutputTail: "first output",
    };
    const first = session({ timelineItems: [group([active])] });
    const view = render(panel(first, true));
    fireEvent.click(screen.getByRole("button", { name: "Show detail" }));
    expect(await screen.findByText("first output")).toBeVisible();
    const next = session({
      timelineItems: [group([active, { ...edit, itemKey: "second" }])],
    });
    view.rerender(panel(next, true));
    expect(screen.getByText("first output")).toBeVisible();
    expect(screen.getByRole("button", { name: /Running cargo test/ })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
    fireEvent.click(screen.getByRole("button", { name: "Hide detail" }));
    expect(screen.getByRole("button", { name: /Running cargo test/ })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
    view.rerender(panel({ ...next, turnState: "interrupted" }, false));
    expect(screen.queryByRole("button", { name: /Running cargo test/ })).toBeNull();
  });

  it("copies the original command behind a shortened label", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    const original = "cd crates && FOO=1 cargo test";
    const copy = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });
    try {
      render(
        panel(
          session({ timelineItems: [group([tool(command({ command: original }))])] }),
          false,
        ),
      );
      fireEvent.click(screen.getByRole("button", { name: "Copy" }));
      await waitFor(() => expect(writeText).toHaveBeenCalledWith(original));
    } finally {
      if (copy) Object.defineProperty(navigator, "clipboard", copy);
      else Reflect.deleteProperty(navigator, "clipboard");
    }
  });

  it("shows generation when runtime work and a late serving record accompany a live reply", () => {
    render(
      panel(
        session({
          inferenceActivity: "working",
          timelineItems: [
            liveAssistant({ itemKey: "live", content: "A reply" }),
            {
              kind: "turnTarget",
              itemKey: "backend",
              requestId: "request-1",
              backendId: "did:key:z6MkTest:backend",
              modelName: "model",
              sequence: 2,
            },
          ],
        }),
        true,
      ),
    );
    expect(screen.getByTestId("activity-status")).toHaveTextContent(
      "Generating response…",
    );
  });

  it("reports one current activity across claim, provider waits, streaming and stop", () => {
    const pending = session({
      turnState: "waitingForClaim",
      inferenceActivity: "credits_required",
    });
    const { rerender } = render(panel(pending, true));
    const expectLine = (label: string) => {
      expect(screen.getByTestId("activity-status")).toHaveTextContent(label);
    };
    expectLine("Waiting for the node…");
    rerender(panel(session({ inferenceActivity: "awaiting_provider" }), true));
    expectLine("Waiting for provider…");
    rerender(panel(session({ inferenceActivity: "retrying" }), true));
    expectLine("Retrying provider…");
    rerender(panel(session({ inferenceActivity: "unavailable" }), true));
    expectLine("Activity unavailable");
    const streaming = session({
      timelineItems: [liveAssistant({ itemKey: "live", content: "Hello" })],
    });
    rerender(panel(streaming, true));
    expectLine("Generating response…");
    rerender(panel({ ...streaming, inferenceActivity: "compacting" }, true));
    expectLine("Compacting context…");
    rerender(panel({ ...streaming, inferenceActivity: "compacting" }, true, true));
    expectLine("Stopping…");
    rerender(panel(streaming, true));
    expectLine("Generating response…");
    rerender(panel({ ...streaming, inferenceActivity: "retrying" }, true, true));
    expectLine("Stopping…");
    rerender(panel(session({ turnState: "interrupted" }), false));
    expect(screen.queryByTestId("activity-status")).toBeNull();
  });

  it("shows only foreground tools owned by this request and never repeats the command", () => {
    const current = { ...running, requestId: "request-1" };
    const shell = {
      ...current,
      itemKey: "shell",
      presentation: command({ command: "sensitive arguments" }),
    };
    const label = (tools: RenderedToolCallView[], inferenceActivity?: string) =>
      activityStatus(
        [group(tools)],
        false,
        session({ inferenceActivity, latestRequestDocId: "doc" }),
      )?.label;
    expect(label([current, edit])).toBe("Editing file…");
    expect(label([shell])).toBe("Running command…");
    expect(label([{ ...shell, statusKind: "success" }])).toBe("Working…");
    expect(label([shell], "waiting")).toBe("Waiting for command…");
    expect(label([shell], "awaiting_provider")).toBe("Waiting for provider…");
    expect(label([shell, current])).toBe("Running 2 tools…");
    expect(label([shell, current], "waiting")).toBe("Waiting for 2 tools…");
    expect(label([edit])).toBe("Working…");
    expect(label([{ ...current, awaitMode: "background" }])).toBe("Working…");
    expect(label([{ ...current, requestId: "another" }])).toBe("Working…");
    expect(
      label([
        {
          ...current,
          requestTurn: {
            requestId: "request-1",
            requestDocId: "earlier",
            settled: false,
          },
        },
      ]),
    ).toBe("Working…");
    expect(
      label([
        {
          ...current,
          requestTurn: { requestId: "request-1", requestDocId: "doc", settled: true },
        },
      ]),
    ).toBe("Working…");
    expect(activityStatus([group([shell])], true, session({}))?.label).toBe(
      "Stopping…",
    );
  });

  it("requires current live output to claim generation", () => {
    const label = (request: string, reasoning: string) =>
      activityStatus(
        [liveAssistant({ itemKey: `live-assistant-${request}`, reasoning })],
        false,
        session({}),
      )?.label;
    expect(label("earlier", "Old reply")).toBe("Working…");
    expect(label("request-1", "[encrypted reasoning]")).toBe("Working…");
    expect(label("request-1", "Plan")).toBe("Generating…");
    expect(
      activityStatus([], false, session({ inferenceActivity: "waiting" }))?.label,
    ).toBe("Waiting…");
    expect(activityStatus([], false, session({ turnState: "completed" }))).toBeNull();
  });

  it("shows the status as a line of the run, not a pill", () => {
    render(panel(session({ timelineItems: [group([edit])] }), true));
    const status = screen.getByTestId("activity-status");
    expect(status).toHaveAttribute("role", "status");
    expect(status).toHaveTextContent("Working…");
    expect(status.className).not.toContain("bg-lime");
  });
});

describe("a group with a failure in it", () => {
  const command = (key: string, failed: boolean): RenderedToolCallView => ({
    ...tool({
      kind: "command",
      command: failed ? "cargo test" : "ls",
      exitCode: failed ? 101 : 0,
      timedOut: false,
      failed,
      durationMs: 10,
      cwd: "~",
      executionMode: "sandboxed",
      networkMode: "disabled",
      stdout: "",
      stderr: "",
      fallbackOutput: null,
    }),
    itemKey: key,
  });
  const group = (tools: RenderedToolCallView[]): RenderedTimelineItem => ({
    kind: "toolGroup",
    itemKey: "group",
    messageSequence: 1,
    tools,
  });
  const header = () =>
    screen.getByRole("button", { name: /ran 2 commands/i, expanded: undefined });

  it("opens the failed step by default and honors later group collapse", () => {
    const failed = {
      ...tool(
        {
          kind: "generic",
          summary: null,
          input: '{"argv":["run"]}',
          output:
            '{"code":"plugin_job_policy_denied","message":"The job policy refused this call.","next":"Ask the operator for the required capability."}',
        },
        "error",
      ),
      itemKey: "plugin",
      toolName: "plugin_tool",
    };
    render(
      panel(session({ timelineItems: [group([command("a", false), failed])] }), false),
    );
    const button = screen.getByRole("button", { name: /1 failed/i });
    expect(button).toHaveAttribute("aria-expanded", "true");
    expect(button).toHaveAttribute("data-failed", "true");
    const step = document.querySelector('[data-step-key="plugin"]');
    if (!(step instanceof HTMLElement)) throw new Error("plugin step is missing");
    expect(step).toHaveAttribute("data-open");
    expect(within(step).getByText(/The job policy refused this call/)).toBeVisible();
    expect(
      within(step).getByText(/Ask the operator for the required capability/),
    ).toBeVisible();
    fireEvent.click(within(step).getByRole("button", { name: "Hide detail" }));
    expect(step).not.toHaveAttribute("data-open");
    expect(button).toHaveAttribute("aria-expanded", "true");
    fireEvent.click(button);
    expect(button).toHaveAttribute("aria-expanded", "false");
  });

  it("stays folded when every call worked", () => {
    render(
      panel(
        session({ timelineItems: [group([command("a", false), command("b", false)])] }),
        false,
      ),
    );
    const button = header();
    expect(button).toHaveTextContent("Ran 2 commands");
    expect(button).not.toHaveTextContent("failed");
    expect(button).toHaveAttribute("aria-expanded", "false");
  });
});

describe("a background step's meta", () => {
  it("keeps the outcome apart from its In background label", () => {
    render(
      panel(
        session({
          timelineItems: [
            {
              kind: "toolGroup",
              itemKey: "group",
              messageSequence: 1,
              tools: [
                {
                  ...tool(
                    {
                      kind: "command",
                      command: "cargo test",
                      exitCode: 1,
                      timedOut: false,
                      failed: true,
                      durationMs: 10,
                      cwd: "~",
                      executionMode: "sandboxed",
                      networkMode: "disabled",
                      stdout: "",
                      stderr: "",
                      fallbackOutput: null,
                    },
                    "error",
                  ),
                  awaitMode: "background",
                },
              ],
            },
          ],
        }),
        false,
      ),
    );
    const label = screen.getByText("In background");
    const meta = label.parentElement!;
    expect(meta).toHaveClass("inline-flex", "gap-1.5");
    /* each its own flex item, so the gap falls between them */
    expect([...meta.childNodes].map((node) => node.textContent)).toEqual([
      "exit 1",
      "In background",
    ]);
  });
});

describe("a step asked for from elsewhere", () => {
  it("opens its folded group, opens the step and marks it", async () => {
    const command = (key: string): RenderedToolCallView => ({
      ...tool({
        kind: "command",
        command: `run ${key}`,
        exitCode: 0,
        timedOut: false,
        failed: false,
        durationMs: 10,
        cwd: "~",
        executionMode: "sandboxed",
        networkMode: "disabled",
        stdout: "",
        stderr: "",
        fallbackOutput: null,
      }),
      itemKey: key,
    });
    render(
      panel(
        session({
          timelineItems: [
            {
              kind: "toolGroup",
              itemKey: "group",
              messageSequence: 1,
              tools: [command("a"), command("b")],
            },
          ],
        }),
        false,
      ),
    );
    const header = screen.getByRole("button", { name: /ran 2 commands/i });
    expect(header).toHaveAttribute("aria-expanded", "false");

    act(() =>
      openAt({ sessionId: "session-1", sequence: 1, itemKey: "b", open: true }),
    );
    await waitFor(() => expect(header).toHaveAttribute("aria-expanded", "true"));
    const step = document.querySelector('[data-step-key="b"]')!;
    expect(step).toHaveAttribute("data-open");
    expect(step).toHaveClass("bg-accent");
    expect(document.querySelector('[data-step-key="a"]')).not.toHaveAttribute(
      "data-open",
    );
    expect(messagePlaces.request()).toBeNull();
  });
});

describe("stop", () => {
  it("shows Stopping while the request is still running", () => {
    render(panel(session({}), true, true));
    const line = screen.getByTestId("activity-status");
    expect(line).toHaveTextContent("Stopping…");
    expect(line).not.toHaveTextContent("Thinking");
  });

  it("reports a terminal stop in plain language with lifecycle details behind a disclosure", () => {
    render(
      panel(
        session({
          turnState: "interrupted",
          latestRequestOutcome: { failureReason: null, cancelCause: interruptEvidence },
        }),
        false,
      ),
    );
    const notice = screen.getByTestId("stopped-notice");
    expect(within(notice).getByText("You stopped this response.")).toBeVisible();
    expect(notice).not.toHaveTextContent("AgentResponse");
    expect(notice).not.toHaveTextContent("responseInterruptedAt");
    fireEvent.click(within(notice).getByRole("button", { name: "Details" }));
    expect(
      within(notice).getByText(
        'root AgentRequest.lifecycle_state = "interrupted" at 2026-09-23T03:03:34Z',
      ),
    ).toBeInTheDocument();
    expect(
      within(notice).getByText("a stop request on this request"),
    ).toBeInTheDocument();
  });

  it.each([undefined, false, true])(
    "uses only positive runtime evidence for stopped-before-running (%s)",
    (certificate) => {
      render(
        panel(
          session({
            turnState: "interrupted",
            latestRequestOutcome: {
              failureReason: null,
              cancelCause: interruptEvidence,
              stoppedBeforeRunning: certificate,
            },
          }),
          false,
        ),
      );
      const notice = screen.getByTestId("stopped-notice");
      expect(
        within(notice).getByText(
          certificate === true
            ? "Stopped before running"
            : "You stopped this response.",
        ),
      ).toBeVisible();
    },
  );

  it("does not claim the person stopped a response it has no cause for", () => {
    render(panel(session({ turnState: "interrupted" }), false));
    const notice = screen.getByTestId("stopped-notice");
    expect(notice).toHaveTextContent("This response was stopped.");
    expect(notice).not.toHaveTextContent("You stopped");
  });
});

describe("foreground command control", () => {
  const command = {
    ...tool({ kind: "generic", summary: null, input: null, output: null }, "running"),
    toolName: "bash",
    toolCallId: "command-1",
    requestId: "request-1",
    awaitMode: "foreground",
    backgroundAvailable: true,
  };

  it("backgrounds the exact running command without stopping its request", async () => {
    const backgroundTool = vi.fn().mockResolvedValue(true);
    const app = testApp({ api: { backgroundTool }, session: session({}) });
    renderIn(app, <BackgroundToolButton tool={command} />);
    await act(async () => {
      const button = screen.getByRole("button", { name: "Run in background" });
      fireEvent.click(button);
      fireEvent.click(button);
    });
    expect(backgroundTool).toHaveBeenCalledWith({
      nodeDid: "did:test:node",
      sessionId: "session-1",
      requestId: "request-1",
      toolCallId: "command-1",
    });
    expect(screen.getByRole("button", { name: "Backgrounding…" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Backgrounding…" }));
    expect(backgroundTool).toHaveBeenCalledTimes(1);
  });

  it("can retry a failed handoff and settles when the command already finished", async () => {
    const backgroundTool = vi
      .fn()
      .mockRejectedValueOnce(new Error("runtime unavailable"))
      .mockResolvedValueOnce(false);
    const app = testApp({ api: { backgroundTool }, session: session({}) });
    renderIn(app, <BackgroundToolButton tool={command} />);
    for (let attempt = 0; attempt < 2; attempt++) {
      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Run in background" }));
      });
      expect(screen.getByRole("button", { name: "Run in background" })).toBeEnabled();
    }
    expect(backgroundTool).toHaveBeenCalledTimes(2);
  });

  it("does not offer backgrounding for a completed command", () => {
    render(
      <BackgroundToolButton
        tool={{
          ...edit,
          toolName: "bash",
          toolCallId: "command-1",
          requestId: "request-1",
          awaitMode: "foreground",
        }}
      />,
    );
    expect(screen.queryByRole("button", { name: "Run in background" })).toBeNull();
  });
});

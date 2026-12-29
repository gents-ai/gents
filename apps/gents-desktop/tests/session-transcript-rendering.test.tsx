import { act, fireEvent, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { DesktopSessionSnapshot } from "@source-inc/gents-desktop-client";
import { SETTLE_MS } from "@/ui/screens/stream-reveal";

const markdownRender = vi.hoisted(() => vi.fn());

vi.mock("@/ui/screens/Markdown", () => ({
  CopyButton: () => null,
  Markdown: ({ children }: { children: string }) => {
    markdownRender(children);
    return <div>{children}</div>;
  },
}));

import { TranscriptPanel } from "@/ui/screens/Transcript";
import { ToolBody } from "@/ui/screens/tool-views";
import { renderIn, testApp } from "./app-fixture";
import { assistantMessage, liveAssistant, sessionSnapshot } from "./timeline-fixture";
import { NO_PARENT } from "@/ui/screens/parentWork";
import { NO_WORKERS } from "@/ui/screens/workers";

const UNRELATED = {
  workers: NO_WORKERS,
  parentWork: NO_PARENT,
  workerActions: { interrupt: () => {} },
};

function session(content: string): DesktopSessionSnapshot {
  return {
    sessionId: "session-long",
    nodeDid: "did:test:node",
    agentDid: "agent-default",
    title: "Long session",
    previewText: content,
    status: "completed",
    goal: null,
    turnState: "completed",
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
      durableMessageCount: 1,
      providerMessageCount: 1,
      totalCompactedMessages: 0,
      sessionCompactionCount: null,
      requestReductionHistoryLoaded: false,
      compactions: [],
      lastRequest: null,
    },
    timelineItems: [
      assistantMessage({
        kind: "assistantMessage",
        itemKey: "assistant-1",
        sequence: 1,
        content,
        reasoning: null,
        timestamp: null,
        reconstruction: { state: "ready" },
      }),
    ],
  };
}

describe("SessionScreen transcript render boundary", () => {
  it("pages past empty display windows when the bridge only has a synthetic cursor", async () => {
    const selected = sessionSnapshot({
      sessionId: "control-only",
      nodeDid: "did:test:node",
      timelineItems: [],
      timelinePage: {
        totalItems: -1,
        pageItems: 0,
        hasOlder: true,
        hasNewer: false,
        oldestItemKey: "tools-80",
        newestItemKey: null,
      },
    });
    const app = testApp({ session: selected });
    const before = {
      sessionId: selected.sessionId,
      nodeDid: selected.nodeDid,
      rows: [],
      coveredFrom: 40,
      coveredThrough: 79,
      hasOlder: true,
      hasNewer: true,
      complete: true,
      unreadable: null,
      queryCount: 1,
    };
    const read = vi
      .spyOn(app.actions, "loadSessionRows")
      .mockResolvedValueOnce(before)
      .mockResolvedValueOnce({
        ...before,
        coveredFrom: 0,
        coveredThrough: 39,
        hasOlder: false,
        rows: [
          assistantMessage({
            sequence: 39,
            itemKey: "last-visible",
            content: "Earlier answer",
          }),
        ],
      })
      .mockResolvedValue(null);
    const scroller = document.createElement("div");
    Object.defineProperty(scroller, "clientHeight", { value: 640 });
    await act(async () => {
      renderIn(
        app,
        <TranscriptPanel
          {...UNRELATED}
          session={selected}
          scroller={scroller}
          inFlight={false}
        />,
      );
    });
    expect(read.mock.calls.map(([window]) => window)).toEqual([
      { kind: "before", sequence: 80 },
      { kind: "before", sequence: 40 },
    ]);
    expect(screen.getByText("Earlier answer")).toBeInTheDocument();
  });

  it("explains unavailable tool output without showing unreconstructed payload", () => {
    const tool = {
      itemKey: "tool",
      toolName: "command",
      statusKind: "success",
      reconstruction: { state: "denied" as const },
      presentation: {
        kind: "command" as const,
        command: "test",
        exitCode: 0,
        timedOut: false,
        failed: false,
        durationMs: null,
        cwd: null,
        executionMode: null,
        networkMode: null,
        stdout: "unshared output",
        stderr: "",
        fallbackOutput: null,
      },
    };
    renderIn(testApp(), <ToolBody tool={tool} />);
    expect(screen.getByTestId("tool-output-unavailable")).toHaveTextContent(
      "access denied",
    );
    expect(screen.queryByText("unshared output")).not.toBeInTheDocument();
  });

  it("explains unavailable assistant output without showing unreconstructed content", () => {
    const base = session("unshared output");
    const row = base.timelineItems[0]!;
    if (row.kind !== "assistantMessage") throw new Error("expected assistant row");
    const props = { ...UNRELATED, inFlight: false, scroller: null, content: null };
    /* a message still loading is held back up to SETTLE_MS before it says so */
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    let view: ReturnType<typeof renderIn>;
    try {
      view = renderIn(
        testApp(),
        <TranscriptPanel
          {...props}
          session={{
            ...base,
            timelineItems: [{ ...row, reconstruction: { state: "loading" } }],
          }}
        />,
      );
      act(() => vi.advanceTimersByTime(SETTLE_MS));
    } finally {
      vi.useRealTimers();
    }
    expect(screen.getByTestId("assistant-output-unavailable")).toHaveTextContent(
      "Loading message",
    );
    expect(screen.queryByText("unshared output")).not.toBeInTheDocument();
    view.rerender(
      <TranscriptPanel
        {...props}
        session={{
          ...base,
          timelineItems: [{ ...row, reconstruction: { state: "denied" } }],
        }}
      />,
    );
    expect(screen.getByTestId("assistant-output-unavailable")).toHaveTextContent(
      "access denied",
    );
    view.rerender(
      <TranscriptPanel
        {...props}
        session={{
          ...base,
          timelineItems: [{ ...row, reconstruction: { state: "invalid" } }],
        }}
      />,
    );
    expect(screen.getByTestId("assistant-output-unavailable")).toHaveTextContent(
      "could not be reconstructed",
    );
  });

  afterEach(() => vi.unstubAllGlobals());

  it("renders failures and retries through the app's action, then shows interruption", async () => {
    const failed = {
      ...session("partial response"),
      turnState: "failed",
      retryEligibility: { eligible: true, denialReason: null },
    };
    const app = testApp();
    const retry = vi.spyOn(app.actions, "retryMessage").mockResolvedValue(undefined);
    const props = { ...UNRELATED, inFlight: false, scroller: null, content: null };
    const view = renderIn(app, <TranscriptPanel {...props} session={failed} />);
    expect(screen.getByText("This turn couldn't finish")).toBeVisible();
    expect(
      screen.getByText("The request failed before a response was available."),
    ).toBeVisible();
    await act(async () =>
      fireEvent.click(screen.getByRole("button", { name: "Retry" })),
    );
    expect(retry).toHaveBeenCalledWith("request-1");
    view.rerender(
      <TranscriptPanel {...props} session={{ ...failed, turnState: "interrupted" }} />,
    );
    expect(screen.getByText("This response was stopped.")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
  });

  it("keeps unchanged rows out of unrelated session projection renders", () => {
    markdownRender.mockClear();
    const original = session("stable markdown");
    const props = { ...UNRELATED, inFlight: false, scroller: null, content: null };
    const view = renderIn(testApp(), <TranscriptPanel {...props} session={original} />);

    expect(markdownRender).toHaveBeenCalledTimes(1);

    const updated = { ...original, previewText: "projection-only update" };
    view.rerender(<TranscriptPanel {...props} session={updated} />);
    expect(markdownRender).toHaveBeenCalledTimes(1);

    view.rerender(<TranscriptPanel {...props} session={session("changed markdown")} />);
    expect(markdownRender).toHaveBeenCalledTimes(2);
  });

  it("draws saved replies once while a live reply grows", () => {
    vi.stubGlobal("matchMedia", () => ({ matches: true }));
    const saved = Array.from({ length: 20 }, (_, sequence) =>
      assistantMessage({
        sequence,
        itemKey: `saved-${sequence}`,
        content: `Saved reply ${sequence}`,
        timestamp: "2026-11-27T12:00:00Z",
      }),
    );
    const panel = (content: string) => (
      <TranscriptPanel
        {...UNRELATED}
        inFlight
        scroller={null}
        session={sessionSnapshot({
          turnState: "running",
          latestRequestId: "stream",
          timelineItems: [
            ...saved,
            liveAssistant({ itemKey: "live-assistant-stream", content }),
          ],
        })}
      />
    );
    markdownRender.mockClear();
    let text = "Streaming";
    const view = renderIn(testApp(), panel(text));
    for (let i = 1; i <= 50; i++) {
      text += ` ${i}`;
      view.rerender(panel(text));
    }
    expect(screen.getByTestId("live-assistant")).toHaveTextContent(text);
    expect(screen.getAllByText(/^Saved reply /)).toHaveLength(saved.length);
    const draws = markdownRender.mock.calls.filter(([body]) =>
      body.startsWith("Saved reply "),
    );
    expect(draws).toHaveLength(saved.length);
  });

  it("withholds copy and time from a live stand-in until the saved reply is ready", () => {
    vi.stubGlobal("matchMedia", () => ({ matches: true }));
    const live = liveAssistant({
      itemKey: "live-assistant-gap",
      content: "First part",
    });
    const loading = assistantMessage({
      itemKey: "saved-gap",
      requestId: "gap",
      timestamp: "2026-11-27T12:00:00Z",
      reconstruction: { state: "loading" },
    });
    const panel = (item: typeof live | typeof loading) => (
      <TranscriptPanel
        {...UNRELATED}
        inFlight={item.kind === "liveAssistant"}
        scroller={null}
        session={sessionSnapshot({
          latestRequestId: "gap",
          turnState: item.kind === "liveAssistant" ? "running" : "completed",
          timelineItems: [item],
        })}
      />
    );
    const view = renderIn(testApp(), panel(live));
    expect(screen.getByTestId("live-assistant")).toHaveTextContent("First part");
    view.rerender(panel(loading));
    expect(screen.queryByTestId("live-assistant")).not.toBeInTheDocument();
    expect(screen.getByText("First part")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Copy" })).not.toBeInTheDocument();
    expect(view.container.querySelector("time")).toBeNull();
    view.rerender(
      panel({
        ...loading,
        content: "First part and end",
        reconstruction: { state: "ready" },
      }),
    );
    expect(screen.getByText("First part and end")).toBeVisible();
    expect(screen.getByRole("button", { name: "Copy" })).toBeInTheDocument();
    expect(view.container.querySelector("time")).toHaveAttribute(
      "datetime",
      loading.timestamp,
    );
  });

  it("omits provider placeholders without editing the answer", () => {
    const base = session("answer");
    const props = { ...UNRELATED, inFlight: false, scroller: null, content: null };
    renderIn(
      testApp(),
      <TranscriptPanel
        {...props}
        session={{
          ...base,
          timelineItems: [
            assistantMessage({
              itemKey: "a",
              content: "Keep [redacted reasoning] verbatim",
              reasoning: "[encrypted reasoning]",
            }),
          ],
        }}
      />,
    );
    expect(screen.getByText("Keep [redacted reasoning] verbatim")).toBeVisible();
    expect(screen.queryByText(/Reasoning was not shared/)).toBeNull();
    expect(screen.queryByText(/encrypted reasoning/)).toBeNull();
  });
  it("keeps a late serving record on the reply timestamp without adding a row", () => {
    const base = session("stable markdown");
    const reply = assistantMessage({
      itemKey: "a",
      requestId: "request-1",
      sequence: 1,
      content: "Reply",
      timestamp: "2026-12-20T01:30:00Z",
    });
    const props = { ...UNRELATED, inFlight: false, scroller: null, content: null };
    const view = renderIn(
      testApp(),
      <TranscriptPanel {...props} session={{ ...base, timelineItems: [reply] }} />,
    );
    const message = screen.getByText("Reply");
    const n = view.container.querySelectorAll("[data-timeline-key]").length;
    view.rerender(
      <TranscriptPanel
        {...props}
        session={{
          ...base,
          timelineItems: [
            reply,
            {
              kind: "turnTarget",
              itemKey: "target",
              requestId: "request-1",
              backendId: "did:key:z6MkTest:backend",
              modelName: "test-model",
              sequence: 1,
            },
          ],
        }}
      />,
    );
    expect(screen.getByText("Reply")).toBe(message);
    expect(view.container.querySelectorAll("[data-timeline-key]")).toHaveLength(n);
    expect(view.container.querySelector("time")).toHaveAttribute(
      "aria-label",
      expect.stringContaining("test-model"),
    );
    expect(screen.queryByTestId("turn-target")).toBeNull();
    expect(view.container).not.toHaveTextContent("did:key:");
  });

  it("reports a recovered attempt without declaring the turn failed", () => {
    const props = { ...UNRELATED, inFlight: true, scroller: null, content: null };
    const base = session("retry");
    renderIn(
      testApp(),
      <TranscriptPanel
        {...props}
        session={{
          ...base,
          turnState: "running",
          latestRequestOutcome: { failureReason: "Overloaded", cancelCause: null },
        }}
      />,
    );
    expect(screen.getByText(/earlier attempt/)).toBeVisible();
    expect(screen.queryByText("This turn couldn't finish")).toBeNull();
  });

  it("opens shortened-context details on demand beside a failure", () => {
    const base = session("partial response");
    renderIn(
      testApp(),
      <TranscriptPanel
        {...UNRELATED}
        inFlight={false}
        scroller={null}
        session={{
          ...base,
          turnState: "failed",
          latestRequestOutcome: { failureReason: "Overloaded", cancelCause: null },
          timelineItems: [
            ...base.timelineItems,
            {
              kind: "requestContextReductionSummary",
              itemKey: "reduction",
              sequence: 2,
              requestDocId: "doc-1",
              requestId: "request-1",
              latestTimestamp: null,
              reductionCount: 3,
              compactedCount: 0,
              repairedCount: 1,
              latestEstimatedInputTokens: 84_210,
            },
          ],
        }}
      />,
    );
    const numbers = screen.getByText(/3 requests were shortened/);
    expect(numbers).not.toBeVisible();
    fireEvent.click(screen.getByText("Earlier messages were shortened for the model"));
    expect(numbers).toBeVisible();
    expect(screen.getByText("This turn couldn't finish")).toBeVisible();
  });

  it("shows the target that served a turn and its switch notice", () => {
    const base = session("stable markdown");
    const props = { ...UNRELATED, inFlight: false, scroller: null, content: null };
    const target = {
      kind: "turnTarget" as const,
      itemKey: "turn-target-request-1",
      requestId: "request-1",
      sequence: 1,
      backendId: "opencode-go",
      modelName: "kimi-k3.1-pro",
      notice:
        "Switched to opencode-go / kimi-k3.1-pro: zai-glm usage limit, resets 18:00.",
    };
    renderIn(
      testApp(),
      <TranscriptPanel
        {...props}
        session={{ ...base, timelineItems: [...base.timelineItems, target] }}
      />,
    );
    expect(screen.getByTestId("turn-target")).toHaveTextContent(
      "Switched to opencode-go / kimi-k3.1-pro: zai-glm usage limit, resets 18:00.",
    );
  });
});

import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { StrictMode, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  ChatHeader,
  ChatTranscriptPanel,
  MessageList,
} from "@source-inc/gents-desktop-chat";
import type {
  DesktopSessionSnapshot,
  RenderedTimelineItem,
} from "@source-inc/gents-desktop-client";
import {
  assistantMessage,
  liveAssistant,
  pendingUserTurn,
  sessionSnapshot,
  userMessage,
} from "./timeline-fixture";

function makeSession(
  overrides: Partial<DesktopSessionSnapshot> = {},
): DesktopSessionSnapshot {
  return sessionSnapshot({
    sessionId: "s1",
    nodeDid: "did:test:operator",
    turnState: "running",
    ...overrides,
  });
}

const pendingTurn: RenderedTimelineItem = pendingUserTurn({
  kind: "pendingUserTurn",
  itemKey: "p1",
  requestId: "req_1",
  content: "do the thing",
  selectedSkillIds: [],
  lifecycleState: "processing",
});

function expectReasoningBeforeAnswer() {
  const assistant = screen.getByTestId("assistant-message");
  const reasoning = assistant.querySelector(".reasoning-disclosure");
  const answer = assistant.querySelector(".message-content");
  expect(reasoning).not.toBeNull();
  expect(reasoning?.nextElementSibling).toBe(answer);
}

function allowTranscriptMotion() {
  vi.stubGlobal(
    "matchMedia",
    vi.fn().mockImplementation((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    })),
  );
}

describe("session context visibility", () => {
  it("shows current provider-view pressure and closes its details", () => {
    render(
      <ChatHeader
        agentLabel="mobile"
        context={{
          estimatedDurableTokens: 340_319,
          estimatedConversationTokens: 142_031,
          contextWindow: 480_000,
          compactionThreshold: 0.75,
          compactionThresholdTokens: 360_000,
          compactionStrategy: "StripThenSummarize",
          durableMessageCount: 804,
          providerMessageCount: 612,
          totalCompactedMessages: 40,
          sessionCompactionCount: null,
          requestReductionHistoryLoaded: false,
          compactions: [
            {
              compactionKey: "session-1:1",
              sequence: 1,
              messagesCompacted: 40,
              originalTokens: 263_000,
              compactedTokens: 22_000,
              createdAt: "2026-08-24T12:00:00Z",
            },
          ],
          lastRequest: {
            requestId: "request-1",
            callId: "call-4",
            callSequence: 4,
            turnIndex: 3,
            attempt: 1,
            estimator: "serialized_json_bytes_div_4_v1",
            estimatedInputTokens: 182_631,
            contextWindow: 480_000,
            compactionThresholdTokens: 262_080,
            configuredMaxOutputTokens: 64_000,
            effectiveMaxOutputTokens: 64_000,
            compactionReason: "below_threshold",
            preCompactionInputTokens: null,
            components: {
              messages: 150_000,
              documents: 1_000,
              toolSchemas: 27_400,
              additionalParameters: 1_200,
              outputSchema: 3_031,
            },
          },
        }}
        syncHealth={null}
        selectedSessionTitle="weekend triage"
        selectedSessionId="session-1"
        onRenameSessionTitle={vi.fn()}
      />,
    );

    expect(screen.getByText("Context ≈183k / 480k")).toBeInTheDocument();
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "182631");
    expect(screen.getByText("Last provider request")).toBeInTheDocument();
    expect(screen.getByText("Below threshold")).toBeInTheDocument();
    expect(screen.getByText("27,400")).toBeInTheDocument();
    expect(screen.getByText("142,031")).toBeInTheDocument();
    expect(screen.getByText("360,000 (75%)")).toBeInTheDocument();
    expect(screen.getByText("198,288 (58%)")).toBeInTheDocument();
    expect(screen.getByText("1 durable compaction")).toBeInTheDocument();
    expect(screen.getByText("263,000 → 22,000 tokens")).toBeInTheDocument();

    const meter = screen.getByTestId("context-meter") as HTMLDetailsElement;
    const summary = meter.querySelector("summary") as HTMLElement;
    meter.open = true;
    fireEvent.click(screen.getByTestId("context-meter-close"));
    expect(meter.open).toBe(false);
    expect(summary).toHaveFocus();

    meter.open = true;
    fireEvent.keyDown(window, { key: "Escape" });
    expect(meter.open).toBe(false);
    expect(summary).toHaveFocus();
  });
});

describe("legacy chat header context window", () => {
  it("reports a window the runtime rejects instead of presenting it as in use", () => {
    render(
      <ChatHeader
        agentLabel="mobile"
        context={{
          estimatedDurableTokens: 1_000,
          estimatedConversationTokens: 1_000,
          contextWindow: 128_000,
          contextWindowError:
            "profile p context window 900000 exceeds model m advertised maximum 872000",
          compactionThreshold: 0.75,
          compactionThresholdTokens: 96_000,
          compactionStrategy: "StripThenSummarize",
          durableMessageCount: 1,
          providerMessageCount: 1,
          totalCompactedMessages: 0,
          sessionCompactionCount: null,
          requestReductionHistoryLoaded: false,
          compactions: [],
          lastRequest: null,
        }}
        syncHealth={null}
        selectedSessionTitle="weekend triage"
        selectedSessionId="session-1"
        onRenameSessionTitle={vi.fn()}
      />,
    );
    const meter = screen.getByTestId("context-meter");
    expect(meter.querySelector("summary")).toHaveTextContent(
      "Context ≈1.0k / window unavailable",
    );
    expect(screen.getByRole("alert")).toHaveTextContent("advertised maximum 872000");
  });
});

describe("assistant reasoning order", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("renders completed reasoning before the assistant answer", () => {
    render(
      <MessageList
        timelineItems={[
          assistantMessage({
            kind: "assistantMessage",
            itemKey: "assistant-1",
            content: "Final answer",
            reasoning: "First I thought about it",
            reconstruction: { state: "ready" },
          }),
        ]}
      />,
    );

    expectReasoningBeforeAnswer();
  });

  it("renders streaming reasoning before the live assistant answer", () => {
    render(
      <MessageList
        timelineItems={[
          liveAssistant({
            kind: "liveAssistant",
            itemKey: "live-1",
            content: "Answer in progress",
            reasoning: "Thinking in progress",
          }),
        ]}
      />,
    );

    expectReasoningBeforeAnswer();
  });

  it("reveals a newly appended completed answer without animating loaded history", () => {
    allowTranscriptMotion();
    vi.useFakeTimers();
    const history: RenderedTimelineItem[] = [
      assistantMessage({
        kind: "assistantMessage",
        itemKey: "assistant-history",
        content: "This historical answer is immediately readable.",
        reconstruction: { state: "ready" },
      }),
    ];
    const { rerender } = render(
      <StrictMode>
        <MessageList timelineIdentity="session-1" timelineItems={history} />
      </StrictMode>,
    );
    expect(
      screen.getByText("This historical answer is immediately readable."),
    ).toBeInTheDocument();

    rerender(
      <StrictMode>
        <MessageList
          timelineIdentity="session-1"
          timelineItems={[
            ...history,
            assistantMessage({
              kind: "assistantMessage",
              itemKey: "assistant-new",
              content: "This newly synchronized answer arrived as one database update.",
              reconstruction: { state: "ready" },
            }),
          ]}
        />
      </StrictMode>,
    );

    expect(
      screen.queryByText(
        "This newly synchronized answer arrived as one database update.",
      ),
    ).not.toBeInTheDocument();
    for (let tick = 0; tick < 16; tick += 1) {
      act(() => vi.advanceTimersByTime(32));
    }
    expect(
      screen.getByText(
        "This newly synchronized answer arrived as one database update.",
      ),
    ).toBeInTheDocument();
  });

  it("keeps revealing while live response updates arrive faster than a reveal tick", () => {
    allowTranscriptMotion();
    vi.useFakeTimers();
    const chunks = [
      "0123456789abcdef",
      "0123456789abcdef one response chunk",
      "0123456789abcdef one response chunk and another chunk",
      "0123456789abcdef one response chunk and another chunk with a final tail",
    ];
    const liveItem = (content: string): RenderedTimelineItem =>
      liveAssistant({
        kind: "liveAssistant",
        itemKey: "live-assistant",
        content,
        reasoning: null,
      });
    const { container, rerender } = render(
      <MessageList timelineItems={[liveItem(chunks[0])]} />,
    );

    for (const chunk of chunks.slice(1)) {
      rerender(<MessageList timelineItems={[liveItem(chunk)]} />);
      act(() => vi.advanceTimersByTime(16));
    }

    const visibleText = () =>
      container.querySelector(".message-content")?.textContent ?? "";
    expect(visibleText().length).toBeGreaterThan(chunks[0].length);
    act(() => vi.advanceTimersByTime(1_000));
    expect(visibleText()).toContain(chunks.at(-1));
  });

  it("keeps an explicit responding indicator beside live answer text", () => {
    render(
      <MessageList
        timelineItems={[
          liveAssistant({
            kind: "liveAssistant",
            itemKey: "live-1",
            content: "Answer in progress",
            reasoning: null,
          }),
        ]}
      />,
    );

    expect(screen.getByRole("status")).toHaveTextContent("Responding");
  });

  it("does not restart reveal when a live overlay becomes a durable message", () => {
    vi.useFakeTimers();
    const answer = "The same response moves from the live overlay into history.";
    const { rerender } = render(
      <MessageList
        timelineIdentity="session-1"
        timelineItems={[
          liveAssistant({
            kind: "liveAssistant",
            itemKey: "live-assistant",
            content: answer,
            reasoning: null,
          }),
        ]}
      />,
    );

    rerender(
      <MessageList
        timelineIdentity="session-1"
        timelineItems={[
          assistantMessage({
            kind: "assistantMessage",
            itemKey: "message-7",
            content: answer,
            reasoning: null,
            reconstruction: { state: "ready" },
          }),
        ]}
      />,
    );

    expect(screen.getByText(answer)).toBeInTheDocument();
  });

  it("does not animate history when selecting another session", () => {
    const { rerender } = render(
      <MessageList
        timelineIdentity="session-1"
        timelineItems={[
          assistantMessage({
            kind: "assistantMessage",
            itemKey: "message-1",
            content: "First session history",
            reconstruction: { state: "ready" },
          }),
        ]}
      />,
    );

    rerender(
      <MessageList
        timelineIdentity="session-2"
        timelineItems={[
          assistantMessage({
            kind: "assistantMessage",
            itemKey: "message-2",
            content: "Second session history is immediately readable.",
            reconstruction: { state: "ready" },
          }),
        ]}
      />,
    );

    expect(
      screen.getByText("Second session history is immediately readable."),
    ).toBeInTheDocument();
  });
});

describe("ChatTranscriptPanel states", () => {
  beforeEach(() => {
    vi.spyOn(HTMLElement.prototype, "scrollTo");
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("shows a loading skeleton (not the first-message empty state) while a selected session loads", () => {
    render(<ChatTranscriptPanel selectedSessionId="s1" session={null} />);
    expect(screen.getByTestId("transcript-loading")).toBeInTheDocument();
    expect(screen.queryByText("Send the first message")).not.toBeInTheDocument();
  });

  it("reserves the first-message empty state for no selected session", () => {
    render(<ChatTranscriptPanel selectedSessionId={null} session={null} />);
    expect(screen.getByText("Send the first message")).toBeInTheDocument();
    expect(screen.queryByTestId("transcript-loading")).not.toBeInTheDocument();
  });

  it("shows the acknowledged send immediately while the session snapshot catches up", () => {
    render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={null}
        optimisticPendingTurn={{
          sessionId: "s1",
          requestId: "req_2",
          content: "check the upgrade",
          selectedSkillIds: [],
          lifecycleState: "pending",
          foldedIntoRequestId: null,
          origin: null,
          createdAt: "2026-08-20T19:40:12Z",
        }}
      />,
    );

    expect(screen.getByText("check the upgrade")).toBeInTheDocument();
    expect(screen.getByTestId("request-progress")).toHaveTextContent("Queued");
    expect(screen.queryByTestId("transcript-loading")).not.toBeInTheDocument();
  });

  it("hands the optimistic turn to the matching durable request without duplicating it", () => {
    render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({ timelineItems: [pendingTurn] })}
        optimisticPendingTurn={{
          sessionId: "s1",
          requestId: "req_1",
          content: "do the thing",
          selectedSkillIds: [],
          lifecycleState: "pending",
          foldedIntoRequestId: null,
          origin: null,
          createdAt: null,
        }}
      />,
    );

    expect(screen.getAllByText("do the thing")).toHaveLength(1);
    expect(screen.getByTestId("request-progress")).toHaveTextContent("Working");
  });

  it("hands the optimistic turn to the matching durable user message", () => {
    render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({
          timelineItems: [
            userMessage({
              kind: "userMessage",
              itemKey: "user_2",
              requestId: "req_2",
              content: "check the upgrade",
              reconstruction: { state: "ready" },
            }),
          ],
        })}
        optimisticPendingTurn={{
          sessionId: "s1",
          requestId: "req_2",
          content: "check the upgrade",
          selectedSkillIds: [],
          lifecycleState: "pending",
          foldedIntoRequestId: null,
          origin: null,
          createdAt: null,
        }}
      />,
    );

    expect(screen.getAllByText("check the upgrade")).toHaveLength(1);
    expect(screen.queryByTestId("request-progress")).not.toBeInTheDocument();
  });

  it("shows the thinking indicator while the turn runs and the assistant is silent", () => {
    render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({ timelineItems: [pendingTurn] })}
      />,
    );
    expect(screen.getByTestId("assistant-thinking")).toBeInTheDocument();
  });

  it("keeps the working indicator through route metadata and an empty provider placeholder", () => {
    render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({
          timelineItems: [
            pendingTurn,
            liveAssistant({
              itemKey: "l",
              content: "",
              reasoning: "[encrypted reasoning]",
            }),
            {
              kind: "turnTarget",
              requestId: "req_1",
              sequence: 1,
              itemKey: "route",
              backendId: "did:key:z6MkExample:backend",
              modelName: "test",
            },
          ],
        })}
      />,
    );
    expect(screen.getByTestId("assistant-thinking")).toBeInTheDocument();
    expect(screen.queryByTestId("turn-target")).toBeNull();
    expect(screen.queryByText(/encrypted reasoning/)).toBeNull();
  });

  it("hides the thinking indicator once live assistant content streams", () => {
    render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({
          timelineItems: [
            pendingTurn,
            liveAssistant({
              kind: "liveAssistant",
              itemKey: "l1",
              content: "first tokens",
            }),
          ],
        })}
      />,
    );
    expect(screen.queryByTestId("assistant-thinking")).not.toBeInTheDocument();
  });

  it("hides the thinking indicator on terminal turn states", () => {
    render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({
          turnState: "completed",
          timelineItems: [pendingTurn],
        })}
      />,
    );
    expect(screen.queryByTestId("assistant-thinking")).not.toBeInTheDocument();
  });

  it("hides the thinking indicator for an interrupted turn that retains its live overlay", () => {
    render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({
          turnState: "interrupted",
          timelineItems: [
            pendingTurn,
            liveAssistant({
              kind: "liveAssistant",
              itemKey: "l1",
              content: "partial output",
            }),
          ],
        })}
      />,
    );
    expect(screen.queryByTestId("assistant-thinking")).not.toBeInTheDocument();
    expect(screen.getByText("partial output")).toBeInTheDocument();
  });

  it("follows the transcript with instant (not smooth) scrolling on a fresh send", () => {
    render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({ timelineItems: [pendingTurn] })}
      />,
    );

    expect(HTMLElement.prototype.scrollTo).toHaveBeenCalledWith({
      top: expect.any(Number),
      behavior: "instant",
    });
  });

  it("keeps following when a streaming assistant before the tail grows", () => {
    const trailingTool: RenderedTimelineItem = {
      kind: "toolGroup",
      messageSequence: null,
      itemKey: "tools-1",
      tools: [
        {
          itemKey: "tool-1",
          toolName: "bash",
          statusKind: "running",
          presentation: {
            kind: "generic",
            summary: "still running",
            input: null,
            output: null,
          },
          reconstruction: { state: "ready" },
        },
      ],
    };
    const { rerender } = render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({
          timelineItems: [
            liveAssistant({ kind: "liveAssistant", itemKey: "live-1", content: "a" }),
            trailingTool,
          ],
        })}
      />,
    );
    vi.mocked(HTMLElement.prototype.scrollTo).mockClear();

    rerender(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({
          timelineItems: [
            liveAssistant({
              kind: "liveAssistant",
              itemKey: "live-1",
              content: "a much longer streamed answer",
            }),
            trailingTool,
          ],
        })}
      />,
    );

    expect(HTMLElement.prototype.scrollTo).toHaveBeenCalledWith({
      top: expect.any(Number),
      behavior: "instant",
    });
  });

  it("keeps following when tool presentation output changes", () => {
    const toolGroup = (output: string): RenderedTimelineItem => ({
      kind: "toolGroup",
      messageSequence: null,
      itemKey: "tools-1",
      tools: [
        {
          itemKey: "tool-1",
          toolName: "bash",
          statusKind: "running",
          presentation: {
            kind: "generic",
            summary: "still running",
            input: null,
            output,
          },
          reconstruction: { state: "ready" },
        },
      ],
    });
    const { rerender } = render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({ timelineItems: [toolGroup("first")] })}
      />,
    );
    vi.mocked(HTMLElement.prototype.scrollTo).mockClear();

    rerender(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({
          timelineItems: [toolGroup("first\nsecond\nthird")],
        })}
      />,
    );

    expect(HTMLElement.prototype.scrollTo).toHaveBeenCalledWith({
      top: expect.any(Number),
      behavior: "instant",
    });
  });

  it("loads an existing session at its tip", () => {
    const timelineItems: RenderedTimelineItem[] = Array.from(
      { length: 90 },
      (_, index) =>
        userMessage({
          kind: "userMessage",
          itemKey: `loaded-user-${index}`,
          content: `loaded-message-${index}`,
          reconstruction: { state: "ready" },
        }),
    );
    const { rerender } = render(
      <ChatTranscriptPanel selectedSessionId="s1" session={null} />,
    );
    const panel = screen.getByTestId("transcript-panel");
    Object.defineProperties(panel, {
      scrollHeight: { configurable: true, value: 1000 },
      scrollTop: { configurable: true, value: 0, writable: true },
      clientHeight: { configurable: true, value: 400 },
    });

    rerender(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({ timelineItems })}
      />,
    );

    expect(panel.scrollHeight - panel.clientHeight - panel.scrollTop).toBe(0);
    expect(screen.queryByText("loaded-message-49")).not.toBeInTheDocument();
    expect(screen.getByText("loaded-message-50")).toBeInTheDocument();

    panel.scrollTop = 100;
    fireEvent.scroll(panel);
    expect(screen.queryByText("loaded-message-49")).not.toBeInTheDocument();
  });

  it("re-engages follow after a local retry when its materialized user message arrives", async () => {
    const { rerender } = render(
      <ChatTranscriptPanel
        onRetryMessage={() => undefined}
        selectedSessionId="s1"
        session={makeSession({
          turnState: "failed",
          retryEligibility: { eligible: true, denialReason: null },
          latestRequestOutcome: {
            failureReason: "provider failed",
          } as DesktopSessionSnapshot["latestRequestOutcome"],
          latestRequestId: "req_1",
          timelineItems: [
            userMessage({
              kind: "userMessage",
              itemKey: "user_1",
              content: "do the thing",
              reconstruction: { state: "ready" },
            }),
          ],
        })}
      />,
    );

    const panel = screen.getByTestId("transcript-panel");
    Object.defineProperties(panel, {
      scrollHeight: { configurable: true, value: 1000 },
      scrollTop: { configurable: true, value: 100, writable: true },
      clientHeight: { configurable: true, value: 400 },
    });
    fireEvent.scroll(panel);
    fireEvent.click(screen.getByTestId("retry-turn"));

    rerender(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({
          latestRequestId: "req_2",
          timelineItems: [
            userMessage({
              kind: "userMessage",
              itemKey: "user_1",
              content: "do the thing",
              reconstruction: { state: "ready" },
            }),
            userMessage({
              kind: "userMessage",
              itemKey: "user_2",
              content: "do the thing",
              reconstruction: { state: "ready" },
            }),
          ],
        })}
      />,
    );

    await waitFor(() =>
      expect(panel.scrollHeight - panel.clientHeight - panel.scrollTop).toBe(0),
    );
  });

  it("re-engages follow from the optimistic request before latestRequestId catches up", async () => {
    const staleSession = makeSession({
      latestRequestId: "req_old",
      timelineItems: [
        userMessage({
          kind: "userMessage",
          itemKey: "user_old",
          requestId: "req_old",
          content: "earlier",
          reconstruction: { state: "ready" },
        }),
      ],
    });
    const { rerender } = render(
      <ChatTranscriptPanel selectedSessionId="s1" session={staleSession} />,
    );

    const panel = screen.getByTestId("transcript-panel");
    Object.defineProperties(panel, {
      scrollHeight: { configurable: true, value: 1000 },
      scrollTop: { configurable: true, value: 100, writable: true },
      clientHeight: { configurable: true, value: 400 },
    });
    fireEvent.scroll(panel);

    rerender(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={staleSession}
        optimisticPendingTurn={{
          sessionId: "s1",
          requestId: "req_new",
          content: "follow up",
          selectedSkillIds: [],
          lifecycleState: "pending",
          foldedIntoRequestId: null,
          origin: null,
          createdAt: "2026-08-20T20:00:00Z",
        }}
      />,
    );

    await waitFor(() =>
      expect(panel.scrollHeight - panel.clientHeight - panel.scrollTop).toBe(0),
    );
  });

  it("renders a trailing page and prepends older messages without moving the reading position", async () => {
    const timelineItems: RenderedTimelineItem[] = Array.from(
      { length: 90 },
      (_, index) =>
        userMessage({
          kind: "userMessage",
          itemKey: `user-${index}`,
          content: `message-${index}`,
          reconstruction: { state: "ready" },
        }),
    );
    const { rerender } = render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({ timelineItems })}
      />,
    );

    const panel = screen.getByTestId("transcript-panel");
    Object.defineProperties(panel, {
      scrollHeight: {
        configurable: true,
        get: () => panel.querySelectorAll(".message-card").length * 20 + 200,
      },
      scrollTop: { configurable: true, value: 0, writable: true },
      clientHeight: { configurable: true, value: 400 },
    });

    expect(screen.queryByText("message-49")).not.toBeInTheDocument();
    expect(screen.getByText("message-50")).toBeInTheDocument();
    expect(screen.getByText("message-89")).toBeInTheDocument();
    const retainedMessage = screen.getByText("message-50");

    fireEvent.wheel(screen.getByTestId("transcript-panel"), { deltaY: -20 });

    await waitFor(() => expect(screen.getByText("message-10")).toBeInTheDocument());
    expect(screen.queryByText("message-9")).not.toBeInTheDocument();
    expect(screen.getByText("message-50")).toBe(retainedMessage);
    expect(retainedMessage.isConnected).toBe(true);
    expect(panel.scrollTop).toBe(800);

    const streamingTimelineItems: RenderedTimelineItem[] = [
      ...timelineItems,
      assistantMessage({
        kind: "assistantMessage",
        itemKey: "assistant-90",
        content: "message-90",
        reconstruction: { state: "ready" },
      }),
    ];
    rerender(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({ timelineItems: streamingTimelineItems })}
      />,
    );

    expect(screen.getByText("message-10")).toBeInTheDocument();
    expect(screen.getByText("message-90")).toBeInTheDocument();

    panel.scrollTop = panel.scrollHeight - panel.clientHeight;
    fireEvent.scroll(panel);

    await waitFor(() =>
      expect(screen.queryByText("message-10")).not.toBeInTheDocument(),
    );
    expect(screen.getByText("message-11")).toBeInTheDocument();
  });

  it("requests exactly one remote page and retains the mounted tip rows", async () => {
    const allItems: RenderedTimelineItem[] = Array.from({ length: 80 }, (_, index) =>
      userMessage({
        kind: "userMessage",
        itemKey: `remote-${index}`,
        content: `remote-message-${index}`,
        reconstruction: { state: "ready" },
      }),
    );
    const onLoad = vi.fn();

    function RemotePageFixture() {
      const [session, setSession] = useState(
        makeSession({
          timelineItems: allItems.slice(40),
          timelinePage: {
            totalItems: 80,
            pageItems: 40,
            hasOlder: true,
            hasNewer: false,
            oldestItemKey: "remote-40",
            newestItemKey: "remote-79",
          },
        }),
      );
      return (
        <ChatTranscriptPanel
          selectedSessionId="s1"
          session={session}
          onLoadOlder={async () => {
            onLoad();
            setSession((current) => ({
              ...current,
              timelineItems: allItems,
              timelinePage: {
                totalItems: 80,
                pageItems: 80,
                hasOlder: false,
                hasNewer: false,
                oldestItemKey: "remote-0",
                newestItemKey: "remote-79",
              },
            }));
            return true;
          }}
        />
      );
    }

    render(<RemotePageFixture />);
    const retainedMessage = screen.getByText("remote-message-40");
    fireEvent.wheel(screen.getByTestId("transcript-panel"), { deltaY: -20 });

    await waitFor(() =>
      expect(screen.getByText("remote-message-0")).toBeInTheDocument(),
    );
    expect(onLoad).toHaveBeenCalledTimes(1);
    expect(screen.getByText("remote-message-40")).toBe(retainedMessage);
    expect(screen.queryByTestId("transcript-older-status")).not.toBeInTheDocument();
  });
  it("loads successive older pages when compact actions keep the same row count", async () => {
    const onLoad = vi.fn();
    const group = (index: number): RenderedTimelineItem => ({
      kind: "toolGroup",
      itemKey: `tools-${index}`,
      messageSequence: index,
      tools: [
        {
          itemKey: `action-${index}`,
          toolName: "bash",
          statusKind: "success",
          reconstruction: { state: "ready" },
          presentation: {
            kind: "generic",
            summary: "Ran a command",
            input: null,
            output: null,
          },
        },
      ],
    });
    function CompactHistory() {
      const [session, setSession] = useState(() =>
        makeSession({
          timelineItems: [group(3)],
          timelinePage: {
            totalItems: 4,
            pageItems: 1,
            hasOlder: true,
            hasNewer: false,
            oldestItemKey: "tools-3",
            newestItemKey: "tools-3",
          },
        }),
      );
      return (
        <ChatTranscriptPanel
          selectedSessionId="s1"
          session={session}
          compactTools
          onLoadOlder={async () => {
            onLoad();
            setSession((current) => {
              const index = 3 - onLoad.mock.calls.length;
              return {
                ...current,
                timelineItems: [group(index), ...current.timelineItems],
                timelinePage: {
                  ...current.timelinePage!,
                  oldestItemKey: `tools-${index}`,
                  hasOlder: index > 0,
                },
              };
            });
            return true;
          }}
        />
      );
    }
    render(<CompactHistory />);
    const older = screen.getByRole("button", { name: "Load older messages" });
    fireEvent.click(older);
    await waitFor(() => expect(older).not.toBeDisabled());
    fireEvent.click(older);
    await waitFor(() => expect(onLoad).toHaveBeenCalledTimes(2));
    fireEvent.click(older);
    await waitFor(() => expect(onLoad).toHaveBeenCalledTimes(3));
    expect(
      screen.queryByRole("button", { name: "Load older messages" }),
    ).not.toBeInTheDocument();
  });
  it("keeps Load older messages in place while the pointer is pressed", async () => {
    vi.stubGlobal("PointerEvent", MouseEvent);
    const onLoadOlder = vi.fn(async () => false);
    const timelinePage = {
      totalItems: 2,
      pageItems: 1,
      hasOlder: true,
      hasNewer: false,
      oldestItemKey: "answer",
      newestItemKey: "answer",
    };
    const panelFor = (content: string) => (
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({
          timelinePage,
          timelineItems: [liveAssistant({ itemKey: "answer", content })],
        })}
        onLoadOlder={onLoadOlder}
      />
    );
    const { rerender } = render(panelFor("Streaming response"));
    const panel = screen.getByTestId("transcript-panel");
    Object.defineProperties(panel, {
      scrollHeight: { configurable: true, value: 1000 },
      scrollTop: { configurable: true, writable: true, value: 0 },
      clientHeight: { configurable: true, value: 400 },
    });
    vi.spyOn(panel, "scrollTo").mockImplementation(
      (options: ScrollToOptions | number | undefined, y?: number) => {
        const top = typeof options === "number" ? y : options?.top;
        panel.scrollTop = Math.min(
          top ?? panel.scrollTop,
          panel.scrollHeight - panel.clientHeight,
        );
      },
    );

    const older = screen.getByRole("button", { name: "Load older messages" });
    fireEvent.pointerDown(older, { button: 0 });
    rerender(panelFor("Streaming response updated while the pointer was held"));
    expect(panel.scrollTop).toBe(0);
    expect(onLoadOlder).not.toHaveBeenCalled();

    fireEvent.pointerCancel(older);
    rerender(panelFor("Streaming continues after the cancelled press"));
    expect(panel.scrollTop).toBe(600);
    expect(onLoadOlder).not.toHaveBeenCalled();
    fireEvent.pointerDown(older, { button: 0 });
    await act(async () => {
      fireEvent.pointerUp(older, { button: 0 });
      fireEvent.click(older);
    });
    expect(onLoadOlder).toHaveBeenCalledTimes(1);
  });

  it("keeps the reader in place when a background request replaces the active request", () => {
    const timelineItems = [
      userMessage({
        itemKey: "user-1",
        requestId: "request-1",
        content: "Work on this project",
      }),
      liveAssistant({ itemKey: "answer", content: "Progress" }),
    ];
    const { rerender } = render(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({ latestRequestId: "request-1", timelineItems })}
      />,
    );
    const panel = screen.getByTestId("transcript-panel");
    Object.defineProperties(panel, {
      scrollHeight: { configurable: true, value: 1000 },
      scrollTop: { configurable: true, writable: true, value: 100 },
      clientHeight: { configurable: true, value: 400 },
    });
    fireEvent.scroll(panel);
    rerender(
      <ChatTranscriptPanel
        selectedSessionId="s1"
        session={makeSession({ latestRequestId: "background-2", timelineItems })}
      />,
    );
    expect(panel.scrollTop).toBe(100);
    expect(
      screen.getByRole("button", { name: "Scroll to bottom" }),
    ).toBeInTheDocument();
  });
  it("holds the reading anchor while remote pagination crosses hidden input pages", async () => {
    let finish!: () => void;
    const pending = new Promise<void>((resolve) => {
      finish = resolve;
    });
    const recent = userMessage({ itemKey: "recent", content: "Recent message" });
    function HiddenHistory() {
      const [session, setSession] = useState(() =>
        makeSession({
          timelineItems: [recent],
          timelinePage: {
            totalItems: -1,
            pageItems: 1,
            hasOlder: true,
            hasNewer: false,
            oldestItemKey: "recent",
            newestItemKey: "recent",
          },
        }),
      );
      return (
        <ChatTranscriptPanel
          selectedSessionId="s1"
          session={session}
          onLoadOlder={async () => {
            setSession((current) => ({
              ...current,
              timelinePage: { ...current.timelinePage!, oldestItemKey: "hidden-input" },
            }));
            await pending;
            setSession((current) => ({
              ...current,
              timelineItems: [
                userMessage({ itemKey: "older", content: "Older message" }),
                recent,
              ],
              timelinePage: {
                ...current.timelinePage!,
                oldestItemKey: "older",
                hasOlder: false,
              },
            }));
            return true;
          }}
        />
      );
    }
    render(<HiddenHistory />);
    const panel = screen.getByTestId("transcript-panel");
    Object.defineProperties(panel, {
      scrollHeight: {
        configurable: true,
        get: () => panel.querySelectorAll(".message-card").length * 200 + 200,
      },
      scrollTop: { configurable: true, writable: true, value: 0 },
      clientHeight: { configurable: true, value: 200 },
    });
    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
    await act(async () => {
      await Promise.resolve();
    });
    await act(async () => {
      finish();
      await pending;
    });
    await waitFor(() => expect(panel.scrollTop).toBe(200));
  });
});

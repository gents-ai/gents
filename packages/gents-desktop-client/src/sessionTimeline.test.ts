import { expect, it } from "vitest";
import { mergeSessionTipSnapshot } from "./sessionTimeline.js";
import type { DesktopSessionSnapshot, RenderedTimelineItem } from "./types.js";

function session(): DesktopSessionSnapshot {
  return {
    sessionId: "session",
    nodeDid: "node",
    agentDid: null,
    title: null,
    previewText: null,
    status: null,
    goal: null,
    turnState: "running",
    latestRequestId: "request",
    retryEligibility: { eligible: false, denialReason: null },
    latestRequestOutcome: null,
    pendingTurn: null,
    queuedTurns: [],
    foldedInputs: [],
    context: {
      estimatedDurableTokens: 0,
      estimatedConversationTokens: 0,
      contextWindow: 1000,
      compactionThreshold: 0.8,
      compactionThresholdTokens: 800,
      compactionStrategy: "none",
      durableMessageCount: 0,
      providerMessageCount: 0,
      totalCompactedMessages: 0,
      sessionCompactionCount: null,
      requestReductionHistoryLoaded: false,
      compactions: [],
      lastRequest: null,
    },
    timelineItems: [
      {
        kind: "liveAssistant",
        itemKey: "live",
        content: "Streaming response",
        reasoning: null,
      },
    ],
    liveCursor: "current-output",
    projectionRevision: { storeVersion: 1, provenanceVersion: 1 },
  };
}

it("updates physical ownership and terminal facts even when assistant text is unchanged", () => {
  const item: RenderedTimelineItem = {
    kind: "assistantMessage",
    itemKey: "answer",
    requestId: "logical",
    content: "Done",
    reasoning: null,
    timestamp: null,
    requestTurn: {
      requestDocId: "physical",
      requestId: "logical",
      settled: false,
    },
    sequence: 1,
    reconstruction: { state: "ready" },
  };
  const current = { ...session(), timelineItems: [item] };
  const nextItem = {
    ...item,
    requestTurn: { ...item.requestTurn!, settled: true },
  };
  const tip: DesktopSessionSnapshot = {
    ...current,
    timelineItems: [nextItem],
    timelinePage: {
      totalItems: 1,
      pageItems: 1,
      hasOlder: false,
      hasNewer: false,
      oldestItemKey: "answer",
      newestItemKey: "answer",
    },
  };
  const merged = mergeSessionTipSnapshot(current, tip);
  expect(merged.timelineItems[0]).toBe(nextItem);
  expect(current.timelineItems[0]).toBe(item);
  expect(mergeSessionTipSnapshot(merged, tip).timelineItems[0]).toBe(nextItem);
});

it("reuses an unchanged turn target and replaces one whose target or notice changed", () => {
  const target: RenderedTimelineItem = {
    kind: "turnTarget",
    itemKey: "turn-target-request",
    requestId: "request",
    sequence: 1,
    backendId: "backend-a",
    modelName: "model-a",
    notice: null,
  };
  const page = {
    totalItems: 1,
    pageItems: 1,
    hasOlder: false,
    hasNewer: false,
    oldestItemKey: target.itemKey,
    newestItemKey: target.itemKey,
  };
  const current = { ...session(), timelineItems: [target], timelinePage: page };
  const same = { ...target };
  expect(
    mergeSessionTipSnapshot(current, { ...current, timelineItems: [same] })
      .timelineItems[0],
  ).toBe(target);
  const changed = {
    ...target,
    backendId: "backend-b",
    notice: "Switched to backend-b / model-a: backend-a usage limit.",
  };
  expect(
    mergeSessionTipSnapshot(current, { ...current, timelineItems: [changed] })
      .timelineItems[0],
  ).toBe(changed);
});

it("does not retain an older page when another node has the same session and row keys", () => {
  const row = (sequence: number): RenderedTimelineItem => ({
    kind: "assistantMessage",
    itemKey: String(sequence),
    content: "Answer " + sequence,
    reasoning: null,
    sequence,
    timestamp: null,
    reconstruction: { state: "ready" },
  });
  const current = { ...session(), timelineItems: [row(1), row(2)] };
  const tip = {
    ...session(),
    nodeDid: "peer",
    timelineItems: [row(2)],
    timelinePage: {
      totalItems: 2,
      pageItems: 1,
      hasOlder: true,
      hasNewer: false,
      oldestItemKey: "2",
      newestItemKey: "2",
    },
  };
  expect(mergeSessionTipSnapshot(current, tip)).toEqual(tip);
});

it("refreshes captured inputs and attribution even when the message text stays the same", () => {
  const rows: RenderedTimelineItem[] = [
    {
      kind: "userMessage",
      itemKey: "sent",
      ownsTurn: true,
      sequence: 1,
      content: "Review",
      timestamp: null,
      reconstruction: { state: "ready" },
    },
    {
      kind: "pendingUserTurn",
      itemKey: "pending",
      requestId: "queued",
      content: "Review",
      selectedSkillIds: [],
      lifecycleState: null,
      foldedIntoRequestId: null,
      origin: null,
      createdAt: null,
    },
  ];
  const current = {
    ...session(),
    timelineItems: rows,
    timelinePage: {
      totalItems: 2,
      pageItems: 2,
      hasOlder: false,
      hasNewer: false,
      oldestItemKey: "sent",
      newestItemKey: "pending",
    },
  };
  for (const change of [
    {
      capturedContext: [
        {
          kind: "file",
          source: "editor",
          capturedAt: "now",
          uri: "file:///a",
          terminalName: null,
          workspaceUri: null,
          version: 2,
          unsaved: true,
          range: null,
          content: "draft",
        },
      ],
    },
    {
      attachments: [
        { name: "a.png", mediaType: "image/png", digest: "abc", size: 5 },
      ],
    },
    { questionReply: { sourceDocId: "question" } },
    { startedGoalId: "goal" },
    { selectedSkillIds: ["review"] },
  ] satisfies Partial<
    Extract<RenderedTimelineItem, { kind: "userMessage" }>
  >[]) {
    const updated = {
      ...current,
      timelineItems: rows.map((row) => ({ ...row, ...change })),
    };
    expect(mergeSessionTipSnapshot(current, updated)).toEqual(updated);
    expect(mergeSessionTipSnapshot(updated, current)).toEqual(current);
  }
});

function page(items: RenderedTimelineItem[]): DesktopSessionSnapshot {
  return {
    ...session(),
    timelineItems: items,
    timelinePage: {
      totalItems: -1,
      pageItems: items.length,
      hasOlder: true,
      hasNewer: false,
      oldestItemKey: items.find((item) => item.kind === "assistantMessage")!
        .itemKey,
      newestItemKey: items.at(-1)!.itemKey,
    },
  };
}

function answer(sequence: number): RenderedTimelineItem {
  return {
    kind: "assistantMessage",
    itemKey: "answer-" + sequence,
    sequence,
    content: "Answer " + sequence,
    reasoning: null,
    timestamp: null,
    reconstruction: { state: "ready" },
  };
}

const pending: RenderedTimelineItem = {
  kind: "pendingUserTurn",
  itemKey: "pending-queued",
  requestId: "queued",
  content: "Review",
  lifecycleState: "pending",
  selectedSkillIds: [],
  foldedIntoRequestId: null,
  origin: null,
  createdAt: null,
};

it("refreshes a pending input anchored to the first visible message when the tip expands", () => {
  const current = page([pending, answer(2)]);
  const updated = { ...pending, lifecycleState: "interrupted" as const };
  const tip = page([answer(1), updated, answer(2)]);
  const merged = mergeSessionTipSnapshot(current, tip);
  expect(merged.timelineItems).toEqual([updated, answer(2)]);
  expect(merged.timelinePage?.oldestItemKey).toBe("answer-2");
});

it("keeps older history when a pending input first appears before the overlap", () => {
  const current = page([answer(1), answer(2)]);
  const tip = page([pending, answer(2), answer(3)]);
  const merged = mergeSessionTipSnapshot(current, tip);
  expect(merged.timelineItems).toEqual([
    answer(1),
    pending,
    answer(2),
    answer(3),
  ]);
  expect(merged.timelinePage?.oldestItemKey).toBe("answer-1");
});

it("shows a moved pending input and model notice once in their latest positions", () => {
  const target: RenderedTimelineItem = {
    kind: "turnTarget",
    itemKey: "turn-target-request",
    requestId: "request",
    sequence: 1,
    backendId: "backend",
    modelName: "model",
    notice: null,
  };
  const current = page([pending, answer(1), target, answer(2)]);
  const moved = { ...pending, lifecycleState: "interrupted" as const };
  const tip = page([answer(2), moved, answer(3), { ...target, sequence: 3 }]);
  const merged = mergeSessionTipSnapshot(current, tip);
  expect(merged.timelineItems).toEqual([answer(1), ...tip.timelineItems]);
  expect(merged.timelinePage?.pageItems).toBe(5);
  expect(mergeSessionTipSnapshot(merged, tip)).toEqual(merged);
});

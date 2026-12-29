import type { DesktopSessionSnapshot, RenderedTimelineItem } from "./types.js";

function timelineItemIdentity(item: RenderedTimelineItem) {
  return `${item.kind}:${item.itemKey}`;
}

/** A pending turn whose input already has its saved row is not drawn: one
 *  message is one row, wherever the two were read from. */
export function removeMaterializedPendingTurns(items: RenderedTimelineItem[]) {
  const materialized = new Set(
    items.flatMap((item) =>
      item.kind === "userMessage" || item.kind === "automatedInput"
        ? [
            item.inputRequestId ??
              (item.kind === "userMessage" && item.ownsTurn
                ? item.requestId
                : null),
          ].filter((id): id is string => Boolean(id))
        : [],
    ),
  );
  return items.filter(
    (item) =>
      item.kind !== "pendingUserTurn" || !materialized.has(item.requestId),
  );
}

function sameOptionalStrings(
  left: string[] | undefined,
  right: string[] | undefined,
) {
  if (left === right) return true;
  if (!left || !right || left.length !== right.length) return false;
  return left.every((value, index) => value === right[index]);
}

type InputRow = Extract<
  RenderedTimelineItem,
  { kind: "userMessage" | "pendingUserTurn" }
>;

function sameInputMetadata(previous: InputRow, next: InputRow) {
  const left = previous.capturedContext;
  const right = next.capturedContext;
  return (
    previous.startedGoalId === next.startedGoalId &&
    sameOptionalStrings(
      previous.selectedSkillIds ?? undefined,
      next.selectedSkillIds ?? undefined,
    ) &&
    JSON.stringify(previous.questionReply) ===
      JSON.stringify(next.questionReply) &&
    JSON.stringify(previous.attachments) === JSON.stringify(next.attachments) &&
    (left === right ||
      (!!left &&
        !!right &&
        left.length === right.length &&
        left.every(({ content, ...metadata }, index) => {
          const { content: nextContent, ...nextMetadata } = right[index];
          return (
            content === nextContent &&
            JSON.stringify(metadata) === JSON.stringify(nextMetadata)
          );
        })))
  );
}

function timelineItemUnchanged(
  previous: RenderedTimelineItem,
  next: RenderedTimelineItem,
) {
  if (previous.kind !== next.kind || previous.itemKey !== next.itemKey)
    return false;
  switch (previous.kind) {
    case "userMessage":
      return (
        next.kind === "userMessage" &&
        previous.requestId === next.requestId &&
        previous.ownsTurn === next.ownsTurn &&
        sameInputMetadata(previous, next) &&
        previous.inputRequestId === next.inputRequestId &&
        previous.sequence === next.sequence &&
        previous.content === next.content &&
        previous.timestamp === next.timestamp &&
        previous.reconstruction.state === next.reconstruction.state &&
        previous.reconstruction.error === next.reconstruction.error &&
        previous.reconstruction.deniedDependencyDocId ===
          next.reconstruction.deniedDependencyDocId
      );
    case "assistantMessage":
      return (
        next.kind === "assistantMessage" &&
        previous.requestId === next.requestId &&
        JSON.stringify(previous.requestTurn) ===
          JSON.stringify(next.requestTurn) &&
        previous.sequence === next.sequence &&
        previous.content === next.content &&
        previous.reasoning === next.reasoning &&
        previous.timestamp === next.timestamp &&
        previous.reconstruction.state === next.reconstruction.state &&
        previous.reconstruction.error === next.reconstruction.error &&
        previous.reconstruction.deniedDependencyDocId ===
          next.reconstruction.deniedDependencyDocId
      );
    case "requestContextReductionSummary":
      return (
        next.kind === "requestContextReductionSummary" &&
        previous.sequence === next.sequence &&
        previous.requestDocId === next.requestDocId &&
        previous.requestId === next.requestId &&
        previous.reductionCount === next.reductionCount &&
        previous.compactedCount === next.compactedCount &&
        previous.repairedCount === next.repairedCount &&
        previous.latestEstimatedInputTokens ===
          next.latestEstimatedInputTokens &&
        previous.latestTimestamp === next.latestTimestamp
      );
    case "sessionCompaction":
      return (
        next.kind === "sessionCompaction" &&
        previous.sequence === next.sequence &&
        previous.messagesCompacted === next.messagesCompacted &&
        previous.originalTokens === next.originalTokens &&
        previous.compactedTokens === next.compactedTokens &&
        previous.timestamp === next.timestamp &&
        previous.summary === next.summary &&
        sameOptionalStrings(
          previous.filesRead ?? undefined,
          next.filesRead ?? undefined,
        ) &&
        sameOptionalStrings(
          previous.filesModified ?? undefined,
          next.filesModified ?? undefined,
        )
      );
    case "turnTarget":
      return (
        next.kind === "turnTarget" &&
        previous.requestId === next.requestId &&
        previous.sequence === next.sequence &&
        previous.backendId === next.backendId &&
        previous.modelName === next.modelName &&
        previous.notice === next.notice
      );
    case "pendingUserTurn":
      return (
        next.kind === "pendingUserTurn" &&
        previous.requestId === next.requestId &&
        previous.content === next.content &&
        previous.lifecycleState === next.lifecycleState &&
        previous.foldedIntoRequestId === next.foldedIntoRequestId &&
        JSON.stringify(previous.origin) === JSON.stringify(next.origin) &&
        previous.createdAt === next.createdAt &&
        sameInputMetadata(previous, next)
      );
    case "automatedInput":
      return (
        next.kind === "automatedInput" &&
        previous.requestId === next.requestId &&
        previous.inputRequestId === next.inputRequestId &&
        previous.sequence === next.sequence &&
        previous.content === next.content &&
        previous.timestamp === next.timestamp &&
        JSON.stringify(previous.origin) === JSON.stringify(next.origin) &&
        previous.reconstruction.state === next.reconstruction.state &&
        previous.reconstruction.error === next.reconstruction.error &&
        previous.reconstruction.deniedDependencyDocId ===
          next.reconstruction.deniedDependencyDocId
      );
    case "liveAssistant":
      return (
        next.kind === "liveAssistant" &&
        previous.content === next.content &&
        previous.reasoning === next.reasoning
      );
    case "toolGroup":
      return (
        next.kind === "toolGroup" &&
        JSON.stringify(previous) === JSON.stringify(next)
      );
  }
}

function reuseUnchangedTimelineItems(
  previous: RenderedTimelineItem[],
  next: RenderedTimelineItem[],
) {
  const previousByIdentity = new Map(
    previous.map((item) => [timelineItemIdentity(item), item]),
  );
  return next.map((item) => {
    const existing = previousByIdentity.get(timelineItemIdentity(item));
    return existing && timelineItemUnchanged(existing, item) ? existing : item;
  });
}

function hasDurableSequence(item: RenderedTimelineItem): boolean {
  switch (item.kind) {
    case "userMessage":
    case "assistantMessage":
    case "requestContextReductionSummary":
    case "sessionCompaction":
    case "turnTarget":
    case "automatedInput":
      return item.sequence != null;
    case "toolGroup":
      return item.messageSequence != null;
    case "pendingUserTurn":
    case "liveAssistant":
      return false;
  }
}

export function mergeSessionTipSnapshot(
  current: DesktopSessionSnapshot | null,
  tip: DesktopSessionSnapshot,
): DesktopSessionSnapshot {
  if (
    !current ||
    current.sessionId !== tip.sessionId ||
    current.nodeDid !== tip.nodeDid ||
    !tip.timelinePage ||
    tip.timelinePage.hasNewer
  ) {
    return tip;
  }
  const firstShown = current.timelineItems.find(hasDurableSequence);
  let shownFrom = firstShown
    ? tip.timelineItems.findIndex(
        (item) =>
          timelineItemIdentity(item) === timelineItemIdentity(firstShown),
      )
    : -1;
  while (
    shownFrom > 0 &&
    tip.timelineItems[shownFrom - 1].kind === "pendingUserTurn"
  ) {
    shownFrom--;
  }
  const trimmed = shownFrom > 0;
  const next = {
    ...tip,
    timelineItems: trimmed
      ? tip.timelineItems.slice(shownFrom)
      : tip.timelineItems,
    timelinePage: trimmed
      ? {
          ...tip.timelinePage,
          hasOlder: true,
          oldestItemKey: firstShown!.itemKey,
        }
      : tip.timelinePage,
  };

  const firstIncoming = next.timelineItems.find(hasDurableSequence);
  const overlapIndex = firstIncoming
    ? current.timelineItems.findIndex(
        (item) =>
          timelineItemIdentity(item) === timelineItemIdentity(firstIncoming),
      )
    : -1;
  let retainedPrefix: RenderedTimelineItem[] = [];
  if (next.timelinePage.hasOlder && overlapIndex > 0) {
    const incomingIds = new Set(next.timelineItems.map(timelineItemIdentity));
    retainedPrefix = current.timelineItems
      .slice(0, overlapIndex)
      .filter((item) => !incomingIds.has(timelineItemIdentity(item)));
  }
  const timelineItems = reuseUnchangedTimelineItems(
    current.timelineItems,
    removeMaterializedPendingTurns([...retainedPrefix, ...next.timelineItems]),
  );

  const currentPage = current.timelinePage ?? next.timelinePage;
  const hasSyntheticOlderCursor =
    overlapIndex >= 0 &&
    currentPage.oldestItemKey != null &&
    currentPage.oldestItemKey !== firstShown?.itemKey;
  const preserveLoadedOlderState =
    retainedPrefix.length > 0 || hasSyntheticOlderCursor;

  return {
    ...next,
    timelineItems,
    timelinePage: {
      ...next.timelinePage,
      pageItems: timelineItems.length,
      hasOlder: preserveLoadedOlderState
        ? currentPage.hasOlder
        : next.timelinePage.hasOlder,
      oldestItemKey: preserveLoadedOlderState
        ? currentPage.oldestItemKey
        : next.timelinePage.oldestItemKey,
    },
  };
}

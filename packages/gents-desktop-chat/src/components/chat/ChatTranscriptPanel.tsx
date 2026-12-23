import { readableReasoning } from "../transcript/readableReasoning.js";
import { isRoutineTarget } from "../transcript/TurnTargetItem.js";
import {
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";

import { lastActivity, type OptimisticPendingTurn } from "../../chat-shell.js";
import type {
  DesktopSessionSnapshot,
  RenderedTimelineItem,
} from "@source-inc/gents-desktop-client";
import { LIST_WINDOW_THRESHOLD } from "@source-inc/gents-desktop-ui";
import {
  isTerminalTurnState,
  snapshotGoalShown,
} from "@source-inc/gents-desktop-client";
import { MessageList } from "../Transcript.js";
import { timelineKey } from "../transcript/TimelineItem.js";
import { isHiddenRuntimeInput } from "../transcript/runtimeInputs.js";
import {
  coalesceToolGroups,
  type CompactTimelineItem,
} from "../transcript/CompactToolGroup.js";

export type ChatTranscriptPanelProps = {
  selectedSessionId: string | null;
  session: DesktopSessionSnapshot | null;
  localSendRequestId?: string | null;
  optimisticPendingTurn?: OptimisticPendingTurn | null;
  activity?: ReactNode;
  renderAfterItem?: (item: RenderedTimelineItem) => ReactNode;
  onEditUserMessage?: (
    item: Extract<RenderedTimelineItem, { kind: "userMessage" }>,
  ) => void;
  onRetryMessage?: (requestId: string) => void | Promise<void>;
  retryUnavailableHint?: string | null;
  onLoadOlder?: () => Promise<boolean>;
  showGoal?: boolean;
  compactTools?: boolean;
};

export const TRANSCRIPT_PAGE_SIZE = 40;
const TRANSCRIPT_RETAINED_ITEMS = TRANSCRIPT_PAGE_SIZE * 2;
const RESPONSE_ERROR_SUMMARY = "The assistant couldn't complete this turn.";

function scrollPanelToTip(panel: HTMLElement) {
  panel.scrollTo({ top: panel.scrollHeight, behavior: "instant" });
}

/** Viewport corrections must be immediate; a delayed correction can target a different row range. */
export function ChatTranscriptPanel({
  selectedSessionId,
  session,
  optimisticPendingTurn,
  localSendRequestId,
  activity,
  renderAfterItem,
  onEditUserMessage,
  onRetryMessage,
  retryUnavailableHint,
  onLoadOlder,
  showGoal = true,
  compactTools = false,
}: ChatTranscriptPanelProps) {
  const [transcriptPanel, setTranscriptPanel] = useState<HTMLElement | null>(
    null,
  );
  const [autoFollowTranscript, setAutoFollowTranscript] = useState(true);
  const [transcriptWindow, setTranscriptWindow] = useState({
    sessionId: selectedSessionId,
    timelineLength: 0,
    visibleCount: TRANSCRIPT_PAGE_SIZE,
  });
  const prependScrollHeightRef = useRef<number | null>(null);
  const resumeAfterHistoryPress = useRef(false);
  const pageFlight = useRef(false);
  const pageGeneration = useRef(0);
  const lastScrollTop = useRef(0);
  const touchY = useRef<number | undefined>(undefined);
  const [retryingRequestId, setRetryingRequestId] = useState<string | null>(
    null,
  );
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [awayFromBottom, setAwayFromBottom] = useState(false);
  const [newContentBelow, setNewContentBelow] = useState(false);
  /* this panel sees one snapshot, so its Goal is that read's, shown only when
     it is a current verified Goal (Lean `SessionObservation.shown`) */
  const goalShown = session ? snapshotGoalShown(session) : null;
  const shownGoal =
    goalShown?.kind === "current" && goalShown.view.kind === "goal"
      ? goalShown.view.goal
      : null;

  const sourceTimelineItems = useMemo<RenderedTimelineItem[]>(() => {
    const durable = (session?.timelineItems ?? []).filter(
      (item) => !isHiddenRuntimeInput(item),
    );
    if (
      !optimisticPendingTurn ||
      optimisticPendingTurn.sessionId !== selectedSessionId
    ) {
      return durable;
    }
    const hasOwner = durable.some(
      (item) =>
        (item.kind === "pendingUserTurn" &&
          item.requestId === optimisticPendingTurn.requestId) ||
        (item.kind === "userMessage" &&
          (item.inputRequestId ?? (item.ownsTurn ? item.requestId : null)) ===
            optimisticPendingTurn.requestId),
    );
    if (hasOwner) {
      return durable;
    }
    const after = optimisticPendingTurn.afterItemKey;
    const anchor =
      after == null ? -1 : durable.findIndex((item) => item.itemKey === after);
    const response = durable.findIndex((item) =>
      item.kind === "toolGroup"
        ? item.tools.some(
            (tool) => tool.requestId === optimisticPendingTurn.requestId,
          )
        : item.kind === "assistantMessage"
          ? item.requestId === optimisticPendingTurn.requestId
          : item.kind === "liveAssistant" &&
            session?.latestRequestId === optimisticPendingTurn.requestId,
    );
    const position =
      after === null
        ? 0
        : anchor >= 0
          ? anchor + 1
          : response >= 0
            ? response
            : durable.length;
    return [
      ...durable.slice(0, position),
      {
        kind: "pendingUserTurn",
        itemKey: `optimistic-${optimisticPendingTurn.requestId}`,
        requestId: optimisticPendingTurn.requestId,
        startedGoalId: optimisticPendingTurn.startedGoalId,
        content: optimisticPendingTurn.content,
        selectedSkillIds: optimisticPendingTurn.selectedSkillIds,
        capturedContext: optimisticPendingTurn.capturedContext,
        lifecycleState: optimisticPendingTurn.lifecycleState,
        foldedIntoRequestId: null,
        origin: null,
        createdAt: optimisticPendingTurn.createdAt,
      },
      ...durable.slice(position),
    ];
  }, [
    optimisticPendingTurn,
    selectedSessionId,
    session?.timelineItems,
    session?.latestRequestId,
  ]);

  const timelineItems = useMemo<CompactTimelineItem[]>(() => {
    const visible = sourceTimelineItems.filter(
      (item) => !isRoutineTarget(item),
    );
    return compactTools ? coalesceToolGroups(visible) : visible;
  }, [compactTools, sourceTimelineItems]);

  const latestUserIndex = useMemo(() => {
    for (let index = timelineItems.length - 1; index >= 0; index--) {
      if (
        ["userMessage", "pendingUserTurn"].includes(timelineItems[index]!.kind)
      )
        return index;
    }
    return -1;
  }, [timelineItems]);
  const pinUser =
    !isTerminalTurnState(session?.turnState) && latestUserIndex >= 0;
  const stickyUserItemKey = pinUser
    ? timelineKey(timelineItems[latestUserIndex]!)
    : null;

  const baseVisibleCount =
    transcriptWindow.sessionId === selectedSessionId
      ? transcriptWindow.visibleCount
      : TRANSCRIPT_PAGE_SIZE;
  const visibleCount =
    !autoFollowTranscript && transcriptWindow.sessionId === selectedSessionId
      ? baseVisibleCount +
        Math.max(0, timelineItems.length - transcriptWindow.timelineLength)
      : baseVisibleCount;
  const firstVisibleIndex = Math.min(
    Math.max(0, timelineItems.length - visibleCount),
    pinUser ? latestUserIndex : timelineItems.length,
  );
  const visibleTimelineItems = useMemo(
    () => timelineItems.slice(firstVisibleIndex),
    [firstVisibleIndex, timelineItems],
  );
  const windowed =
    !!transcriptPanel && visibleTimelineItems.length > LIST_WINDOW_THRESHOLD;
  const hasLocalOlderItems = firstVisibleIndex > 0;
  const hasOlderItems =
    hasLocalOlderItems ||
    Boolean(session?.timelinePage?.hasOlder && onLoadOlder);
  const transcriptChange = timelineItems;
  const tipChange = sourceTimelineItems.at(-1);
  const observedTip = useRef(tipChange);
  useLayoutEffect(() => {
    if (autoFollowTranscript) setNewContentBelow(false);
    else if (observedTip.current !== tipChange) setNewContentBelow(true);
    observedTip.current = tipChange;
    if (transcriptPanel)
      setAwayFromBottom(
        transcriptPanel.scrollHeight -
          transcriptPanel.scrollTop -
          transcriptPanel.clientHeight >=
          64,
      );
  }, [tipChange, autoFollowTranscript, transcriptPanel, transcriptChange]);

  const lastItem = lastActivity(timelineItems);
  const localSendId =
    optimisticPendingTurn?.sessionId === selectedSessionId
      ? optimisticPendingTurn.requestId
      : localSendRequestId;
  /* read when the session or panel changes, not each time the timeline grows */
  const timelineLength = useRef(timelineItems.length);
  timelineLength.current = timelineItems.length;
  useLayoutEffect(() => {
    setTranscriptWindow({
      sessionId: selectedSessionId,
      timelineLength: timelineLength.current,
      visibleCount: TRANSCRIPT_PAGE_SIZE,
    });
    prependScrollHeightRef.current = null;
    pageGeneration.current += 1;
    pageFlight.current = false;
    setLoadingOlder(false);
    lastScrollTop.current = 0;
    setAutoFollowTranscript(true);
    const panel = transcriptPanel;
    if (panel) scrollPanelToTip(panel);
  }, [selectedSessionId, transcriptPanel]);

  useLayoutEffect(() => {
    if (!localSendId) {
      return;
    }
    setAutoFollowTranscript(true);
    const panel = transcriptPanel;
    if (panel) scrollPanelToTip(panel);
  }, [localSendId, transcriptPanel]);

  useLayoutEffect(() => {
    if (!transcriptPanel || typeof ResizeObserver !== "function") return;
    const observer = new ResizeObserver(() => {
      if (autoFollowTranscript) scrollPanelToTip(transcriptPanel);
      setAwayFromBottom(
        transcriptPanel.scrollHeight -
          transcriptPanel.scrollTop -
          transcriptPanel.clientHeight >=
          64,
      );
    });
    observer.observe(transcriptPanel);
    const content = transcriptPanel.querySelector(".message-list");
    if (content) observer.observe(content);
    return () => observer.disconnect();
  }, [transcriptPanel, autoFollowTranscript]);

  useLayoutEffect(() => {
    if (!autoFollowTranscript) {
      return;
    }

    setTranscriptWindow((current) =>
      current.sessionId === selectedSessionId &&
      current.timelineLength === timelineItems.length
        ? current
        : {
            sessionId: selectedSessionId,
            timelineLength: timelineItems.length,
            visibleCount:
              current.sessionId === selectedSessionId
                ? current.visibleCount
                : TRANSCRIPT_PAGE_SIZE,
          },
    );
    const panel = transcriptPanel;
    if (panel) scrollPanelToTip(panel);
  }, [
    autoFollowTranscript,
    transcriptPanel,
    selectedSessionId,
    transcriptChange,
    timelineItems.length,
    session?.turnState,
    activity,
  ]);

  useLayoutEffect(() => {
    const previousScrollHeight = prependScrollHeightRef.current;
    const panel = transcriptPanel;
    if (previousScrollHeight == null || !panel || pageFlight.current) return;

    prependScrollHeightRef.current = null;
    if (!windowed) panel.scrollTop += panel.scrollHeight - previousScrollHeight;
    lastScrollTop.current = panel.scrollTop;
  }, [
    firstVisibleIndex,
    loadingOlder,
    timelineItems.length,
    session?.timelinePage?.oldestItemKey,
    transcriptPanel,
    windowed,
  ]);

  function abandonHistoryPress() {
    if (resumeAfterHistoryPress.current) setAutoFollowTranscript(true);
    resumeAfterHistoryPress.current = false;
  }

  async function loadOlderItems() {
    const panel = transcriptPanel;
    if (
      !panel ||
      !hasOlderItems ||
      pageFlight.current ||
      prependScrollHeightRef.current != null
    ) {
      return;
    }

    const generation = pageGeneration.current;
    prependScrollHeightRef.current = panel.scrollHeight;
    setAutoFollowTranscript(false);
    setTranscriptWindow((current) => ({
      sessionId: selectedSessionId,
      timelineLength: timelineItems.length,
      visibleCount:
        Math.max(
          current.sessionId === selectedSessionId
            ? current.visibleCount +
                Math.max(0, timelineItems.length - current.timelineLength)
            : TRANSCRIPT_PAGE_SIZE,
          timelineItems.length - firstVisibleIndex,
        ) + (hasLocalOlderItems ? TRANSCRIPT_PAGE_SIZE : 0),
    }));
    if (!hasLocalOlderItems && onLoadOlder) {
      pageFlight.current = true;
      setLoadingOlder(true);
      try {
        const loaded = await onLoadOlder();
        if (generation === pageGeneration.current && !loaded)
          prependScrollHeightRef.current = null;
      } catch {
        if (generation === pageGeneration.current)
          prependScrollHeightRef.current = null;
      } finally {
        if (generation === pageGeneration.current) {
          pageFlight.current = false;
          setLoadingOlder(false);
        }
      }
    }
  }

  async function handleRetry(requestId: string) {
    if (!onRetryMessage || retryingRequestId) return;
    setAutoFollowTranscript(true);
    setRetryingRequestId(requestId);
    try {
      await onRetryMessage(requestId);
    } finally {
      setRetryingRequestId(null);
    }
  }

  const requestOutcome = session?.latestRequestOutcome;
  const responseError = requestOutcome?.failureReason?.trim() ?? "";
  const responseWasCancelled = Boolean(requestOutcome?.cancelCause);
  const showResponseError = Boolean(responseError) && !responseWasCancelled;
  const retryRequestId = session?.latestRequestId ?? null;
  const retryEligible = session?.retryEligibility?.eligible ?? false;

  function handleTranscriptScroll() {
    const panel = transcriptPanel;
    if (!panel) {
      return;
    }

    resumeAfterHistoryPress.current = false;
    const upward = panel.scrollTop < lastScrollTop.current;
    lastScrollTop.current = panel.scrollTop;
    const remaining = panel.scrollHeight - panel.scrollTop - panel.clientHeight;
    const atTip = remaining < 64;
    setAutoFollowTranscript(atTip);
    setAwayFromBottom(!atTip);
    setTranscriptWindow((current) => {
      const currentVisibleCount =
        current.sessionId === selectedSessionId
          ? current.visibleCount +
            Math.max(0, timelineItems.length - current.timelineLength)
          : TRANSCRIPT_PAGE_SIZE;
      const nextVisibleCount = atTip
        ? Math.min(currentVisibleCount, TRANSCRIPT_RETAINED_ITEMS)
        : Math.max(
            currentVisibleCount,
            timelineItems.length - firstVisibleIndex,
          );
      if (
        current.sessionId === selectedSessionId &&
        current.timelineLength === timelineItems.length &&
        current.visibleCount === nextVisibleCount
      ) {
        return current;
      }
      return {
        sessionId: selectedSessionId,
        timelineLength: timelineItems.length,
        visibleCount: nextVisibleCount,
      };
    });
    if (upward && panel.scrollTop <= 160) void loadOlderItems();
  }

  const turnActive = Boolean(
    session?.turnState && !isTerminalTurnState(session.turnState),
  );
  const assistantSilent =
    !lastItem ||
    lastItem.kind === "userMessage" ||
    lastItem.kind === "pendingUserTurn" ||
    (lastItem.kind === "toolGroup" &&
      !lastItem.tools.some((t) => t.statusKind === "running")) ||
    (lastItem.kind === "liveAssistant" &&
      !(lastItem.content?.trim() || readableReasoning(lastItem.reasoning)));
  const showThinking = turnActive && assistantSilent && !showResponseError;

  return (
    <section
      className="panel transcript-panel"
      data-scroll-owner="transcript"
      data-testid="transcript-panel"
      aria-label="Conversation"
      tabIndex={0}
      onScroll={handleTranscriptScroll}
      onWheel={(event) => {
        if (event.deltaY < 0 && event.currentTarget.scrollTop <= 160)
          void loadOlderItems();
      }}
      onTouchStart={(event) => {
        touchY.current = event.touches[0]?.clientY;
      }}
      onTouchMove={(event) => {
        const nextY = event.touches[0]?.clientY;
        if (
          touchY.current !== undefined &&
          nextY !== undefined &&
          nextY > touchY.current &&
          event.currentTarget.scrollTop <= 160
        )
          void loadOlderItems();
        touchY.current = nextY;
      }}
      onKeyDown={(event) => {
        if (
          ["ArrowUp", "PageUp", "Home"].includes(event.key) &&
          event.currentTarget.scrollTop <= 160
        )
          void loadOlderItems();
      }}
      ref={setTranscriptPanel}
    >
      {selectedSessionId && (session || timelineItems.length > 0) ? (
        <div className="message-list">
          {showGoal && shownGoal ? (
            <article className="message-card" data-testid="durable-goal-card">
              <div className="message-role">
                Goal · {shownGoal.status?.replaceAll("_", " ") || "unknown"}
              </div>
              <div className="message-content">
                {shownGoal.objective || "No objective"}
              </div>
              <div className="muted">
                {shownGoal.tokensUsed}
                {shownGoal.tokenBudget != null
                  ? ` / ${shownGoal.tokenBudget}`
                  : ""}{" "}
                charged tokens · {goalTime(shownGoal.activeTimeSeconds)} active
              </div>
            </article>
          ) : null}
          {hasOlderItems ? (
            <div
              className="transcript-history-control"
              data-testid="transcript-older-status"
            >
              <button
                className="transcript-load-older"
                type="button"
                aria-label="Load older messages"
                disabled={loadingOlder}
                onPointerDown={(event) => {
                  if (event.button !== 0) return;
                  resumeAfterHistoryPress.current = autoFollowTranscript;
                  setAutoFollowTranscript(false);
                }}
                onPointerCancel={abandonHistoryPress}
                onPointerLeave={abandonHistoryPress}
                onBlur={abandonHistoryPress}
                onClick={() => {
                  resumeAfterHistoryPress.current = false;
                  void loadOlderItems();
                }}
              >
                {loadingOlder ? "Loading history…" : "Load older messages"}
              </button>
              <span
                className="transcript-history-announcement"
                role="status"
                aria-live="polite"
              >
                {loadingOlder ? "Loading older messages" : ""}
              </span>
            </div>
          ) : null}
          <MessageList
            renderAfterItem={renderAfterItem}
            onEditUserMessage={onEditUserMessage}
            compactTools={compactTools}
            timelineItems={visibleTimelineItems}
            timelineIdentity={selectedSessionId}
            stickyUserItemKey={stickyUserItemKey}
            scrollElement={transcriptPanel}
            requestCancelCause={requestOutcome?.cancelCause}
          />
          {activity === undefined && showThinking ? (
            <div className="turn-block">
              <article
                className="message-card thinking-card"
                data-testid="assistant-thinking"
                role="status"
                aria-label="Assistant is working"
              >
                <div className="message-role">assistant</div>
                <div className="assistant-activity">
                  <div className="thinking-dots" aria-hidden="true">
                    <span />
                    <span />
                    <span />
                  </div>
                  <div className="assistant-activity-copy">
                    <strong>
                      {session?.turnState === "waitingForClaim"
                        ? "Waiting for the node"
                        : "Assistant is working"}
                    </strong>
                    <span>
                      {session?.turnState === "waitingForClaim"
                        ? "Your message is queued and ready to be claimed."
                        : "Progress will appear here as it arrives."}
                    </span>
                  </div>
                </div>
              </article>
            </div>
          ) : null}
          {showResponseError ? (
            <div className="turn-block">
              <article
                className="message-card response-error-card"
                data-testid="response-error-card"
                role="alert"
              >
                <div className="message-role">assistant error</div>
                <div className="message-content">{RESPONSE_ERROR_SUMMARY}</div>
                <details className="response-error-details">
                  <summary>Error details</summary>
                  <pre className="response-error-content">{responseError}</pre>
                </details>
                {onRetryMessage && retryRequestId && retryEligible ? (
                  <div>
                    <button
                      className="ghost-button"
                      data-testid="retry-turn"
                      type="button"
                      disabled={
                        retryingRequestId === retryRequestId ||
                        Boolean(retryUnavailableHint)
                      }
                      title={retryUnavailableHint ?? undefined}
                      onClick={() => void handleRetry(retryRequestId)}
                    >
                      {retryingRequestId === retryRequestId
                        ? "Retrying…"
                        : "Retry"}
                    </button>
                  </div>
                ) : null}
              </article>
            </div>
          ) : null}
          {activity}
          <div className="transcript-end-anchor" />
        </div>
      ) : selectedSessionId ? (
        <div
          className="transcript-loading"
          data-testid="transcript-loading"
          role="status"
          aria-label="Loading conversation"
        >
          <div className="skeleton-row" />
          <div className="skeleton-row" />
          <div className="skeleton-row" />
        </div>
      ) : (
        <div className="empty-transcript compact-empty">
          <p className="eyebrow">Start Here</p>
          <h3>Send the first message</h3>
          <p className="muted">
            The first message creates the conversation automatically.
          </p>
        </div>
      )}
      {!autoFollowTranscript && awayFromBottom ? (
        <div className="transcript-jump">
          <button
            type="button"
            className="transcript-jump-button"
            aria-label="Scroll to bottom"
            title={
              newContentBelow
                ? "New activity below. Scroll to bottom"
                : "Scroll to bottom"
            }
            onClick={() => {
              setAutoFollowTranscript(true);
              setNewContentBelow(false);
              if (transcriptPanel) {
                transcriptPanel.focus({ preventScroll: true });
                scrollPanelToTip(transcriptPanel);
              }
            }}
          >
            <svg
              width="16"
              height="16"
              viewBox="0 0 16 16"
              fill="none"
              aria-hidden="true"
            >
              {newContentBelow ? (
                <g fill="currentColor">
                  <circle cx="3" cy="8" r="1" />
                  <circle cx="8" cy="8" r="1" />
                  <circle cx="13" cy="8" r="1" />
                </g>
              ) : (
                <path
                  d="M8 2.5v11m-4-4 4 4 4-4"
                  stroke="currentColor"
                  strokeWidth="1.5"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              )}
            </svg>
          </button>
        </div>
      ) : null}
    </section>
  );
}

function goalTime(value: string) {
  const seconds = Number(value);
  if (!Number.isSafeInteger(seconds) || seconds < 0) return "Unknown time";
  if (seconds < 60) return seconds + "s";
  const minutes = Math.floor(seconds / 60);
  return [
    minutes >= 60 && Math.floor(minutes / 60) + "h",
    minutes % 60 && (minutes % 60) + "m",
    seconds % 60 && (seconds % 60) + "s",
  ]
    .filter(Boolean)
    .join(" ");
}

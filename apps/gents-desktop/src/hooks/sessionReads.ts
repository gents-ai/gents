import type {
  DesktopApiAdapter,
  DesktopClientSnapshot,
  DesktopSessionSnapshot,
  HeldSessionGoal,
  RenderedTimelineItem,
  SessionOutlineMessage,
  SessionRowsView,
  SessionRowsWindow,
} from "@source-inc/gents-desktop-client";
import {
  BridgeInvokeError,
  isTerminalTurnState,
  applySessionLiveDelta,
  sessionLiveDeltaRequest,
} from "@source-inc/gents-desktop-client";
import { refreshSoon, staleTip } from "./turnControl";
import { sessionKeyOf, shareUnchanged } from "./fleetStore";
import { acceptsAsyncResult } from "./observationOrdering";
import { createContextDetailsCache } from "./sessionContextDetails";
import { isMobileTauriShell } from "@/lib/shellPlatform";
import { timingConfig } from "./timing";
import { mobilePreviewQueue } from "./mobilePreviewQueue";
import {
  mergeSessionTipSnapshot,
  sessionGoalReadOf,
} from "@source-inc/gents-desktop-client";
import { selectionMatches, type SessionLoadState } from "@/lib/loadingStatus";
import type { SelectionStore } from "./selectionStore";
import {
  IDLE_LOAD,
  dropSessionPreview,
  heldFor,
  readSession,
  writeSession,
  writeSessionGoalRead,
  writeSessionLoad,
  writeSessionPreview,
  writeSessionRead,
  writeSessionRecent,
  type SessionStore,
} from "./sessionStore";

export const SESSION_TIMELINE_PAGE_SIZE = 40;
const MOBILE_PREVIEW_SIZE = 8;
const MOBILE_TIP_SIZE = 16;
export const RECENT_READS = 8;
/* the bridge's largest rows page */
const TRANSCRIPT_READ_SIZE = 80;
/** how long a session's reads must find nothing new before they slow down */
const QUIET_AFTER_MS = 60_000;
/** the least wait between full reads of a session that has gone quiet */
const QUIET_READ_GAP_MS = 8_000;
/** The re-reads a waiting phase is given, backing off. A selected request
    that has not reached its owner, or a message still in delivery, may see
    no store notice at all: the runtime holds no replica here. Once these are
    spent the status offers its action instead (Lean
    `ClientSessionLoad.rereadBudget`). A re-read runs only while an observer
    follows the reads: it is requested on that observer's drain loop. */
const WAITING_REREAD_MS = [1_000, 2_000, 4_000, 8_000, 15_000] as const;

/** the delay before the next re-read of a waiting phase that has used
    `used` re-reads, or null once they are spent */
export function waitingRereadDelay(used: number): number | null {
  return WAITING_REREAD_MS[used] ?? null;
}

const keepStoreRevision = (
  held: DesktopSessionSnapshot,
  merged: DesktopSessionSnapshot,
): DesktopSessionSnapshot =>
  held.projectionRevision &&
  merged.projectionRevision &&
  held.projectionRevision.provenanceVersion ===
    merged.projectionRevision.provenanceVersion
    ? { ...merged, projectionRevision: held.projectionRevision }
    : merged;

// Provenance changes with tools and completion. Compare store versions
// inside a loaded selection, never across a new client or an explicit reload.
function orderedTip(held: DesktopSessionSnapshot, next: DesktopSessionSnapshot) {
  const a = held.projectionRevision;
  const b = next.projectionRevision;
  if (!a || !b) return next;
  const comparable =
    held.sessionId === next.sessionId &&
    !!held.nodeDid &&
    held.nodeDid === next.nodeDid;
  const older = a.storeVersion > b.storeVersion;
  const terminal =
    !!held.latestRequestId &&
    held.latestRequestId === next.latestRequestId &&
    held.latestRequestDocId === next.latestRequestDocId &&
    !isTerminalTurnState(held.turnState) &&
    isTerminalTurnState(next.turnState);
  if (staleTip(comparable, older, terminal)) return held;
  if (!comparable || !older) return next;
  // A delayed terminal fact can settle the same owner. It cannot replace a
  // newer transcript, tool list or queue with the older snapshot's rows.
  return {
    ...held,
    turnState: next.turnState,
    latestRequestOutcome: next.latestRequestOutcome,
    retryEligibility: next.retryEligibility,
    inferenceActivity: null,
    liveCursor: null,
    timelineItems: held.timelineItems.filter((item) => item.kind !== "liveAssistant"),
  };
}

type ReadScope = {
  nodeDid: string | null;
  sessionId: string;
  listedKey?: string;
};

type RecentRead = {
  scope: ReadScope;
  session: DesktopSessionSnapshot;
  goal: HeldSessionGoal | null;
};

const recentKey = (nodeDid: string, sessionId: string) =>
  JSON.stringify([nodeDid, sessionId]);

type SessionReadParams = {
  api: DesktopApiAdapter;
  store: SelectionStore;
  sessionStore: SessionStore;
  trackedRequestId: () => string | null;
  setError: (error: string | null) => void;
};

export function createSessionReads({
  api,
  store,
  sessionStore,
  trackedRequestId,
  setError,
}: SessionReadParams) {
  const loadSessionContextDetails = createContextDetailsCache(
    (request) => api.fetchSessionContextDetails?.(request) ?? Promise.resolve(null),
  );
  const schedulePreview = mobilePreviewQueue();
  let refreshSeq = 0;
  let liveSeq = 0;
  let runEpoch = 0;
  let compareRevisions = false;
  let readAt = 0;
  let readCost = 0;
  let changedAt = 0;

  let lastOutcome: { sessionId: string; outcome: unknown } | null = null;
  /* the scheduled re-read of a waiting phase, and the re-reads its streak has
     used; any read the timer did not start begins a new streak */
  let waitingTimer: ReturnType<typeof setTimeout> | undefined;
  let waitingRereads = 0;
  /* the observer's request for a re-read, while one follows these reads */
  let requestReread: (() => void) | null = null;
  const cancelWaitingReread = () => {
    clearTimeout(waitingTimer);
    waitingTimer = undefined;
  };
  const noteRead = (
    sessionId: string,
    outcome: string | DesktopSessionSnapshot,
    started: number,
  ) => {
    readAt = performance.now();
    readCost = readAt - started;
    if (lastOutcome?.sessionId !== sessionId || lastOutcome.outcome !== outcome)
      changedAt = readAt;
    lastOutcome = { sessionId, outcome };
  };
  const quiet = () => readAt - changedAt >= QUIET_AFTER_MS;
  /* A full read of a long session can take over a second, and nothing tells
     the app which session a store change touched. So an update reads the
     session in full once the gap since the last full read is at least as
     long as that read took, and longer once reads have found the session
     unchanged for a minute. */
  const sessionReadGapMs = () => {
    const base = timingConfig().sessionReadGapMs;
    if (base === null) return null;
    return Math.max(readCost, quiet() ? QUIET_READ_GAP_MS : base);
  };
  const recent = new Map<string, RecentRead>();
  let observed: DesktopClientSnapshot["client"] = null;
  let clientDid: string | null = null;
  let active: ReadScope | null = null;

  /* A summary can leave the list without the session leaving the selection.
     Keep the last observed key (including a null requester) across that gap. */
  const withdrawn = (scope: ReadScope, client: DesktopClientSnapshot["client"]) => {
    if (!client) return false;
    if (clientDid && client.clientDid && clientDid !== client.clientDid) return true;
    if (!scope.nodeDid) return false;
    const node = client.deployments.find((node) => node.nodeDid === scope.nodeDid);
    const before = observed?.deployments.find((node) => node.nodeDid === scope.nodeDid);
    if (!node) return !!before;
    if (
      node.runtimeConnection === "refused" ||
      (before?.operatorAccess && node.operatorAccess === false)
    )
      return true;
    const summary = node.sessions?.find(
      (session) => session.sessionId === scope.sessionId,
    );
    if (!summary) return false;
    const key = sessionKeyOf(summary);
    scope.listedKey ??= key;
    return (
      !!summary.unreadableReason ||
      summary.nodeDid !== scope.nodeDid ||
      scope.listedKey !== key
    );
  };

  const track = (nodeDid: string | null, sessionId: string) => {
    if (active?.nodeDid === nodeDid && active.sessionId === sessionId) return true;
    const scope = (nodeDid && recent.get(recentKey(nodeDid, sessionId))?.scope) || {
      nodeDid,
      sessionId,
    };
    if (withdrawn(scope, observed)) return false;
    active = scope;
    return true;
  };
  const remember = (nodeDid: string | null, sessionId: string) => {
    const { session, goal } = sessionStore.getState();
    const node = nodeDid ?? session?.nodeDid;
    if (!node || !heldFor(session, sessionId, node)) return;
    if (active?.nodeDid !== node || active.sessionId !== sessionId) return;
    const key = recentKey(node, sessionId);
    recent.delete(key);
    recent.set(key, { scope: active, session: session!, goal });
    for (const oldest of recent.keys()) {
      if (recent.size <= RECENT_READS) break;
      recent.delete(oldest);
    }
  };
  const forget = (nodeDid: string | null, sessionId: string) => {
    for (const [key, entry] of recent)
      if (
        entry.session.sessionId === sessionId &&
        (!nodeDid || entry.scope.nodeDid === nodeDid)
      )
        recent.delete(key);
  };
  const setSession = (next: Parameters<typeof writeSession>[1]) =>
    writeSession(sessionStore, next);
  const clearUnconfirmed = () => {
    if (sessionStore.getState().load.phase === "cached") setSession(null);
  };
  const setSessionLoad = (load: SessionLoadState) =>
    writeSessionLoad(sessionStore, load);

  function refreshSession(
    nextSessionId: string | null,
    nodeDidOverride?: string | null,
  ): Promise<DesktopSessionSnapshot | null> {
    return readSelectedSession(nextSessionId, nodeDidOverride, false);
  }

  /* A waiting outcome schedules the next re-read while its streak has budget
     and an observer follows; the load's `reread` says whether one follows. */
  function scheduleWaitingReread() {
    const delay = waitingRereadDelay(waitingRereads);
    if (delay === null || !requestReread) return false;
    waitingRereads += 1;
    const captured = refreshSeq;
    waitingTimer = setTimeout(() => {
      waitingTimer = undefined;
      /* a newer read owns what follows */
      if (captured === refreshSeq) requestReread?.();
    }, delay);
    return true;
  }

  /* The latest read's selection moved and no read of the new selection has
     started, which happens only while no observer runs: the load it held has
     no read behind it any more. */
  const settleMovedRead = () => {
    const load = sessionStore.getState().load;
    if (load.reread) setSessionLoad({ ...load, reread: false });
  };

  /* the selection the target names: the same session, and its node unless
     either side names none (Lean `ClientSessionLoad.matchesSelection`) */
  const selects = (sessionId: string, nodeDid: string | null) => {
    const selected = store.getState();
    return selectionMatches(selected.sessionId, selected.nodeDid, {
      sessionId,
      nodeDid,
    });
  };

  function retireReads() {
    cancelWaitingReread();
    runEpoch += 1;
    compareRevisions = false;
    refreshSeq += 1;
    liveSeq += 1;
  }

  function withdraw(
    sessionId: string,
    nodeDid: string | null,
    error = "Session access changed. Read the session again.",
  ) {
    forget(nodeDid, sessionId);
    active = null;
    retireReads();
    lastOutcome = null;
    if (!selects(sessionId, nodeDid)) return;
    sessionStore.history.clear();
    setSession(null);
    writeSessionGoalRead(sessionStore, { kind: "refused" });
    setSessionLoad({
      phase: "failed",
      sessionId,
      nodeDid,
      found: null,
      error,
      reread: false,
    });
  }

  /* The newest rows of a session not on screen come back long before the
     whole session. They are drawn only while they are still the latest
     read's, of the selection, its read has not settled and the session is
     not shown; any other answer, failed or refused included, changes
     nothing (Lean `ClientSessionLoad.landPreview`). */
  async function readPreview(sessionId: string, nodeDid: string, read: number) {
    const scope = active;
    let rows: SessionRowsView | null;
    try {
      rows = await api.fetchSessionRows({
        sessionId,
        nodeDid,
        window: { kind: "tip" },
        limit: isMobileTauriShell() ? MOBILE_PREVIEW_SIZE : SESSION_TIMELINE_PAGE_SIZE,
      });
    } catch {
      return;
    }
    const { load } = sessionStore.getState();
    if (
      rows?.rows.length &&
      heldFor(rows, sessionId, nodeDid) &&
      !rows.unreadable &&
      refreshSeq === read &&
      scope === active &&
      selects(sessionId, nodeDid) &&
      load.phase === "loading" &&
      load.sessionId === sessionId &&
      load.nodeDid === nodeDid &&
      !heldFor(readSession(sessionStore), sessionId, nodeDid)
    )
      writeSessionPreview(sessionStore, rows);
  }

  async function readSelectedSession(
    nextSessionId: string | null,
    nodeDidOverride: string | null | undefined,
    reread: boolean,
  ): Promise<DesktopSessionSnapshot | null> {
    const nodeDid =
      nodeDidOverride === undefined ? store.getState().nodeDid : nodeDidOverride;
    /* a read takes over the selection's load, so only the selection is read
       (Lean `ClientSessionLoad.launch`); a moved selection reads itself */
    if (nextSessionId && !selects(nextSessionId, nodeDid)) return null;
    const currentRefresh = refreshSeq + 1;
    refreshSeq = currentRefresh;
    cancelWaitingReread();
    if (!reread) waitingRereads = 0;
    if (!nextSessionId) {
      active = null;
      setSession(null);
      setSessionLoad(IDLE_LOAD);
      return null;
    }
    const targetNode =
      nodeDid ??
      store.getState().nodeDid ??
      heldFor(readSession(sessionStore), nextSessionId, null)?.nodeDid ??
      null;
    if (!track(targetNode, nextSessionId)) {
      withdraw(nextSessionId, targetNode);
      return null;
    }
    const scope = active;
    const previous = sessionStore.getState().load;
    const sameSelection =
      previous.sessionId === nextSessionId && previous.nodeDid === nodeDid;
    const waiting = previous.phase === "pending";
    const heldAtStart = readSession(sessionStore);

    const shown = heldFor(heldAtStart, nextSessionId, nodeDid) !== null;
    const refreshes = sameSelection && previous.phase === "loaded" && shown;
    if (!refreshes) {
      const phase =
        sameSelection &&
        (waiting || previous.phase === "cached" || previous.phase === "preview")
          ? previous.phase
          : "loading";
      setSessionLoad({
        phase,
        sessionId: nextSessionId,
        nodeDid,
        /* looking again doesn't bring a missing session back until it's found */
        found: sameSelection && previous.found === false ? false : null,
        error: sameSelection ? previous.error : null,
        reread: true,
      });
      /* only an observer drops drawn rows when the selection moves */
      if (phase === "loading" && !shown && nodeDid && requestReread) {
        if (isMobileTauriShell()) {
          schedulePreview(async () => {
            if (
              currentRefresh === refreshSeq &&
              selects(nextSessionId, nodeDid) &&
              sessionStore.getState().load.phase === "loading"
            )
              await readPreview(nextSessionId, nodeDid, currentRefresh);
          });
        } else void readPreview(nextSessionId, nodeDid, currentRefresh);
      }
    }
    const started = performance.now();
    try {
      const next = await api.fetchSessionSnapshot(
        nextSessionId,
        targetNode,
        trackedRequestId(),
        { limit: isMobileTauriShell() ? MOBILE_TIP_SIZE : SESSION_TIMELINE_PAGE_SIZE },
      );
      /* a newer read owns the load, or the moved selection has its own read
         queued (Lean `ClientSessionLoad.moved_read_leaves_read_queued`) */
      if (!acceptsAsyncResult(refreshSeq, currentRefresh) || scope !== active)
        return null;
      if (!selects(nextSessionId, nodeDid)) {
        settleMovedRead();
        return null;
      }
      /* A reply for another session cannot be shown, and asking again asks
         the same question, so it fails visibly. */
      if (
        next &&
        (!heldFor(next, nextSessionId, targetNode) ||
          !selects(next.sessionId, next.nodeDid))
      ) {
        noteRead(nextSessionId, "mismatch", started);
        clearUnconfirmed();
        setSessionLoad({
          phase: "failed",
          sessionId: nextSessionId,
          nodeDid,
          found: null,
          error: "The runtime's answer did not match the selected session.",
          reread: false,
        });
        return null;
      }
      if (next?.nodeDid && !track(next.nodeDid, nextSessionId)) {
        withdraw(nextSessionId, next.nodeDid);
        return null;
      }
      waitingRereads = 0;
      const held = heldFor(
        readSession(sessionStore),
        nextSessionId,
        next?.nodeDid ?? targetNode,
      );
      let outcome: string | DesktopSessionSnapshot = "missing";
      if (!next) {
        setSession(null);
        forget(nodeDid, nextSessionId);
      } else {
        const tip =
          held && ((compareRevisions && refreshes) || held !== heldAtStart)
            ? orderedTip(held, next)
            : next;
        const merged = tip === next ? mergeSessionTipSnapshot(held, next) : tip;

        // Skip a render on unrelated store churn. A changed tip must
        // carry its own revision so a delayed refresh cannot erase a tool.
        const shared = held
          ? shareUnchanged(held, keepStoreRevision(held, merged))
          : merged;
        const kept =
          held && shared !== held
            ? { ...shared, projectionRevision: merged.projectionRevision }
            : shared;
        if (tip === next) writeSessionRead(sessionStore, kept, sessionGoalReadOf(next));
        else setSession(kept);
        remember(nodeDid, nextSessionId);
        outcome = kept;
      }
      compareRevisions = !!next;
      noteRead(nextSessionId, outcome, started);
      setSessionLoad({
        phase: "loaded",
        sessionId: nextSessionId,
        nodeDid,
        found: next !== null,
        error: null,
        reread: false,
      });
      return readSession(sessionStore);
    } catch (error) {
      const code = error instanceof BridgeInvokeError ? error.code : null;
      const message = error instanceof Error ? error.message : String(error);
      if (code === "permissionDenied") {
        if (refreshSeq === currentRefresh && selects(nextSessionId, nodeDid)) {
          withdraw(nextSessionId, targetNode, message);
          return null;
        }
        forget(targetNode, nextSessionId);
      }
      if (refreshSeq === currentRefresh && !selects(nextSessionId, nodeDid))
        settleMovedRead();
      else if (refreshSeq === currentRefresh) {
        clearUnconfirmed();
        const phase = code === "projectionPending" ? "pending" : "failed";
        noteRead(
          nextSessionId,
          phase === "failed" ? `failed ${message}` : phase,
          started,
        );
        const waiting = phase === "pending";
        setSessionLoad({
          phase,
          sessionId: nextSessionId,
          nodeDid,
          found: code === "notFound" ? false : null,
          error: message,
          reread: waiting && scheduleWaitingReread(),
        });
      }
      return null;
    }
  }

  async function reloadSession(
    nextSessionId: string | null,
  ): Promise<DesktopSessionSnapshot | null> {
    if (!nextSessionId) return null;
    const capturedRun = runEpoch;
    const selected = store.getState();
    const stillCurrent = () =>
      capturedRun === runEpoch &&
      store.getState().nodeDid === selected.nodeDid &&
      store.getState().sessionId === selected.sessionId;
    const projected = readSession(sessionStore);
    const nodeDid =
      projected?.sessionId === nextSessionId
        ? (projected.nodeDid ?? store.getState().nodeDid)
        : store.getState().nodeDid;
    if (!selects(nextSessionId, nodeDid) || !track(nodeDid, nextSessionId)) return null;
    try {
      setError(null);
      await api.reloadSession(nextSessionId, nodeDid);
      if (!stillCurrent()) return null;
      compareRevisions = false;
      return await refreshSession(nextSessionId, nodeDid);
    } catch (error) {
      if (!stillCurrent()) return null;
      if (error instanceof BridgeInvokeError && error.code === "permissionDenied")
        withdraw(nextSessionId, nodeDid, error.message);
      setError(String(error));
      return null;
    }
  }

  /** Reads a store update for the open session and resolves to when it is
      owed a full read: 0 for now, the ms until the gap ends, or null once a
      read started after the update covers it. Inside the gap a live read
      stands in, but it covers only the live text and turn state, so the
      update is still owed the full read when the gap ends. Without a live
      read the full read waits, not back to back and longer once the session
      has gone quiet. It is never dropped: updates are the only thing that
      reads an open session. */
  async function readSessionUpdate(): Promise<number | null> {
    const gap = sessionReadGapMs();
    const since = performance.now() - readAt;
    if (gap !== null && since >= gap) return 0;
    const current = readSession(sessionStore);
    const requestId = trackedRequestId();
    const request =
      current && requestId && api.fetchSessionLiveDelta
        ? sessionLiveDeltaRequest(current, requestId)
        : null;
    if (!current || !requestId || !request || !api.fetchSessionLiveDelta) {
      if (gap === null) return 0;
      return Math.max(0, (quiet() ? gap : readCost) - since);
    }
    const capturedNodeDid = store.getState().nodeDid;
    const nodeDid = current.nodeDid ?? capturedNodeDid;
    if (!selects(current.sessionId, nodeDid) || !track(nodeDid, current.sessionId))
      return null;
    const capturedRefresh = refreshSeq;
    const capturedLive = ++liveSeq;
    const stillCurrent = () =>
      capturedRefresh === refreshSeq &&
      capturedLive === liveSeq &&
      store.getState().nodeDid === capturedNodeDid &&
      store.getState().sessionId === current.sessionId &&
      trackedRequestId() === requestId;
    try {
      const delta = await api.fetchSessionLiveDelta(request);
      if (!stillCurrent()) return null;
      if (!delta) return 0;
      const latest = readSession(sessionStore);
      if (!latest || !heldFor(latest, current.sessionId, nodeDid)) return null;
      const next = applySessionLiveDelta(latest, delta);
      if (!next) return 0;
      setSession(next);
      remember(capturedNodeDid, next.sessionId);
      if (gap === null) return null;
      // Tools are absent from text deltas. Bound the delay on structural
      // changes while leaving the normal token stream coalesced.
      const soon = refreshSoon(
        latest.turnState !== next.turnState,
        delta.revision.storeVersion > (latest.projectionRevision?.storeVersion ?? 0),
        delta.outcome === "delta",
      );
      const due = soon ? Math.min(gap, Math.max(readCost, 250)) : gap;
      return Math.max(0, due - (performance.now() - readAt));
    } catch (error) {
      if (!stillCurrent()) return null;
      if (error instanceof BridgeInvokeError && error.code === "permissionDenied") {
        withdraw(current.sessionId, nodeDid, error.message);
        return null;
      }
      return 0;
    }
  }

  /* a stretch of the open session's rows by message number; a result that
     arrives after the reader moved to another session or node is dropped */
  async function loadSessionRows(
    window: SessionRowsWindow,
    limit = SESSION_TIMELINE_PAGE_SIZE,
  ): Promise<SessionRowsView | null> {
    const capturedRun = runEpoch;
    const current = readSession(sessionStore);
    if (!current) return null;
    const nodeDid = current.nodeDid ?? store.getState().nodeDid;
    if (!selects(current.sessionId, nodeDid) || !track(nodeDid, current.sessionId))
      return null;
    let rows: SessionRowsView | null;
    try {
      rows = await api.fetchSessionRows({
        sessionId: current.sessionId,
        nodeDid,
        window,
        limit,
      });
    } catch (error) {
      if (error instanceof BridgeInvokeError && error.code === "permissionDenied") {
        if (capturedRun === runEpoch && selects(current.sessionId, nodeDid))
          withdraw(current.sessionId, nodeDid, error.message);
        else forget(nodeDid, current.sessionId);
      }
      throw error;
    }
    if (
      capturedRun !== runEpoch ||
      store.getState().sessionId !== current.sessionId ||
      (store.getState().nodeDid ?? nodeDid) !== nodeDid
    )
      return null;
    return heldFor(rows, current.sessionId, nodeDid);
  }

  /* every row of a session, open or not, oldest first */
  async function readTranscript(
    nodeDid: string,
    sessionId: string,
  ): Promise<RenderedTimelineItem[]> {
    const pages: RenderedTimelineItem[][] = [];
    let window: SessionRowsWindow = { kind: "tip" };
    for (;;) {
      const page = await api.fetchSessionRows({
        sessionId,
        nodeDid,
        window,
        limit: TRANSCRIPT_READ_SIZE,
      });
      if (!page) break;
      if (page.unreadable) throw new Error(page.unreadable);
      pages.unshift(page.rows);
      const from = page.coveredFrom;
      if (!page.hasOlder || from === null) break;
      if (window.kind === "before" && from >= window.sequence) break;
      window = { kind: "before", sequence: from };
    }
    const seen = new Set<string>();
    return pages.flat().filter((row) => {
      if (seen.has(row.itemKey)) return false;
      seen.add(row.itemKey);
      return true;
    });
  }

  /* the messages the person sent in a session, open or not; null where the
     node can't list them */
  async function readSentMessages(
    nodeDid: string,
    sessionId: string,
  ): Promise<readonly SessionOutlineMessage[] | null> {
    const outline = await api.fetchSessionOutline?.({ nodeDid, sessionId });
    return outline && !outline.unreadable ? outline.messages : null;
  }

  return {
    loadSessionContextDetails,
    readTranscript,
    readSentMessages,
    /** Requests each waiting phase's re-read through `request` until the
        returned function stops following. */
    followSessionReads(request: () => void) {
      requestReread = request;
      return () => {
        if (requestReread === request) requestReread = null;
      };
    },
    /** The observer stopped: its reads are dropped and no re-read follows, so
        the held load names its next action rather than a read that will not
        come (Lean `ClientSessionLoad.stop_leaves_action`). */
    invalidateSessionReads() {
      retireReads();
      sessionStore.history.clear();
      const load = sessionStore.getState().load;
      if (
        load.phase === "loading" ||
        load.phase === "cached" ||
        load.phase === "preview"
      ) {
        clearUnconfirmed();
        setSessionLoad({
          ...load,
          phase: "failed",
          error:
            load.error ?? "The desktop client stopped before this session was read.",
          reread: false,
        });
      } else if (load.reread) setSessionLoad({ ...load, reread: false });
    },
    /** The selection moved: drawn rows go, and a recent read of the new
        selection is shown while it is read again. */
    selectionMoved() {
      runEpoch += 1;
      liveSeq += 1;
      dropSessionPreview(sessionStore);
      const { sessionId, nodeDid } = store.getState();
      if (!sessionId || !nodeDid) return;
      const entry = recent.get(recentKey(nodeDid, sessionId));
      if (!entry) return;
      cancelWaitingReread();
      if (!heldFor(readSession(sessionStore), sessionId, nodeDid))
        writeSessionRecent(sessionStore, entry.session, entry.goal);
      setSessionLoad({
        phase: "cached",
        sessionId,
        nodeDid,
        found: null,
        error: null,
        reread: true,
      });
    },
    forgetWithdrawnReads(client: DesktopClientSnapshot["client"]) {
      if (!client) return;
      const lostActive = active && withdrawn(active, client);
      let retired = lostActive ? active : null;
      let dropHeld = false;
      for (const [key, { scope }] of recent) {
        const lost = scope === active ? lostActive : withdrawn(scope, client);
        if (!lost) continue;
        recent.delete(key);
        if (selects(scope.sessionId, scope.nodeDid)) retired = scope;
        // A listed selection can leave the previous tip behind it until the
        // new read lands. Evict that tip without retiring the new read.
        else if (heldFor(readSession(sessionStore), scope.sessionId, scope.nodeDid))
          dropHeld = true;
      }
      observed = client;
      if (client.clientDid) clientDid = client.clientDid;
      if (dropHeld) setSession(null);
      if (retired) withdraw(retired.sessionId, retired.nodeDid);
    },
    refreshSession,
    /** a waiting phase's re-read, which continues its streak */
    rereadSession: (sessionId: string | null) =>
      readSelectedSession(sessionId, undefined, true),
    reloadSession,
    readSessionUpdate,
    loadSessionRows,
  };
}

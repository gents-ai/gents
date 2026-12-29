import traceLate from "../../../crates/gents/proofs/tla/generated/traces/MCConversationVisibilityLate.json";
import traceToolBlink from "../../../crates/gents/proofs/tla/generated/traces/MCConversationVisibilityBlink.json";
import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type {
  DesktopApiAdapter,
  DesktopClientSnapshot,
  DesktopSessionSnapshot,
  SessionLiveDeltaView,
  SessionRowsView,
} from "@source-inc/gents-desktop-client";
import { projectSessionLoadingStatus } from "@/lib/loadingStatus";
import { BridgeInvokeError } from "@source-inc/gents-desktop-client";
import { setTimingForTests } from "@/hooks/timing";
import { createSessionReads } from "@/hooks/sessionReads";
import { createSelectionStore } from "@/hooks/selectionStore";
import { createSessionStore, readSession } from "@/hooks/sessionStore";
import { useHeldRows } from "@/ui/lib/useHeldRows";
import { deferred } from "./deferred";

type Deferred<T> = ReturnType<typeof deferred<T>>;

function session(
  keys: string[],
  page: NonNullable<DesktopSessionSnapshot["timelinePage"]>,
): DesktopSessionSnapshot {
  return {
    liveCursor: "cursor",
    sessionId: "session-1",
    nodeDid: "did:key:test",
    agentDid: "agent-1",
    title: "Test",
    previewText: null,
    status: "active",
    goal: null,
    turnState: "running",
    latestRequestId: "request-1",
    retryEligibility: { eligible: false, denialReason: "notFailed" },
    latestRequestOutcome: null,
    pendingTurn: null,
    queuedTurns: [],
    foldedInputs: [],
    context: {
      estimatedDurableTokens: 0,
      estimatedConversationTokens: 0,
      contextWindow: 1,
      compactionThreshold: 0.8,
      compactionThresholdTokens: 1,
      compactionStrategy: "summary",
      durableMessageCount: keys.length,
      providerMessageCount: keys.length,
      totalCompactedMessages: 0,
      sessionCompactionCount: null,
      requestReductionHistoryLoaded: false,
      compactions: [],
      lastRequest: null,
    },
    timelineItems: keys.map((key) => ({
      kind: "userMessage" as const,
      itemKey: key,
      requestId: key,
      ownsTurn: true,
      sequence: Number(key.slice(1)),
      content: key,
      timestamp: null,
      reconstruction: { state: "ready" as const },
    })),
    timelinePage: page,
  };
}

function rowsRead(sessionId: string): SessionRowsView {
  return {
    sessionId,
    nodeDid: "did:key:test",
    rows: [],
    coveredFrom: 0,
    coveredThrough: null,
    hasOlder: false,
    hasNewer: false,
    complete: true,
    unreadable: null,
    queryCount: 1,
  };
}

function readsFor(
  api: DesktopApiAdapter,
  store = createSelectionStore({ nodeDid: "did:key:test", sessionId: "session-1" }),
  setError = vi.fn(),
) {
  const sessionStore = createSessionStore();
  const reads = createSessionReads({
    api,
    store,
    sessionStore,
    trackedRequestId: () => "request-1",
    setError,
  });
  return { ...reads, sessionStore };
}

describe("createSessionReads", () => {
  it("lists the messages sent in a session, or nothing where the node can't", async () => {
    const sent = [{ sequence: 1, text: "Hi", selectedSkillIds: [], timestamp: null }];
    const fetchSessionOutline = vi
      .fn()
      .mockResolvedValueOnce({ unreadable: null, messages: sent })
      .mockResolvedValueOnce({ unreadable: "older format", messages: [] })
      .mockResolvedValueOnce(null);
    const reads = readsFor({ fetchSessionOutline } as unknown as DesktopApiAdapter);
    expect(await reads.readSentMessages("did:key:test", "other")).toBe(sent);
    expect(fetchSessionOutline).toHaveBeenCalledWith({
      nodeDid: "did:key:test",
      sessionId: "other",
    });
    expect(await reads.readSentMessages("did:key:test", "other")).toBeNull();
    expect(await reads.readSentMessages("did:key:test", "other")).toBeNull();
    const older = readsFor({} as unknown as DesktopApiAdapter);
    expect(await older.readSentMessages("did:key:test", "other")).toBeNull();
  });

  it("clears the selected session on an explicit history permission denial", async () => {
    const tip = session(["k1"], {
      totalItems: 1,
      pageItems: 1,
      hasOlder: true,
      hasNewer: false,
      oldestItemKey: "k1",
      newestItemKey: "k1",
    });
    const denied = new BridgeInvokeError({
      code: "permissionDenied",
      message: "Access denied",
      retryable: false,
      endpoint: null,
    });
    const reads = readsFor({
      fetchSessionSnapshot: vi.fn().mockResolvedValue(tip),
      fetchSessionRows: vi.fn().mockRejectedValue(denied),
    } as unknown as DesktopApiAdapter);
    await reads.refreshSession("session-1");
    await expect(reads.loadSessionRows({ kind: "before", sequence: 1 })).rejects.toBe(
      denied,
    );
    expect(readSession(reads.sessionStore)).toBeNull();
    expect(reads.sessionStore.getState().load).toMatchObject({
      phase: "failed",
      sessionId: "session-1",
      error: "Access denied",
    });
  });

  it("shows a failed read's message without its error type", async () => {
    const reads = readsFor({
      fetchSessionSnapshot: vi.fn().mockRejectedValue(
        new BridgeInvokeError({
          code: "permissionDenied",
          message: "Access denied",
          retryable: false,
          endpoint: null,
        }),
      ),
    } as unknown as DesktopApiAdapter);
    await reads.refreshSession("session-1");
    expect(reads.sessionStore.getState().load).toMatchObject({
      phase: "failed",
      sessionId: "session-1",
      error: "Access denied",
    });
  });

  it("owes an update it cannot read yet a full read instead of dropping it", async () => {
    const clock = vi.spyOn(performance, "now").mockReturnValue(0);
    try {
      let readMs = 400;
      const fetchSessionSnapshot = vi.fn(async () => {
        clock.mockReturnValue(clock.mock.results.length + readMs);
        return null;
      });
      const reads = readsFor({ fetchSessionSnapshot } as unknown as DesktopApiAdapter);
      clock.mockReturnValue(0);
      await reads.refreshSession("session-1");
      readMs = 0;
      const readAt = performance.now();
      clock.mockReturnValue(readAt + 100);
      const owed = await reads.readSessionUpdate();
      expect(owed).toBeGreaterThan(0);
      expect(owed).toBeLessThanOrEqual(400);
      clock.mockReturnValue(readAt + 100 + (owed ?? 0));
      expect(await reads.readSessionUpdate()).toBe(0);
    } finally {
      clock.mockRestore();
    }
  });

  it("keeps a hydration failure across routine tip refreshes", async () => {
    const tip = session(["k1"], {
      totalItems: 2,
      pageItems: 1,
      hasOlder: true,
      hasNewer: false,
      oldestItemKey: "k1",
      newestItemKey: "k1",
    });
    let failHydration!: (error: Error) => void;
    const setError = vi.fn();
    const reads = readsFor(
      {
        fetchSessionSnapshot: vi.fn().mockResolvedValue(tip),
        reloadSession: () =>
          new Promise<void>((_, reject) => {
            failHydration = reject;
          }),
      } as unknown as DesktopApiAdapter,
      undefined,
      setError,
    );
    await reads.refreshSession("session-1");
    const hydration = reads.reloadSession("session-1");
    await reads.refreshSession("session-1");
    failHydration(new Error("hydration failed"));
    expect(await hydration).toBeNull();
    expect(setError).toHaveBeenLastCalledWith("Error: hydration failed");
  });

  it("revokes pending rows and hydration reads when observation stops", async () => {
    const tip = session(["k1"], {
      totalItems: 2,
      pageItems: 1,
      hasOlder: true,
      hasNewer: false,
      oldestItemKey: "k1",
      newestItemKey: "k1",
    });
    let finishRows!: (value: SessionRowsView) => void;
    let finishHydration!: () => void;
    const fetchSessionSnapshot = vi.fn().mockResolvedValueOnce(tip);
    const reads = readsFor({
      fetchSessionSnapshot,
      fetchSessionRows: () =>
        new Promise<SessionRowsView>((resolve) => {
          finishRows = resolve;
        }),
      reloadSession: () =>
        new Promise<void>((resolve) => {
          finishHydration = resolve;
        }),
    } as unknown as DesktopApiAdapter);
    await reads.refreshSession("session-1");
    const rows = reads.loadSessionRows({ kind: "before", sequence: 1 });
    reads.invalidateSessionReads();
    finishRows(rowsRead("session-1"));
    expect(await rows).toBeNull();
    const hydration = reads.reloadSession("session-1");
    reads.invalidateSessionReads();
    finishHydration();
    expect(await hydration).toBeNull();
    expect(fetchSessionSnapshot).toHaveBeenCalledTimes(1);
  });

  it("recovers a failed live read through a snapshot without a sticky global error", async () => {
    const tip = session([], {
      totalItems: 0,
      pageItems: 0,
      hasOlder: false,
      hasNewer: false,
      oldestItemKey: null,
      newestItemKey: null,
    });
    tip.projectionRevision = { storeVersion: 1, provenanceVersion: 1 };
    const fetchSessionSnapshot = vi.fn(async () => tip);
    const fetchSessionLiveDelta = vi.fn(async () => {
      throw new Error("operator restarted");
    });
    const setError = vi.fn();
    const reads = readsFor(
      { fetchSessionSnapshot, fetchSessionLiveDelta } as unknown as DesktopApiAdapter,
      createSelectionStore({ nodeDid: "did:key:test", sessionId: "session-1" }),
      setError,
    );
    await reads.refreshSession("session-1");
    expect(await reads.readSessionUpdate()).toBe(0);
    await reads.refreshSession("session-1");
    expect(fetchSessionLiveDelta).toHaveBeenCalledTimes(1);
    expect(fetchSessionSnapshot).toHaveBeenCalledTimes(2);
    expect(reads.sessionStore.getState().load.phase).toBe("loaded");
    expect(setError).not.toHaveBeenCalled();
  });

  it("rejects old live reads after a full refresh and after observation stops", async () => {
    const tip = session([], {
      totalItems: 0,
      pageItems: 0,
      hasOlder: false,
      hasNewer: false,
      oldestItemKey: null,
      newestItemKey: null,
    });
    tip.projectionRevision = { storeVersion: 7, provenanceVersion: 1 };
    tip.timelineItems = [
      { kind: "liveAssistant", itemKey: "live", content: "hello", reasoning: null },
    ];
    let finish!: (value: SessionLiveDeltaView) => void;
    const api = {
      fetchSessionSnapshot: vi.fn(async () => tip),
      fetchSessionLiveDelta: vi.fn(
        () =>
          new Promise<SessionLiveDeltaView>((resolve) => {
            finish = resolve;
          }),
      ),
    } as unknown as DesktopApiAdapter;
    const reads = readsFor(api);
    await reads.refreshSession("session-1");
    const stale: SessionLiveDeltaView = {
      outcome: "delta",
      liveCursor: "cursor",
      requestId: "request-1",
      revision: { storeVersion: 8, provenanceVersion: 1 },
      turnState: "running",
      status: null,
      content: { mode: "replace", value: "old", byteLen: 3, hash: "bd2b9bd6" },
      reasoning: { mode: "unchanged", value: "", byteLen: 0, hash: "811c9dc5" },
    };
    let pending!: Promise<number | null>;
    pending = reads.readSessionUpdate();
    await reads.refreshSession("session-1");
    finish(stale);
    expect(await pending).toBeNull();
    expect(readSession(reads.sessionStore)?.timelineItems[0]).toMatchObject({
      content: "hello",
    });
    pending = reads.readSessionUpdate();
    reads.invalidateSessionReads();
    finish(stale);
    expect(await pending).toBeNull();

    const publish = (runtimeConnection: string) =>
      reads.forgetWithdrawnReads({
        clientDid: "client",
        deployments: [{ nodeDid: tip.nodeDid, runtimeConnection, sessions: [] }],
      } as unknown as DesktopClientSnapshot["client"]);
    publish("connected");
    pending = reads.readSessionUpdate();
    publish("refused");
    publish("connected");
    finish(stale);
    expect(await pending).toBeNull();
    expect(readSession(reads.sessionStore)).toBeNull();
  });

  it("keeps the held session and its load when a re-read finds nothing new", async () => {
    const tip = () => {
      const read = session(["m1", "m2"], {
        totalItems: 2,
        pageItems: 2,
        hasOlder: false,
        hasNewer: false,
        oldestItemKey: "m1",
        newestItemKey: "m2",
      });
      read.projectionRevision = { storeVersion: ++version, provenanceVersion: 1 };
      return read;
    };
    let version = 0;
    let finish!: (value: DesktopSessionSnapshot) => void;
    const fetchSessionSnapshot = vi
      .fn()
      .mockResolvedValueOnce(tip())
      .mockImplementationOnce(
        () =>
          new Promise<DesktopSessionSnapshot>((resolve) => {
            finish = resolve;
          }),
      )
      .mockImplementation(async () => ({ ...tip(), title: "Renamed" }));
    const reads = readsFor({ fetchSessionSnapshot } as unknown as DesktopApiAdapter);
    await reads.refreshSession("session-1");
    const shown = reads.sessionStore.getState();
    expect(shown.load).toMatchObject({ phase: "loaded", found: true, reread: false });
    const commits = vi.fn();
    const unsubscribe = reads.sessionStore.subscribe(commits);
    try {
      const refresh = reads.refreshSession("session-1");
      expect(reads.sessionStore.getState().load).toBe(shown.load);
      expect(
        projectSessionLoadingStatus({
          selectedSessionId: "session-1",
          selectedNodeDid: "did:key:test",
          session: shown.session,
          sessionLoad: reads.sessionStore.getState().load,
          operationalState: null,
        }),
      ).toBeNull();
      /* the store moved on elsewhere; this session did not */
      finish(tip());
      await refresh;
      expect(commits).not.toHaveBeenCalled();
      expect(reads.sessionStore.getState()).toBe(shown);

      await reads.refreshSession("session-1");
      expect(commits).toHaveBeenCalledTimes(1);
      expect(readSession(reads.sessionStore)?.title).toBe("Renamed");
      expect(reads.sessionStore.getState().load).toBe(shown.load);
    } finally {
      unsubscribe();
    }
  });

  it("drops a full read older than a live read that landed while it ran", async () => {
    const clock = vi.spyOn(performance, "now").mockReturnValue(0);
    try {
      const tip = (storeVersion: number) => {
        const read = session([], {
          totalItems: 0,
          pageItems: 0,
          hasOlder: false,
          hasNewer: false,
          oldestItemKey: null,
          newestItemKey: null,
        });
        read.projectionRevision = { storeVersion, provenanceVersion: 1 };
        read.timelineItems = [
          { kind: "liveAssistant", itemKey: "live", content: "hello", reasoning: null },
        ];
        return read;
      };
      let finish!: (value: DesktopSessionSnapshot) => void;
      const api = {
        fetchSessionSnapshot: vi
          .fn()
          .mockResolvedValueOnce(tip(7))
          .mockImplementationOnce(
            () =>
              new Promise<DesktopSessionSnapshot>((resolve) => {
                finish = resolve;
              }),
          ),
        fetchSessionLiveDelta: vi.fn(async (): Promise<SessionLiveDeltaView> => ({
          outcome: "delta",
          liveCursor: "cursor",
          requestId: "request-1",
          revision: { storeVersion: 9, provenanceVersion: 1 },
          turnState: "running",
          status: null,
          content: { mode: "append", value: " world", byteLen: 11, hash: "d58b3fa7" },
          reasoning: { mode: "unchanged", value: "", byteLen: 0, hash: "811c9dc5" },
        })),
      } as unknown as DesktopApiAdapter;
      const reads = readsFor(api);
      await reads.refreshSession("session-1");
      /* the retry action reads beside the drain loop, which reads a delta */
      const full = reads.refreshSession("session-1");
      await reads.readSessionUpdate();
      expect(readSession(reads.sessionStore)?.timelineItems[0]).toMatchObject({
        content: "hello world",
      });
      finish(tip(8));
      await full;
      expect(readSession(reads.sessionStore)?.timelineItems[0]).toMatchObject({
        content: "hello world",
      });
      expect(readSession(reads.sessionStore)?.projectionRevision?.storeVersion).toBe(9);
      expect(reads.sessionStore.getState().load).toMatchObject({
        phase: "loaded",
        found: true,
      });
    } finally {
      clock.mockRestore();
    }
  });

  it.each([traceLate, traceToolBlink])(
    "reconciles a tool change without waiting for a text token in $config",
    async (trace) => {
      const clock = vi.spyOn(performance, "now").mockReturnValue(0);
      try {
        const tip = session([], {
          totalItems: 0,
          pageItems: 0,
          hasOlder: false,
          hasNewer: false,
          oldestItemKey: null,
          newestItemKey: null,
        });
        tip.projectionRevision = { storeVersion: 1, provenanceVersion: 1 };
        tip.timelineItems = [
          { kind: "liveAssistant", itemKey: "live", content: "hello", reasoning: null },
        ];
        const fetchSessionLiveDelta = vi.fn(async () => ({
          outcome: "unchanged",
          liveCursor: "cursor",
          requestId: "request-1",
          revision: { storeVersion: 2, provenanceVersion: 1 },
          turnState: "running",
          status: null,
          content: { mode: "unchanged", value: "", byteLen: 5, hash: "4f9f2cab" },
          reasoning: { mode: "unchanged", value: "", byteLen: 0, hash: "811c9dc5" },
        }));
        const reads = readsFor({
          fetchSessionSnapshot: async () => ({ ...tip }),
          fetchSessionLiveDelta,
        } as unknown as DesktopApiAdapter);
        await reads.refreshSession("session-1");
        for (const step of trace.steps) {
          if (step.action === "ToolUpdate") {
            clock.mockReturnValue(100);
            expect(await reads.readSessionUpdate()).toBe(150);
            expect(fetchSessionLiveDelta).toHaveBeenCalledTimes(1);
          } else if (step.action === "Tip") {
            clock.mockReturnValue(250);
            tip.latestRequestDocId = "active";
            tip.projectionRevision = { storeVersion: 3, provenanceVersion: 2 };
            tip.timelineItems = [
              {
                kind: "toolGroup",
                itemKey: "tools",
                messageSequence: 1,
                tools: [
                  {
                    itemKey: "tool",
                    toolCallDocId: "doc",
                    requestId: "request-1",
                    toolName: "read",
                    statusKind: "running",
                    presentation: {
                      kind: "generic",
                      summary: "Read",
                      input: null,
                      output: null,
                    },
                    reconstruction: { state: "ready" },
                  },
                ],
              },
            ];
            await reads.refreshSession("session-1");
            expect(readSession(reads.sessionStore)?.timelineItems[0]?.kind).toBe(
              "toolGroup",
            );
          } else if (step.action === "DelayedTip") {
            const visible = readSession(reads.sessionStore);
            tip.projectionRevision = { storeVersion: 2, provenanceVersion: 1 };
            tip.timelineItems = [];
            await reads.refreshSession("session-1");
            expect(readSession(reads.sessionStore)).toBe(visible);
            expect(visible?.timelineItems[0]?.kind).toBe("toolGroup");
            tip.latestRequestDocId = "twin";
            tip.turnState = "completed";
            await reads.refreshSession("session-1");
            expect(readSession(reads.sessionStore)).toBe(visible);
            tip.latestRequestDocId = "active";
            await reads.refreshSession("session-1");
            expect(readSession(reads.sessionStore)?.turnState).toBe("completed");
            expect(
              readSession(reads.sessionStore)?.projectionRevision?.storeVersion,
            ).toBe(3);
            expect(readSession(reads.sessionStore)?.timelineItems[0]?.kind).toBe(
              "toolGroup",
            );
            tip.projectionRevision = { storeVersion: 4, provenanceVersion: 3 };
            await reads.refreshSession("session-1");
            expect(readSession(reads.sessionStore)?.turnState).toBe("completed");
          } else throw new Error(step.action);
        }
      } finally {
        clock.mockRestore();
      }
    },
  );

  it("keeps applying live reads when periodic reconciliation is disabled", async () => {
    const clock = vi.spyOn(performance, "now").mockReturnValue(0);
    setTimingForTests({ sessionReadGapMs: null });
    try {
      const tip = session([], {
        totalItems: 0,
        pageItems: 0,
        hasOlder: false,
        hasNewer: false,
        oldestItemKey: null,
        newestItemKey: null,
      });
      tip.projectionRevision = { storeVersion: 1, provenanceVersion: 1 };
      tip.timelineItems = [
        { kind: "liveAssistant", itemKey: "live", content: "hello", reasoning: null },
      ];
      const fetchSessionLiveDelta = vi.fn(async () => ({
        outcome: "unchanged",
        liveCursor: "cursor",
        requestId: "request-1",
        revision: { storeVersion: 2, provenanceVersion: 1 },
        turnState: "running",
        status: null,
        content: { mode: "unchanged", value: "", byteLen: 5, hash: "4f9f2cab" },
        reasoning: { mode: "unchanged", value: "", byteLen: 0, hash: "811c9dc5" },
      }));
      const reads = readsFor({
        fetchSessionSnapshot: async () => ({ ...tip }),
        fetchSessionLiveDelta,
      } as unknown as DesktopApiAdapter);
      await reads.refreshSession("session-1");
      clock.mockReturnValue(60_000);
      expect(await reads.readSessionUpdate()).toBeNull();
      expect(fetchSessionLiveDelta).toHaveBeenCalledTimes(1);
    } finally {
      setTimingForTests(null);
      clock.mockRestore();
    }
  });

  it("drops a rows read that lands after the reader opened another session", async () => {
    let finishRows!: (value: SessionRowsView) => void;
    const store = createSelectionStore({
      nodeDid: "did:key:test",
      sessionId: "session-1",
    });
    const reads = readsFor(
      {
        fetchSessionSnapshot: vi.fn().mockResolvedValue(
          session(["k1"], {
            totalItems: 1,
            pageItems: 1,
            hasOlder: false,
            hasNewer: false,
            oldestItemKey: "k1",
            newestItemKey: "k1",
          }),
        ),
        fetchSessionRows: () =>
          new Promise<SessionRowsView>((resolve) => {
            finishRows = resolve;
          }),
      } as unknown as DesktopApiAdapter,
      store,
    );
    await reads.refreshSession("session-1");
    const rows = reads.loadSessionRows({ kind: "around", sequence: 40 });
    store.setState({ sessionId: "session-2" });
    finishRows(rowsRead("session-1"));
    expect(await rows).toBeNull();
  });

  it("reloads a shown session for a selection that names no node, and shows its answer", async () => {
    const page = {
      totalItems: 1,
      totalItemsExact: true,
      pageItems: 1,
      hasOlder: false,
      hasNewer: false,
      oldestItemKey: "k1",
      newestItemKey: "k1",
    };
    const shown = session(["k1"], page);
    const fetchSessionSnapshot = vi.fn().mockResolvedValue(shown);
    const reload = vi.fn(async () => {});
    const store = createSelectionStore({ nodeDid: null, sessionId: "session-1" });
    const reads = readsFor(
      { fetchSessionSnapshot, reloadSession: reload } as unknown as DesktopApiAdapter,
      store,
    );
    await reads.refreshSession("session-1");
    expect(readSession(reads.sessionStore)?.nodeDid).toBe("did:key:test");
    /* the reload narrows the node to the shown session's; that is the same
       selection, not a mismatched answer */
    await reads.reloadSession("session-1");
    expect(reload).toHaveBeenCalledWith("session-1", "did:key:test");
    expect(fetchSessionSnapshot).toHaveBeenLastCalledWith(
      "session-1",
      "did:key:test",
      "request-1",
      expect.anything(),
    );
    expect(reads.sessionStore.getState().load).toMatchObject({
      phase: "loaded",
      nodeDid: "did:key:test",
      error: null,
    });
  });
});

describe("the drawn rows of a cold read", () => {
  const page = {
    totalItems: 1,
    pageItems: 1,
    hasOlder: false,
    hasNewer: false,
    oldestItemKey: "k1",
    newestItemKey: "k1",
  };
  const firstRows = (sessionId = "session-1"): SessionRowsView => ({
    ...rowsRead(sessionId),
    rows: session(["k1"], page).timelineItems,
  });
  /* every answered request is taken before the clock's next turn */
  const taken = () => vi.advanceTimersByTimeAsync(0);
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  });
  afterEach(() => {
    vi.useRealTimers();
  });
  const refused = () =>
    new BridgeInvokeError({
      code: "permissionDenied",
      message: "Access denied",
      retryable: false,
      endpoint: null,
    });

  /* each read and each rows request waits for the test to answer it */
  function coldOpen({ follow = true } = {}) {
    const snapshots: Deferred<DesktopSessionSnapshot | null>[] = [];
    const rows: Deferred<SessionRowsView | null>[] = [];
    const fetchSessionRows = vi.fn(() => {
      const next = deferred<SessionRowsView | null>();
      rows.push(next);
      return next.promise;
    });
    const store = createSelectionStore({
      nodeDid: "did:key:test",
      sessionId: "session-1",
    });
    const reads = readsFor(
      {
        fetchSessionSnapshot: vi.fn(() => {
          const next = deferred<DesktopSessionSnapshot | null>();
          snapshots.push(next);
          return next.promise;
        }),
        fetchSessionRows,
      } as unknown as DesktopApiAdapter,
      store,
    );
    if (follow) reads.followSessionReads(() => {});
    const status = () =>
      projectSessionLoadingStatus({
        selectedSessionId: store.getState().sessionId,
        selectedNodeDid: store.getState().nodeDid,
        session: readSession(reads.sessionStore),
        sessionLoad: reads.sessionStore.getState().load,
        operationalState: null,
      });
    return { reads, store, snapshots, rows, fetchSessionRows, status };
  }

  it("opens a smaller mobile tip without shrinking older history pages", async () => {
    vi.stubGlobal("__TAURI_INTERNALS__", {});
    vi.stubGlobal("navigator", { userAgent: "iPhone" });
    try {
      const keys = (start: number, count: number) =>
        Array.from({ length: count }, (_, i) => `k${start + i}`);
      const tip = (start: number) =>
        session(keys(start, 16), {
          totalItems: start + 15,
          pageItems: 16,
          hasOlder: true,
          hasNewer: false,
          oldestItemKey: `k${start}`,
          newestItemKey: `k${start + 15}`,
        });
      const older = (start: number): SessionRowsView => ({
        ...rowsRead("session-1"),
        rows: session(keys(start, 40), page).timelineItems,
        coveredFrom: start,
        coveredThrough: start + 39,
        hasOlder: start > 1,
        hasNewer: true,
      });
      const fetchSessionSnapshot = vi
        .fn()
        .mockResolvedValueOnce(tip(81))
        .mockResolvedValueOnce(tip(82))
        .mockResolvedValueOnce(tip(111));
      const fetchSessionRows = vi
        .fn()
        .mockResolvedValueOnce(null)
        .mockResolvedValueOnce(older(41))
        .mockResolvedValueOnce(older(1))
        .mockResolvedValueOnce(older(81));
      const reads = readsFor({
        fetchSessionSnapshot,
        fetchSessionRows,
      } as unknown as DesktopApiAdapter);
      reads.followSessionReads(() => {});
      await reads.refreshSession("session-1");
      expect(fetchSessionRows).toHaveBeenCalledWith(
        expect.objectContaining({ window: { kind: "tip" }, limit: 8 }),
      );
      expect(fetchSessionSnapshot).toHaveBeenCalledWith(
        "session-1",
        "did:key:test",
        "request-1",
        { limit: 16 },
      );
      const { result, rerender, unmount } = renderHook(() => {
        const held = readSession(reads.sessionStore)!;
        return useHeldRows(
          held.nodeDid ?? null,
          held.sessionId,
          held.timelineItems,
          held.timelinePage!.hasOlder,
          reads.loadSessionRows,
        );
      });
      await act(async () => result.current.loadOlder());
      expect(fetchSessionRows).toHaveBeenLastCalledWith(
        expect.objectContaining({
          window: { kind: "before", sequence: 81 },
          limit: 40,
        }),
      );
      await reads.refreshSession("session-1");
      rerender();
      const drawn = () => result.current.items.map((row) => row.itemKey);
      expect(drawn()).toEqual(keys(41, 57));
      expect(result.current.olderBefore).toBe(41);
      await act(async () => result.current.loadOlder());
      expect(fetchSessionRows).toHaveBeenLastCalledWith(
        expect.objectContaining({
          window: { kind: "before", sequence: 41 },
          limit: 40,
        }),
      );
      expect(drawn()).toEqual(keys(1, 97));
      expect(result.current.olderBefore).toBeNull();

      // A burst during suspension can advance beyond the entire tip.
      await reads.refreshSession("session-1");
      rerender();
      expect(result.current.joined).toBe(false);
      expect(result.current.newerAfter).toBe(80);
      await act(async () => result.current.loadNewer());
      expect(fetchSessionRows).toHaveBeenLastCalledWith(
        expect.objectContaining({ window: { kind: "after", sequence: 80 } }),
      );
      expect(result.current.joined).toBe(true);
      expect(drawn()).toEqual(keys(1, 126));
      unmount();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("draws the newest rows before the read and offers nothing beside them", async () => {
    const { reads, snapshots, rows, fetchSessionRows, status } = coldOpen();
    const read = reads.refreshSession("session-1");
    expect(fetchSessionRows).toHaveBeenCalledWith({
      sessionId: "session-1",
      nodeDid: "did:key:test",
      window: { kind: "tip" },
      limit: 40,
    });
    rows[0]!.resolve(firstRows());
    await taken();
    expect(reads.sessionStore.getState().preview).not.toBeNull();
    expect(readSession(reads.sessionStore)).toBeNull();
    expect(reads.sessionStore.getState().load.phase).toBe("preview");
    expect(status()).toMatchObject({ title: "Loading session", action: null });

    snapshots[0]!.resolve(session(["k1", "k2"], page));
    await read;
    expect(reads.sessionStore.getState().preview).toBeNull();
    expect(
      readSession(reads.sessionStore)?.timelineItems.map((row) => row.itemKey),
    ).toEqual(["k1", "k2"]);
    expect(reads.sessionStore.getState().load.phase).toBe("loaded");
  });

  it.each([
    ["missing", (read: Deferred<DesktopSessionSnapshot | null>) => read.resolve(null)],
    [
      "refused",
      (read: Deferred<DesktopSessionSnapshot | null>) => read.reject(refused()),
    ],
    [
      "failed",
      (read: Deferred<DesktopSessionSnapshot | null>) => read.reject(new Error("down")),
    ],
  ])("clears the drawn rows when the read finds the session %s", async (_, answer) => {
    const { reads, snapshots, rows } = coldOpen();
    const read = reads.refreshSession("session-1");
    rows[0]!.resolve(firstRows());
    await taken();
    expect(reads.sessionStore.getState().preview).not.toBeNull();
    answer(snapshots[0]!);
    await read;
    expect(reads.sessionStore.getState().preview).toBeNull();
    expect(readSession(reads.sessionStore)).toBeNull();
    expect(reads.sessionStore.getState().load.phase).not.toBe("preview");
  });

  it("drops rows that arrive after the read settled", async () => {
    const { reads, snapshots, rows } = coldOpen();
    const read = reads.refreshSession("session-1");
    snapshots[0]!.resolve(null);
    await read;
    rows[0]!.resolve(firstRows());
    await taken();
    expect(reads.sessionStore.getState().preview).toBeNull();
    expect(reads.sessionStore.getState().load).toMatchObject({
      phase: "loaded",
      found: false,
    });
  });

  it("drops rows whose selection moved, and the rows drawn when it moves", async () => {
    const { reads, store, rows } = coldOpen();
    void reads.refreshSession("session-1");
    rows[0]!.resolve(firstRows());
    await taken();
    expect(reads.sessionStore.getState().preview).not.toBeNull();
    store.setState({ sessionId: "session-2" });
    reads.selectionMoved();
    expect(reads.sessionStore.getState().preview).toBeNull();
    expect(reads.sessionStore.getState().load.phase).toBe("loading");

    void reads.refreshSession("session-2");
    store.setState({ sessionId: "session-3" });
    reads.selectionMoved();
    rows[1]!.resolve(firstRows("session-2"));
    await taken();
    expect(reads.sessionStore.getState().preview).toBeNull();
  });

  it.each([
    ["failed", new Error("down")],
    ["refused", refused()],
  ])("draws nothing when the rows read is %s", async (_, error) => {
    const { reads, rows } = coldOpen();
    void reads.refreshSession("session-1");
    rows[0]!.reject(error);
    await taken();
    expect(reads.sessionStore.getState().preview).toBeNull();
    expect(reads.sessionStore.getState().load.phase).toBe("loading");
  });

  it("asks for no rows on a refresh, a recent read's read or without an observer", async () => {
    const { reads, store, snapshots, fetchSessionRows } = coldOpen();
    const first = reads.refreshSession("session-1");
    snapshots[0]!.resolve(session(["k1"], page));
    await first;
    expect(fetchSessionRows).toHaveBeenCalledTimes(1);

    const refresh = reads.refreshSession("session-1");
    snapshots[1]!.resolve(session(["k1"], page));
    await refresh;
    expect(fetchSessionRows).toHaveBeenCalledTimes(1);

    store.setState({ sessionId: "session-2" });
    reads.selectionMoved();
    store.setState({ sessionId: "session-1" });
    reads.selectionMoved();
    expect(reads.sessionStore.getState().load.phase).toBe("cached");
    void reads.refreshSession("session-1");
    expect(fetchSessionRows).toHaveBeenCalledTimes(1);

    const unfollowed = coldOpen({ follow: false });
    void unfollowed.reads.refreshSession("session-1");
    expect(unfollowed.fetchSessionRows).not.toHaveBeenCalled();
  });
});

import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type {
  DesktopClientSnapshot,
  DesktopClientUpdatedHandler,
  DesktopClientUpdatedListenerFactory,
} from "@source-inc/gents-desktop-client";

import { useClientRuntime } from "../src/hooks/useClientRuntime";
import {
  UNREGISTERED_READ_MS,
  startClientObservation,
} from "../src/hooks/clientObservation";
import { BURST_MS } from "../src/hooks/projectionController";
import * as shellPlatform from "../src/lib/shellPlatform";
import { listedSession } from "../src/hooks/fleetStore";
import { node, testApp } from "./app-fixture";
import { deferred } from "./deferred";
import { liveAssistant, sessionSnapshot, userMessage } from "./timeline-fixture";

const NODE_DID = "did:key:here";
const running = {
  bootstrap: { clientStateExists: true, savedRuntimes: [] },
  client: {
    deployments: [
      node({
        nodeDid: NODE_DID,
        sessions: [
          { sessionId: "s-1", nodeDid: NODE_DID, requesterDid: null },
          { sessionId: "s-2", nodeDid: NODE_DID, requesterDid: null },
        ],
      }),
    ],
  },
} as unknown as DesktopClientSnapshot;

function bridgeApi(): Record<string, ReturnType<typeof vi.fn>> {
  return new Proxy(
    { fetchDesktopSnapshot: vi.fn(async () => running) },
    {
      get: (target, key: string) =>
        (target as Record<string, unknown>)[key] ??
        ((target as Record<string, unknown>)[key] = vi.fn(async () => null)),
    },
  );
}

function showWindow(shown: boolean) {
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    get: () => (shown ? "visible" : "hidden"),
  });
  document.dispatchEvent(new Event("visibilitychange"));
}

/* reads requested in the same moment join one read after a short burst
   window (projectionController's BURST_MS) */
const BURST = 150;

describe("foreground refresh of a loaded session", () => {
  let stop: (() => void) | undefined;
  afterEach(() => {
    stop?.();
    stop = undefined;
    Reflect.deleteProperty(document, "visibilityState");
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  const tip = sessionSnapshot({ sessionId: "s-1", nodeDid: NODE_DID, title: "new" });
  const fleet = (refused = false) => ({
    ...running,
    client: {
      ...running.client!,
      deployments: [
        node({
          nodeDid: NODE_DID,
          ...(refused && { runtimeConnection: "refused", operatorAccess: false }),
          sessions: refused
            ? []
            : [
                { sessionId: "s-1", nodeDid: NODE_DID, requesterDid: null },
                {
                  sessionId: "s-2",
                  nodeDid: NODE_DID,
                  requesterDid: null,
                  turnState: "running",
                },
              ],
        }),
      ],
    },
  });

  async function resume({ mobile = true, tracked = false } = {}) {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    vi.spyOn(shellPlatform, "isMobileTauriShell").mockReturnValue(mobile);
    const api = bridgeApi();
    api.fetchSessionSnapshot.mockImplementation(async (sessionId: string) =>
      sessionSnapshot({
        sessionId,
        nodeDid: NODE_DID,
        ...(tracked && { turnState: "running", latestRequestId: "request" }),
      }),
    );
    const app = testApp({
      api,
      snapshot: running,
      selection: { nodeDid: NODE_DID, sessionId: "s-1" },
    });
    stop = startClientObservation(app, async () => () => {});
    await vi.advanceTimersByTimeAsync(BURST);
    expect(app.stores.session.getState().load.phase).toBe("loaded");
    expect(app.trackedRequestId()).toBe(tracked ? "request" : null);
    const chat = deferred<typeof tip>();
    const list = deferred<ReturnType<typeof fleet>>();
    api.fetchSessionSnapshot.mockClear().mockReturnValueOnce(chat.promise);
    api.fetchDesktopSnapshot.mockClear().mockReturnValueOnce(list.promise);
    const other = () =>
      listedSession(app.stores.fleet.getState(), NODE_DID, "s-2")?.turnState;
    const shown = () => app.stores.session.getState().session;
    showWindow(false);
    showWindow(true);
    // Focus can follow visibility in another task within the same burst.
    await vi.advanceTimersByTimeAsync(BURST_MS / 2);
    window.dispatchEvent(new Event("focus"));
    return { app, api, chat, list, other, shown };
  }

  it.each([true, false])(
    "publishes independent replies once (list first: %s)",
    async (listFirst) => {
      const { api, chat, list, other, shown } = await resume();
      await vi.advanceTimersByTimeAsync(BURST);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledBefore(api.fetchDesktopSnapshot);
      if (listFirst) list.resolve(fleet());
      else chat.resolve(tip);
      await vi.advanceTimersByTimeAsync(0);
      expect(other() === "running").toBe(listFirst);
      expect(shown()?.title === tip.title).toBe(!listFirst);
      if (listFirst) chat.resolve(tip);
      else list.resolve(fleet());
      await vi.advanceTimersByTimeAsync(BURST);
      expect(other()).toBe("running");
      expect(shown()?.title).toBe(tip.title);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledOnce();
      expect(api.fetchDesktopSnapshot).toHaveBeenCalledOnce();
      expect(api.reconnectNode).toHaveBeenCalledOnce();
    },
  );

  it.each([true, false])(
    "retires the refresh on refusal, even across regrant (list first: %s)",
    async (listFirst) => {
      const { app, api, chat, list, shown } = await resume();
      await vi.advanceTimersByTimeAsync(BURST);
      if (!listFirst) {
        chat.resolve(tip);
        await vi.advanceTimersByTimeAsync(0);
        expect(shown()?.title).toBe(tip.title);
      }
      list.resolve(fleet(true));
      await vi.advanceTimersByTimeAsync(0);
      expect(shown()).toBeNull();
      const leaked = vi.fn();
      const unsubscribe = app.stores.session.subscribe(({ session }) => {
        if (session) leaked();
      });
      await app.actions.refreshSnapshot();
      if (listFirst) chat.resolve(tip);
      await vi.advanceTimersByTimeAsync(BURST);
      unsubscribe();
      expect(leaked).not.toHaveBeenCalled();
      expect(app.stores.session.getState().load.phase).toBe("failed");
      expect(api.fetchSessionSnapshot).toHaveBeenCalledOnce();
      expect(api.fetchDesktopSnapshot).toHaveBeenCalledTimes(2);
      await app.actions.refreshSession("s-1");
      expect(shown()?.sessionId).toBe("s-1");
    },
  );

  it("lets a moved selection pass both reads without repeating the list", async () => {
    const { app, api, chat, list, shown } = await resume();
    await vi.advanceTimersByTimeAsync(BURST);
    app.actions.selectSession("s-2");
    await vi.advanceTimersByTimeAsync(0);
    expect(shown()?.sessionId).toBe("s-2");
    chat.resolve(tip);
    list.resolve(fleet());
    await vi.advanceTimersByTimeAsync(BURST);
    expect(shown()?.sessionId).toBe("s-2");
    expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(2);
    expect(api.fetchDesktopSnapshot).toHaveBeenCalledOnce();
  });

  it.each(["session", "list"])(
    "publishes the other answer after %s failure",
    async (failed) => {
      const { app, api, chat, list, other, shown } = await resume();
      await vi.advanceTimersByTimeAsync(BURST);
      if (failed === "list") list.reject(new Error("offline"));
      else chat.reject(new Error("offline"));
      await vi.advanceTimersByTimeAsync(0);
      if (failed === "list") chat.resolve(tip);
      else list.resolve(fleet());
      await vi.advanceTimersByTimeAsync(BURST);
      if (failed === "list") {
        expect(app.stores.client.getState().error).toContain("offline");
        expect(shown()?.title).toBe(tip.title);
      } else {
        expect(app.stores.session.getState().load.phase).toBe("failed");
        expect(other()).toBe("running");
      }
      expect(api.fetchSessionSnapshot).toHaveBeenCalledOnce();
      expect(api.fetchDesktopSnapshot).toHaveBeenCalledOnce();
    },
  );

  it.each([
    "desktop",
    "tracked",
    "hidden",
    "sending",
    "storing send",
    "failed",
    "cached",
    "other load",
    "other node",
    "not found",
  ] as const)("keeps the serial order when %s at drain", async (reason) => {
    const { app, api, chat, list } = await resume({
      mobile: reason !== "desktop",
      tracked: reason === "tracked",
    });
    if (reason === "hidden") showWindow(false);
    if (reason === "sending") app.stores.chat.setState({ sending: true });
    if (reason === "storing send") app.stores.chat.setState({ storingSend: "send" });
    if (reason === "other load")
      app.stores.session.setState(({ load }) => ({
        load: { ...load, nodeDid: "elsewhere" },
      }));
    if (reason === "failed" || reason === "cached")
      app.stores.session.setState(({ load }) => ({ load: { ...load, phase: reason } }));
    if (reason === "other node")
      app.stores.session.setState(({ session }) => ({
        session: { ...session!, nodeDid: "elsewhere" },
      }));
    if (reason === "not found")
      app.stores.session.setState(({ load }) => ({
        load: { ...load, found: false },
        session: null,
      }));
    await vi.advanceTimersByTimeAsync(BURST);
    expect(api.fetchSessionSnapshot).toHaveBeenCalledOnce();
    expect(api.fetchDesktopSnapshot).not.toHaveBeenCalled();
    chat.resolve(tip);
    list.resolve(fleet());
    await vi.advanceTimersByTimeAsync(BURST);
    expect(api.fetchDesktopSnapshot).toHaveBeenCalledOnce();
  });
});

describe("two views of the same session id on different nodes", () => {
  const peer = "did:key:peer";
  const sessionId = "s-1";
  const listed = (nodeDid: string) =>
    node({ nodeDid, sessions: [{ nodeDid, sessionId, requesterDid: null }] });
  const fleet = (refused: boolean) => ({
    ...running,
    client: {
      ...running.client!,
      deployments: [
        refused
          ? node({ nodeDid: peer, runtimeConnection: "refused", operatorAccess: false })
          : listed(peer),
        listed(NODE_DID),
      ],
    },
  });

  it("withdraws only the peer's transcript when a shared notice lands during navigation", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    const listeners = new Set<DesktopClientUpdatedHandler>();
    const listen: DesktopClientUpdatedListenerFactory = async (handler) => {
      listeners.add(handler);
      return () => void listeners.delete(handler);
    };
    const api = bridgeApi();
    api.fetchDesktopSnapshot.mockResolvedValue(fleet(false));
    api.fetchSessionSnapshot.mockImplementation(
      async (sessionId: string, nodeDid: string) =>
        sessionSnapshot({
          sessionId,
          nodeDid,
          timelineItems: [userMessage({ itemKey: "first", content: nodeDid })],
        }),
    );
    const open = () => {
      const viewApi = bridgeApi();
      viewApi.fetchDesktopSnapshot = api.fetchDesktopSnapshot;
      viewApi.fetchSessionSnapshot = api.fetchSessionSnapshot;
      const app = testApp({
        api: viewApi,
        snapshot: fleet(false),
        selection: { nodeDid: peer, sessionId },
      });
      const stop = startClientObservation(app, listen);
      return {
        app,
        stop,
        setSelectedNode: viewApi.setSelectedNode,
        shown: () => app.stores.session.getState().session,
      };
    };
    const moving = open();
    const staying = open();
    try {
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(moving.shown()?.nodeDid).toBe(peer);
      expect(staying.shown()?.nodeDid).toBe(peer);

      const notice = deferred<ReturnType<typeof fleet>>();
      api.fetchDesktopSnapshot.mockClear().mockReturnValue(notice.promise);
      const delivered = Promise.all(
        [...listeners].map((handler) =>
          handler({ reason: "store", sessionList: "changed" }),
        ),
      );
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(api.fetchDesktopSnapshot).toHaveBeenCalledTimes(2);
      moving.app.actions.followRoute(sessionId, false, NODE_DID);
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(moving.shown()?.nodeDid).toBe(NODE_DID);
      expect(staying.shown()?.nodeDid).toBe(peer);

      notice.resolve(fleet(true));
      await delivered;
      expect(staying.app.stores.session.getState()).toMatchObject({
        session: null,
        load: { phase: "failed", nodeDid: peer },
      });
      expect(moving.shown()).toMatchObject({
        sessionId,
        nodeDid: NODE_DID,
        timelineItems: [{ itemKey: "first", content: NODE_DID }],
      });
      expect(moving.app.stores.selection.getState().nodeDid).toBe(NODE_DID);
      expect(staying.app.stores.selection.getState().nodeDid).toBe(peer);
      expect(moving.setSelectedNode.mock.calls).toEqual([[peer], [NODE_DID]]);
      expect(staying.setSelectedNode.mock.calls).toEqual([[peer]]);
    } finally {
      moving.stop();
      staying.stop();
      vi.useRealTimers();
    }
  });
});

describe("following the client while it runs", () => {
  it.each([false, true])(
    "reads the open session on store updates and never on a timer (live source %s)",
    async (hasLive) => {
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
      let stop: (() => void) | undefined;
      try {
        const api = bridgeApi();
        const session = sessionSnapshot({
          sessionId: "s-1",
          nodeDid: NODE_DID,
          turnState: "running",
          latestRequestId: "r-1",
          liveCursor: hasLive ? "source" : null,
          projectionRevision: { storeVersion: 1, provenanceVersion: 1 },
          timelineItems: hasLive
            ? [liveAssistant({ itemKey: "live", content: "hello" })]
            : [],
        });
        api.fetchSessionSnapshot.mockResolvedValue(session);
        api.fetchSessionLiveDelta.mockResolvedValue({
          outcome: "unchanged",
          liveCursor: hasLive ? "source" : null,
          requestId: "r-1",
          revision: { storeVersion: 1, provenanceVersion: 1 },
          turnState: "running",
          status: null,
          content: {
            mode: "unchanged",
            value: "",
            byteLen: hasLive ? 5 : 0,
            hash: hasLive ? "4f9f2cab" : "811c9dc5",
          },
          reasoning: { mode: "unchanged", value: "", byteLen: 0, hash: "811c9dc5" },
        });
        const app = testApp({ api, snapshot: running, session });
        expect(app.trackedRequestId()).toBe("r-1");
        let update: ((event: { reason?: string }) => Promise<void>) | undefined;
        stop = startClientObservation(
          app,
          vi.fn(async (listener) => {
            update = listener as typeof update;
            return () => {};
          }),
        );
        await vi.advanceTimersByTimeAsync(BURST);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(1);
        await vi.advanceTimersByTimeAsync(10_000);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(1);
        expect(api.fetchSessionLiveDelta).not.toHaveBeenCalled();

        void update?.({ reason: "store" });
        await vi.advanceTimersByTimeAsync(BURST);
        expect(api.fetchSessionLiveDelta).toHaveBeenCalledTimes(0);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(2);

        void update?.({ reason: "store" });
        await vi.advanceTimersByTimeAsync(BURST);
        expect(api.fetchSessionLiveDelta).toHaveBeenCalledTimes(1);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(2);
        /* the live read stood in for the update; the full read it owes
           follows once the read gap ends */
        await vi.advanceTimersByTimeAsync(1_500);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(3);
        await vi.advanceTimersByTimeAsync(10_000);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(3);
        stop();
        await vi.advanceTimersByTimeAsync(3_000);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(3);
      } finally {
        stop?.();
        vi.useRealTimers();
      }
    },
  );

  it("shows another session's change in the list while the open session's turn is followed", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    let stop: (() => void) | undefined;
    try {
      const api = bridgeApi();
      /* s-1 is open, its turn followed; s-2 is another row in the list */
      const listed = (otherTurn: string) =>
        ({
          ...running,
          client: {
            deployments: [
              node({
                nodeDid: NODE_DID,
                sessions: [
                  { sessionId: "s-1", nodeDid: NODE_DID, requesterDid: null },
                  {
                    sessionId: "s-2",
                    nodeDid: NODE_DID,
                    requesterDid: null,
                    turnState: otherTurn,
                  },
                ],
              }),
            ],
          },
        }) as unknown as DesktopClientSnapshot;
      api.fetchDesktopSnapshot.mockResolvedValue(listed("idle"));
      const session = sessionSnapshot({
        sessionId: "s-1",
        nodeDid: NODE_DID,
        turnState: "running",
        latestRequestId: "r-1",
        liveCursor: null,
        projectionRevision: { storeVersion: 1, provenanceVersion: 1 },
        timelineItems: [],
      });
      api.fetchSessionSnapshot.mockResolvedValue(session);
      const app = testApp({ api, snapshot: listed("idle"), session });
      expect(app.trackedRequestId()).toBe("r-1");
      let update:
        | ((event: { reason?: string; sessionList?: string }) => Promise<void>)
        | undefined;
      stop = startClientObservation(
        app,
        vi.fn(async (listener) => {
          update = listener as typeof update;
          return () => {};
        }),
      );
      await vi.advanceTimersByTimeAsync(BURST);
      const otherTurn = () =>
        listedSession(app.stores.fleet.getState(), NODE_DID, "s-2")?.turnState;
      expect(otherTurn()).toBe("idle");

      /* s-2 starts a turn of its own; its store update arrives while s-1's
         turn is still followed */
      api.fetchDesktopSnapshot.mockResolvedValue(listed("running"));
      void update?.({ reason: "store", sessionList: "list-2" });
      await vi.advanceTimersByTimeAsync(BURST);
      expect(app.trackedRequestId()).toBe("r-1");
      expect(otherTurn()).toBe("running");
    } finally {
      stop?.();
      vi.useRealTimers();
    }
  });

  it("reads no list for the followed turn's reply pieces", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    let stop: (() => void) | undefined;
    try {
      const api = bridgeApi();
      const session = sessionSnapshot({
        sessionId: "s-1",
        nodeDid: NODE_DID,
        turnState: "running",
        latestRequestId: "r-1",
        liveCursor: null,
        projectionRevision: { storeVersion: 1, provenanceVersion: 1 },
        timelineItems: [],
      });
      api.fetchSessionSnapshot.mockResolvedValue(session);
      const app = testApp({ api, snapshot: running, session });
      let update:
        | ((event: { reason?: string; sessionList?: string }) => Promise<void>)
        | undefined;
      stop = startClientObservation(
        app,
        vi.fn(async (listener) => {
          update = listener as typeof update;
          return () => {};
        }),
      );
      await vi.advanceTimersByTimeAsync(BURST);
      /* the first store update's list is new to the client */
      void update?.({ reason: "store", sessionList: "list-1" });
      await vi.advanceTimersByTimeAsync(BURST);
      const listReads = api.fetchDesktopSnapshot.mock.calls.length;

      /* reply pieces: store updates that change no row the list shows */
      for (let piece = 0; piece < 5; piece++) {
        void update?.({ reason: "store", sessionList: "list-1" });
        await vi.advanceTimersByTimeAsync(BURST);
      }
      expect(app.trackedRequestId()).toBe("r-1");
      expect(api.fetchDesktopSnapshot).toHaveBeenCalledTimes(listReads);
      expect(api.fetchSessionSnapshot.mock.calls.length).toBeGreaterThan(1);

      /* an update without a fingerprint cannot say a row changed: it reads
         the open session only, as on main */
      for (let piece = 0; piece < 3; piece++) {
        void update?.({ reason: "store" });
        await vi.advanceTimersByTimeAsync(BURST);
      }
      expect(api.fetchDesktopSnapshot).toHaveBeenCalledTimes(listReads);

      /* a row changes: the list is read once */
      void update?.({ reason: "store", sessionList: "list-2" });
      await vi.advanceTimersByTimeAsync(BURST);
      expect(api.fetchDesktopSnapshot).toHaveBeenCalledTimes(listReads + 1);
    } finally {
      stop?.();
      vi.useRealTimers();
    }
  });

  it("reads nothing while the window is hidden, and reads in full on show", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    let stop: (() => void) | undefined;
    try {
      const api = bridgeApi();
      const session = sessionSnapshot({
        sessionId: "s-1",
        nodeDid: NODE_DID,
        turnState: "running",
        latestRequestId: "r-1",
        liveCursor: "source",
        projectionRevision: { storeVersion: 1, provenanceVersion: 1 },
        timelineItems: [liveAssistant({ itemKey: "live", content: "hello" })],
      });
      api.fetchSessionSnapshot.mockResolvedValue(session);
      const app = testApp({ api, snapshot: running, session });
      stop = startClientObservation(
        app,
        vi.fn(async () => () => {}),
      );
      await vi.advanceTimersByTimeAsync(BURST);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(1);
      const indexReads = api.fetchDesktopSnapshot.mock.calls.length;

      showWindow(false);
      await vi.advanceTimersByTimeAsync(60_000);
      expect(api.fetchSessionLiveDelta).not.toHaveBeenCalled();
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(1);
      expect(api.fetchDesktopSnapshot).toHaveBeenCalledTimes(indexReads);
      expect(api.reconnectNode).not.toHaveBeenCalled();

      showWindow(true);
      await vi.advanceTimersByTimeAsync(BURST);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(2);
      expect(api.fetchDesktopSnapshot).toHaveBeenCalledTimes(indexReads + 1);

      expect(api.reconnectNode.mock.calls).toEqual([[null]]);

      await vi.advanceTimersByTimeAsync(60_000);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(2);
      expect(api.fetchSessionLiveDelta).not.toHaveBeenCalled();
    } finally {
      stop?.();
      Reflect.deleteProperty(document, "visibilityState");
      vi.useRealTimers();
    }
  });

  it("defers tracked-turn session reads while hidden, keeps list updates, and catches up on show", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    let stop: (() => void) | undefined;
    try {
      const api = bridgeApi();
      const session = sessionSnapshot({
        sessionId: "s-1",
        nodeDid: NODE_DID,
        turnState: "running",
        latestRequestId: "r-1",
        liveCursor: "source",
        projectionRevision: { storeVersion: 1, provenanceVersion: 1 },
        timelineItems: [liveAssistant({ itemKey: "live", content: "hello" })],
      });
      api.fetchSessionSnapshot.mockResolvedValue(session);
      const app = testApp({ api, snapshot: running, session });
      let update:
        | ((event: { reason?: string; sessionList?: string }) => Promise<void>)
        | undefined;
      stop = startClientObservation(
        app,
        vi.fn(async (listener) => {
          update = listener as typeof update;
          return () => {};
        }),
      );
      await vi.advanceTimersByTimeAsync(BURST);
      expect(app.trackedRequestId()).toBe("r-1");
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(1);
      const indexReads = api.fetchDesktopSnapshot.mock.calls.length;

      showWindow(false);
      /* streaming reply pieces with the same fingerprint in a hidden tab/window
         must not poll the session or re-read the list after the first fingerprint */
      for (let i = 0; i < 4; i++) {
        void update?.({ reason: "store", sessionList: "list-1" });
        await vi.advanceTimersByTimeAsync(2_000);
      }
      const afterList1 = api.fetchDesktopSnapshot.mock.calls.length;
      expect(afterList1).toBe(indexReads + 1);

      /* a row change still updates the list so notifications fire, without reading the hidden session */
      void update?.({ reason: "store", sessionList: "list-2" });
      await vi.advanceTimersByTimeAsync(2_000);
      const afterList2 = api.fetchDesktopSnapshot.mock.calls.length;
      expect(afterList2).toBe(afterList1 + 1);

      /* an unfingerprinted store emitter while hidden still refreshes the list
         so turn-completion notifications cannot stall, without reading the session */
      void update?.({ reason: "store" });
      await vi.advanceTimersByTimeAsync(2_000);
      expect(api.fetchDesktopSnapshot.mock.calls.length).toBe(afterList2 + 1);

      /* a tracked-request change while hidden must not read the unseen session */
      app.stores.chat.setState({
        localWorkflow: {
          kind: "awaitingObservation",
          nodeDid: NODE_DID,
          sessionId: "s-1",
          requestId: "r-2",
        },
      });
      expect(app.trackedRequestId()).toBe("r-2");
      await vi.advanceTimersByTimeAsync(2_000);

      expect(api.fetchSessionLiveDelta).not.toHaveBeenCalled();
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(1);

      showWindow(true);
      await vi.advanceTimersByTimeAsync(BURST);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(2);
    } finally {
      stop?.();
      Reflect.deleteProperty(document, "visibilityState");
      vi.useRealTimers();
    }
  });

  it("asks every node to reconnect now when the device comes online or its network changes", async () => {
    let stop: (() => void) | undefined;
    const connection = new EventTarget();
    Object.defineProperty(navigator, "connection", {
      configurable: true,
      get: () => connection,
    });
    vi.useFakeTimers();
    try {
      const api = bridgeApi();
      const app = testApp({ api, snapshot: running });
      stop = startClientObservation(
        app,
        vi.fn(async () => () => {}),
      );
      await vi.advanceTimersByTimeAsync(BURST);
      expect(api.reconnectNode).not.toHaveBeenCalled();

      window.dispatchEvent(new Event("online"));
      expect(api.reconnectNode.mock.calls).toEqual([[null]]);

      connection.dispatchEvent(new Event("change"));
      expect(api.reconnectNode.mock.calls).toEqual([[null], [null]]);

      /* the observer's retry now leaves a connected node alone, so asking
         for every node restarts only those still lost */
      window.dispatchEvent(new Event("focus"));
      expect(api.reconnectNode.mock.calls).toHaveLength(2);
    } finally {
      stop?.();
      Reflect.deleteProperty(navigator, "connection");
      vi.useRealTimers();
    }
  });

  it.each([
    ["store", true],
    ["health", true],
    ["store", false],
    ["health", false],
  ] as const)(
    "a %s notice during the first mobile read uses the state at landing (shown: %s)",
    async (reason, shown) => {
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
      const mobile = vi
        .spyOn(shellPlatform, "isMobileTauriShell")
        .mockReturnValue(true);
      const api = bridgeApi();
      const session = sessionSnapshot({ sessionId: "s-1", nodeDid: NODE_DID });
      const first = deferred<typeof session | null>();
      api.fetchSessionSnapshot
        .mockReturnValueOnce(first.promise)
        .mockResolvedValue(session);
      const app = testApp({
        api,
        snapshot: running,
        selection: { nodeDid: NODE_DID, sessionId: "s-1" },
      });
      let update: Parameters<DesktopClientUpdatedListenerFactory>[0] | undefined;
      const stop = startClientObservation(app, async (listener) => {
        update = listener;
        return () => {};
      });
      try {
        await vi.advanceTimersByTimeAsync(BURST);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledOnce();
        void update?.({ reason });
        await vi.advanceTimersByTimeAsync(3_800);
        first.resolve(shown ? session : null);
        await vi.advanceTimersByTimeAsync(BURST);
        expect(app.stores.session.getState().session?.sessionId).toBe("s-1");
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(shown ? 1 : 2);
        expect(api.fetchDesktopSnapshot).toHaveBeenCalled();
        await vi.runOnlyPendingTimersAsync();
        await vi.advanceTimersByTimeAsync(BURST);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(
          reason === "store" || !shown ? 2 : 1,
        );
      } finally {
        stop();
        mobile.mockRestore();
        vi.useRealTimers();
      }
    },
  );

  it.each([true, false])(
    "bounds stalled mobile previews without delaying full reads (last still loading: %s)",
    async (loading) => {
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
      const mobile = vi
        .spyOn(shellPlatform, "isMobileTauriShell")
        .mockReturnValue(true);
      const first = deferred();
      const rest = deferred();
      const full = deferred();
      const api = bridgeApi();
      const previews: string[] = [];
      api.fetchSessionRows.mockImplementation(
        async ({ sessionId }: { sessionId: string }) => {
          previews.push(sessionId);
          await (sessionId === "s-1" ? first.promise : rest.promise);
          return null;
        },
      );
      api.fetchSessionSnapshot.mockImplementation(async (sessionId: string) => {
        if (loading && sessionId === "s-12") await full.promise;
        return sessionSnapshot({ sessionId, nodeDid: NODE_DID });
      });
      const app = testApp({
        api,
        snapshot: running,
        selection: { nodeDid: NODE_DID, sessionId: "s-1" },
      });
      const stop = startClientObservation(app, async () => () => {});
      try {
        await vi.advanceTimersByTimeAsync(BURST);
        for (let n = 2; n <= 12; n++) {
          app.actions.selectSession(`s-${n}`);
          await vi.advanceTimersByTimeAsync(0);
        }
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(12);
        expect(previews).toEqual(["s-1", "s-2"]);
        first.resolve();
        await vi.advanceTimersByTimeAsync(0);
        expect(previews).toEqual(loading ? ["s-1", "s-2", "s-12"] : ["s-1", "s-2"]);
        full.resolve();
        rest.resolve();
        await vi.advanceTimersByTimeAsync(0);
        expect(app.stores.session.getState().session?.sessionId).toBe("s-12");
      } finally {
        first.resolve();
        full.resolve();
        rest.resolve();
        stop();
        mobile.mockRestore();
        vi.useRealTimers();
      }
    },
  );

  it("opens the new mobile selection while the previous chat is still reading", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    const mobile = vi.spyOn(shellPlatform, "isMobileTauriShell").mockReturnValue(true);
    const old = deferred();
    const api = bridgeApi();
    api.fetchSessionSnapshot.mockImplementation(async (sessionId: string) => {
      if (sessionId === "s-1") await old.promise;
      return sessionSnapshot({ sessionId, nodeDid: NODE_DID });
    });
    const app = testApp({
      api,
      snapshot: running,
      selection: { nodeDid: NODE_DID, sessionId: "s-1" },
    });
    const stop = startClientObservation(app, async () => () => {});
    try {
      await vi.advanceTimersByTimeAsync(BURST);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledOnce();
      app.actions.selectSession("s-2");
      await vi.advanceTimersByTimeAsync(0);
      expect(api.fetchSessionRows).toHaveBeenLastCalledWith(
        expect.objectContaining({ sessionId: "s-2", limit: 8 }),
      );
      expect(app.stores.session.getState().session?.sessionId).toBe("s-2");
      old.resolve();
      await vi.advanceTimersByTimeAsync(BURST);
      expect(app.stores.session.getState().session?.sessionId).toBe("s-2");
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(2);
      app.actions.selectSession("s-1");
      await vi.advanceTimersByTimeAsync(0);
      expect(app.stores.session.getState().session?.sessionId).toBe("s-1");
    } finally {
      old.resolve();
      stop();
      mobile.mockRestore();
      vi.useRealTimers();
    }
  });

  it("keeps one bridge listener while the person moves between sessions", async () => {
    const listen = vi.fn<DesktopClientUpdatedListenerFactory>(async () => () => {});
    const app = testApp({
      api: bridgeApi(),
      snapshot: running,
      selection: { nodeDid: NODE_DID, sessionId: "s-1" },
    });
    renderHook(() => useClientRuntime(app, listen));
    await waitFor(() => expect(listen).toHaveBeenCalledOnce());

    act(() => app.actions.selectSession("s-2"));
    act(() => app.actions.selectSession("s-1"));
    await act(async () => {});

    expect(listen).toHaveBeenCalledOnce();
  });

  it("reads the session moved to and tells the host the node moved to", async () => {
    const api = bridgeApi();
    const app = testApp({
      api,
      snapshot: {
        ...running,
        client: {
          deployments: [
            ...running.client!.deployments,
            node({ nodeDid: "did:key:there" }),
          ],
        },
      },
      selection: { nodeDid: NODE_DID, sessionId: "s-1" },
    });
    renderHook(() =>
      useClientRuntime(
        app,
        vi.fn(async () => () => {}),
      ),
    );
    await waitFor(() => expect(api.setSelectedNode).toHaveBeenCalledWith(NODE_DID));

    act(() => app.actions.selectSession("s-2"));
    await waitFor(() =>
      expect(api.fetchSessionSnapshot).toHaveBeenCalledWith(
        "s-2",
        NODE_DID,
        null,
        expect.anything(),
      ),
    );

    act(() => app.actions.selectNode("did:key:there"));
    await waitFor(() =>
      expect(api.setSelectedNode).toHaveBeenLastCalledWith("did:key:there"),
    );
  });

  it("selects the first node within the read that lists it, so the host never hears of none", async () => {
    const api = bridgeApi();
    const app = testApp({ api, snapshot: running });
    renderHook(() =>
      useClientRuntime(
        app,
        vi.fn(async () => () => {}),
      ),
    );
    await waitFor(() => expect(api.setSelectedNode).toHaveBeenCalled());
    await act(async () => {});

    expect(api.setSelectedNode.mock.calls).toEqual([[NODE_DID]]);
  });

  it("refreshes on native window focus without publishing selection again", async () => {
    const mac = vi.spyOn(shellPlatform, "isMacTauriShell").mockReturnValue(true);
    let stop: (() => void) | undefined;
    try {
      const api = bridgeApi();
      const app = testApp({ api, snapshot: running });
      stop = startClientObservation(
        app,
        vi.fn(async () => () => {}),
      );
      await act(async () => {});
      expect(api.setSelectedNode.mock.calls).toEqual([[NODE_DID]]);

      const reads = api.fetchDesktopSnapshot.mock.calls.length;
      await act(async () => {
        window.dispatchEvent(new Event("focus"));
      });
      await waitFor(() =>
        expect(api.fetchDesktopSnapshot).toHaveBeenCalledTimes(reads + 1),
      );
      expect(api.setSelectedNode.mock.calls).toEqual([[NODE_DID]]);

      stop();
      await act(async () => {
        window.dispatchEvent(new Event("focus"));
      });
      expect(api.fetchDesktopSnapshot).toHaveBeenCalledTimes(reads + 1);
      expect(api.setSelectedNode.mock.calls).toEqual([[NODE_DID]]);
    } finally {
      stop?.();
      mac.mockRestore();
    }
  });
});

describe("registering for client updates", () => {
  it("reads the selection by a deadline while the listener is not registered, then in full once it is", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    let stop: (() => void) | undefined;
    try {
      const api = bridgeApi();
      const app = testApp({ api, snapshot: running });
      app.stores.selection.setState({ nodeDid: NODE_DID, sessionId: "s-1" });
      let register!: () => void;
      const registered = new Promise<void>((resolve) => {
        register = resolve;
      });
      stop = startClientObservation(
        app,
        vi.fn(async () => {
          await registered;
          return () => {};
        }),
      );
      await vi.advanceTimersByTimeAsync(UNREGISTERED_READ_MS - 1);
      expect(api.fetchSessionSnapshot).not.toHaveBeenCalled();
      /* a registration that never settles must not leave the selection
         unread; the read then waits out the burst window */
      await vi.advanceTimersByTimeAsync(1 + BURST);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(60_000);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(1);
      /* that read may have missed a change Tauri dropped before
         registration, so the registration reads in full again */
      const snapshotsBefore = api.fetchDesktopSnapshot.mock.calls.length;
      register();
      await vi.advanceTimersByTimeAsync(BURST);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(2);
      expect(api.fetchDesktopSnapshot.mock.calls.length).toBe(snapshotsBefore + 1);
    } finally {
      stop?.();
      vi.useRealTimers();
    }
  });

  it("reads the selection when registration rejects, re-listens, then reads in full", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    let stop: (() => void) | undefined;
    try {
      const api = bridgeApi();
      const app = testApp({ api, snapshot: running });
      app.stores.selection.setState({ nodeDid: NODE_DID, sessionId: "s-1" });
      let attempts = 0;
      let update: ((event: { reason?: string }) => Promise<void>) | undefined;
      stop = startClientObservation(
        app,
        vi.fn(async (listener) => {
          attempts += 1;
          if (attempts <= 2) throw new Error("listen refused");
          update = listener as typeof update;
          return () => {};
        }),
      );
      await vi.advanceTimersByTimeAsync(0);
      expect(attempts).toBe(1);
      expect(app.stores.client.getState().error).toBe("listen refused");
      await vi.advanceTimersByTimeAsync(BURST);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(250 - BURST);
      expect(attempts).toBe(2);
      await vi.advanceTimersByTimeAsync(499);
      expect(attempts).toBe(2);
      await vi.advanceTimersByTimeAsync(1);
      expect(attempts).toBe(3);
      expect(app.stores.client.getState().error).toBeNull();
      await vi.advanceTimersByTimeAsync(BURST);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(2);
      void update?.({ reason: "store" });
      await vi.advanceTimersByTimeAsync(BURST);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(3);
    } finally {
      stop?.();
      vi.useRealTimers();
    }
  });
});

import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  BridgeInvokeError,
  type DesktopClientSnapshot,
} from "@source-inc/gents-desktop-client";

import { startClientObservation } from "../src/hooks/clientObservation";
import { BURST_MS } from "../src/hooks/projectionController";
import { LoadingStatus } from "../src/ui/screens/LoadingStatus";
import { node, renderIn, testApp } from "./app-fixture";
import { sessionSnapshot } from "./timeline-fixture";

const NODE_DID = "did:key:here";
const running = {
  bootstrap: { clientStateExists: true, savedRuntimes: [] },
  client: {
    deployments: [
      node({
        nodeDid: NODE_DID,
        sessions: [{ sessionId: "s-1", nodeDid: NODE_DID, requesterDid: null }],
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

type Listener = (event: { reason?: string }) => Promise<void>;

/* a session with a request that has not finished and no live text, unless
   `idle`, whose read takes `readMs` and, while `changing` says so, differs
   each time. Requests made together join one read, so the observer reads
   `BURST_MS` after an update: `notify` delivers one, `sendUpdate` also waits
   out that burst. */
function observe({
  readMs,
  changing,
  idle = false,
}: {
  readMs: number;
  changing: () => boolean;
  idle?: boolean;
}) {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
  const api = bridgeApi();
  const session = sessionSnapshot({
    sessionId: "s-1",
    nodeDid: NODE_DID,
    turnState: idle ? "completed" : "running",
    latestRequestId: "r-1",
    liveCursor: null,
    timelineItems: [],
  });
  const started: number[] = [];
  let edits = 0;
  api.fetchSessionSnapshot.mockImplementation(() => {
    started.push(performance.now());
    const next = changing() ? { ...session, title: `edit ${++edits}` } : session;
    return new Promise((resolve) => setTimeout(() => resolve(next), readMs));
  });
  const app = testApp({ api, snapshot: running, session });
  let update: Listener | undefined;
  const stop = startClientObservation(
    app,
    vi.fn(async (listener) => {
      update = listener as Listener;
      return () => {};
    }),
  );
  const notify = (reason = "store") => void update?.({ reason });
  const sendUpdate = async (reason = "store") => {
    notify(reason);
    await vi.advanceTimersByTimeAsync(BURST_MS);
  };
  return { app, api, stop, started, notify, sendUpdate };
}

function pendingError() {
  return new BridgeInvokeError({
    code: "projectionPending",
    message: "projectionPending on Studio",
    retryable: true,
    endpoint: NODE_DID,
  });
}

let visibility: DocumentVisibilityState = "visible";
Object.defineProperty(document, "visibilityState", {
  configurable: true,
  get: () => visibility,
});
const showWindow = (shown: boolean) => {
  visibility = shown ? "visible" : "hidden";
  document.dispatchEvent(new Event("visibilitychange"));
};

afterEach(() => {
  visibility = "visible";
  vi.useRealTimers();
});

describe("reading a session with an open request", () => {
  it("reads nothing while no update arrives", async () => {
    const run = observe({ readMs: 0, changing: () => true });
    try {
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(run.started).toHaveLength(1);
      await vi.advanceTimersByTimeAsync(120_000);
      expect(run.started).toHaveLength(1);
    } finally {
      run.stop();
    }
  });

  it("reads an update once the last read has finished, never back to back and never dropped", async () => {
    const run = observe({ readMs: 1_000, changing: () => true });
    try {
      /* the first read starts after the burst and has just finished */
      await vi.advanceTimersByTimeAsync(BURST_MS + 1_000);
      expect(run.started).toHaveLength(1);
      await run.sendUpdate();
      await vi.advanceTimersByTimeAsync(500);
      await run.sendUpdate();
      expect(run.started).toHaveLength(1);
      /* owed once a read's length has passed since that read, it waits a
         burst of its own; the two updates above each waited one already */
      await vi.advanceTimersByTimeAsync(499 - BURST_MS);
      expect(run.started).toHaveLength(1);
      await vi.advanceTimersByTimeAsync(1);
      expect(run.started).toHaveLength(2);
      await vi.advanceTimersByTimeAsync(60_000);
      expect(run.started).toHaveLength(2);
    } finally {
      run.stop();
    }
  });

  it("reads on an update after a quiet stretch shorter than a minute", async () => {
    const run = observe({ readMs: 0, changing: () => false });
    try {
      await vi.advanceTimersByTimeAsync(30_200);
      const before = run.started.length;
      await run.sendUpdate();
      expect(run.started).toHaveLength(before + 1);
    } finally {
      run.stop();
    }
  });

  it("reads updates at the slower pace once the session has gone quiet, but still reads them", async () => {
    const run = observe({ readMs: 0, changing: () => false });
    try {
      await vi.advanceTimersByTimeAsync(61_000);
      await run.sendUpdate();
      const before = run.started.length;
      /* an update every 250 ms */
      for (let i = 0; i < 20; i++) {
        await vi.advanceTimersByTimeAsync(250 - BURST_MS);
        await run.sendUpdate();
      }
      expect(run.started).toHaveLength(before);
      /* the owed read comes the slower gap after the last read ended and
         waits its own burst; that read, started from the burst's timer,
         ended a tick of the fake clock (1 ms) after it started */
      await vi.advanceTimersByTimeAsync(3_000 + BURST_MS + 1);
      expect(run.started).toHaveLength(before + 1);
      await vi.advanceTimersByTimeAsync(60_000);
      expect(run.started).toHaveLength(before + 1);
    } finally {
      run.stop();
    }
  });
});

describe("reading an idle open session while its node is busy elsewhere", () => {
  it("refreshes the list on every store change but reads the session at its own pace", async () => {
    const run = observe({ readMs: 200, changing: () => false, idle: true });
    try {
      /* the first read starts after the burst and has just finished */
      await vi.advanceTimersByTimeAsync(BURST_MS + 200);
      expect(run.app.trackedRequestId()).toBeNull();
      expect(run.started).toHaveLength(1);
      const lists = () => run.api.fetchDesktopSnapshot.mock.calls.length;
      let listed = lists();
      /* an update every 50 ms; a change waits out a burst, and one made
         while a session read runs is listed after it */
      const listedWithin = Math.ceil((BURST_MS + 200) / 50);
      for (let i = 0; i < 40; i++) {
        run.notify();
        await vi.advanceTimersByTimeAsync(50);
        if (i % listedWithin === listedWithin - 1) {
          expect(lists()).toBeGreaterThan(listed);
          listed = lists();
        }
      }
      /* each read waits at least as long as the last one took */
      for (let i = 1; i < run.started.length; i++)
        expect(run.started[i]! - run.started[i - 1]!).toBeGreaterThanOrEqual(400);
      expect(run.started.length).toBeLessThanOrEqual(6);
      /* the last change is still read, once */
      const reads = run.started.length;
      await vi.advanceTimersByTimeAsync(60_000);
      expect(run.started.length).toBeLessThanOrEqual(reads + 1);
      expect(run.started.at(-1)!).toBeGreaterThanOrEqual(BURST_MS + 2_000);
    } finally {
      run.stop();
    }
  });

  it("reads nothing for the session while the window is hidden, then reads it once shown", async () => {
    const run = observe({ readMs: 0, changing: () => true, idle: true });
    try {
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(run.started).toHaveLength(1);
      showWindow(false);
      const lists = run.api.fetchDesktopSnapshot.mock.calls.length;
      for (let i = 0; i < 20; i++) {
        await run.sendUpdate();
        await vi.advanceTimersByTimeAsync(3_000);
      }
      expect(run.started).toHaveLength(1);
      expect(run.api.fetchDesktopSnapshot.mock.calls.length - lists).toBe(20);
      showWindow(true);
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(run.started).toHaveLength(2);
    } finally {
      run.stop();
    }
  });

  it("defers a running request's session reads while the window is hidden, then catches up on show", async () => {
    const run = observe({ readMs: 0, changing: () => true });
    try {
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(run.app.trackedRequestId()).toBe("r-1");
      expect(run.started).toHaveLength(1);
      showWindow(false);
      const lists = run.api.fetchDesktopSnapshot.mock.calls.length;
      await vi.advanceTimersByTimeAsync(5_000);
      await run.sendUpdate();
      expect(run.started).toHaveLength(1);
      expect(run.api.fetchDesktopSnapshot.mock.calls.length).toBeGreaterThan(lists);
      showWindow(true);
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(run.started).toHaveLength(2);
    } finally {
      run.stop();
    }
  });
});

describe("a session waiting on its node", () => {
  it("re-reads when the pairing changes and when the store changes, ahead of its backoff", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    const api = bridgeApi();
    const reads = [pendingError(), pendingError(), pendingError()];
    const visible = sessionSnapshot({
      sessionId: "s-1",
      nodeDid: NODE_DID,
      turnState: "running",
      latestRequestId: "r-1",
      liveCursor: null,
      timelineItems: [],
    });
    api.fetchSessionSnapshot.mockImplementation(async () => {
      const next = reads.shift();
      if (next) throw next;
      return visible;
    });
    const app = testApp({
      api,
      snapshot: running,
      selection: { nodeDid: NODE_DID, sessionId: "s-1" },
    });
    app.stores.chat.setState({
      localWorkflow: {
        kind: "awaitingObservation",
        nodeDid: NODE_DID,
        sessionId: "s-1",
        requestId: "r-1",
      },
    });
    let update: Listener | undefined;
    const stop = startClientObservation(
      app,
      vi.fn(async (listener) => {
        update = listener as Listener;
        return () => {};
      }),
    );
    const send = async (reason: string) => {
      void update?.({ reason });
      await vi.advanceTimersByTimeAsync(BURST_MS);
    };
    const phase = () => app.stores.session.getState().load.phase;
    try {
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(phase()).toBe("pending");
      expect(app.view.getState().loadingStatus).toMatchObject({
        phase: "loading",
        title: "Waiting for session update",
      });
      /* nothing reads before the first re-read of the backoff is due; the
         pairing change's read, a burst after it, lands just ahead of it */
      await vi.advanceTimersByTimeAsync(999 - BURST_MS);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(1);

      await send("health");
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(2);
      expect(phase()).toBe("pending");

      await send("store");
      await vi.advanceTimersByTimeAsync(0);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(3);
      expect(phase()).toBe("pending");

      await send("store");
      await vi.advanceTimersByTimeAsync(0);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(4);
      expect(phase()).toBe("loaded");

      await send("health");
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(4);
      /* a shown session is never read on a timer */
      await vi.advanceTimersByTimeAsync(120_000);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(4);
    } finally {
      stop();
    }
  });

  it("re-reads after a pairing change that lands while the first read is in flight", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    const api = bridgeApi();
    let land!: () => void;
    api.fetchSessionSnapshot
      .mockImplementationOnce(
        () =>
          new Promise((_resolve, reject) => {
            land = () => reject(pendingError());
          }),
      )
      .mockRejectedValueOnce(pendingError());
    const app = testApp({
      api,
      snapshot: running,
      selection: { nodeDid: NODE_DID, sessionId: "s-1" },
    });
    app.stores.chat.setState({
      localWorkflow: {
        kind: "awaitingObservation",
        nodeDid: NODE_DID,
        sessionId: "s-1",
        requestId: "r-1",
      },
    });
    let update: Listener | undefined;
    const stop = startClientObservation(
      app,
      vi.fn(async (listener) => {
        update = listener as Listener;
        return () => {};
      }),
    );
    try {
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(1);
      expect(app.stores.session.getState().load.phase).toBe("loading");
      void update?.({ reason: "health" });
      await vi.advanceTimersByTimeAsync(0);
      land();
      await vi.advanceTimersByTimeAsync(0);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(2);
      expect(app.stores.session.getState().load.phase).toBe("pending");
    } finally {
      stop();
    }
  });

  it.each([["projectionPending", "Waiting for session update"]] as const)(
    "re-reads %s within a bounded backoff, then offers retry",
    async (code, title) => {
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
      const api = bridgeApi();
      api.fetchSessionSnapshot.mockImplementation(async () => {
        throw new BridgeInvokeError({
          code,
          message: `the runtime reports ${code}`,
          retryable: true,
          endpoint: null,
        });
      });
      const app = testApp({
        api,
        snapshot: running,
        selection: { nodeDid: NODE_DID, sessionId: "s-1" },
      });
      app.stores.chat.setState({
        localWorkflow: {
          kind: "awaitingObservation",
          nodeDid: NODE_DID,
          sessionId: "s-1",
          requestId: "r-1",
        },
      });
      expect(app.trackedRequestId()).toBe("r-1");
      let update: Listener | undefined;
      const stop = startClientObservation(
        app,
        vi.fn(async (listener) => {
          update = listener as Listener;
          return () => {};
        }),
      );
      const status = () => app.view.getState().loadingStatus;
      try {
        await vi.advanceTimersByTimeAsync(BURST_MS);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(1);
        expect(status()).toMatchObject({
          title,
          action: null,
        });
        /* the runtime may catch up with no store notice: re-read at 1s, 2s,
         4s, 8s and 15s, each a burst later, then stop and name the action */
        for (const [gap, reads] of [
          [1_000, 2],
          [2_000, 3],
          [4_000, 4],
          [8_000, 5],
          [15_000, 6],
        ] as const) {
          await vi.advanceTimersByTimeAsync(gap + BURST_MS - 1);
          expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(reads - 1);
          await vi.advanceTimersByTimeAsync(1);
          expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(reads);
        }
        expect(app.stores.session.getState().load).toMatchObject({
          reread: false,
        });
        expect(status()).toMatchObject({
          title,
          action: "retryLocal",
        });
        await vi.advanceTimersByTimeAsync(120_000);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(6);

        /* a notice still reads, and starts a fresh streak */
        void update?.({ reason: "store" });
        await vi.advanceTimersByTimeAsync(BURST_MS);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(7);
        expect(status()).toMatchObject({ action: null });
        await vi.advanceTimersByTimeAsync(1_000 + BURST_MS);
        expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(8);
      } finally {
        stop();
      }
    },
  );

  it("shows the session that arrives on a re-read with no store notice", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    const api = bridgeApi();
    const visible = sessionSnapshot({
      sessionId: "s-1",
      nodeDid: NODE_DID,
      turnState: "running",
      latestRequestId: "r-1",
      liveCursor: null,
      timelineItems: [],
    });
    api.fetchSessionSnapshot
      .mockRejectedValueOnce(
        new BridgeInvokeError({
          code: "projectionPending",
          message: "selected request has not reached the session owner yet",
          retryable: true,
          endpoint: null,
        }),
      )
      .mockResolvedValue(visible);
    const app = testApp({
      api,
      snapshot: running,
      selection: { nodeDid: NODE_DID, sessionId: "s-1" },
    });
    const stop = startClientObservation(
      app,
      vi.fn(async () => () => {}),
    );
    try {
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(app.stores.session.getState().load.phase).toBe("pending");
      await vi.advanceTimersByTimeAsync(1_000 + BURST_MS);
      expect(app.stores.session.getState().load).toMatchObject({
        phase: "loaded",
        reread: false,
      });
      expect(app.stores.session.getState().session?.sessionId).toBe("s-1");
      expect(app.view.getState().loadingStatus).toBeNull();
      /* the shown request's tracking reads it once more; no timer follows */
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(3);
      await vi.advanceTimersByTimeAsync(120_000);
      expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(3);
    } finally {
      stop();
    }
  });
});

describe("Try again on a session that couldn't be read", () => {
  it("reads the session again, not only the node list", async () => {
    const api = {
      fetchDesktopSnapshot: vi.fn(async () => running),
      fetchSessionSnapshot: vi.fn().mockRejectedValueOnce(new Error("database busy")),
    };
    const app = testApp({
      api,
      snapshot: running,
      selection: { nodeDid: NODE_DID, sessionId: "s-1" },
    });
    await act(() => app.actions.refreshSession("s-1"));
    renderIn(app, <LoadingStatus />);
    expect(screen.getByText("Couldn’t load this session")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(api.fetchSessionSnapshot).toHaveBeenCalledTimes(2));
    expect(api.fetchDesktopSnapshot).toHaveBeenCalled();
  });
});

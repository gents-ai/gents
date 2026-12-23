import { afterEach, describe, expect, it, vi } from "vitest";
import {
  BridgeInvokeError,
  type DesktopClientSnapshot,
  type DesktopSessionSnapshot,
  type SessionRowsView,
} from "@source-inc/gents-desktop-client";
import { node, publish, publishSnapshot, testApp } from "./app-fixture";
import { deferred } from "./deferred";
import { sessionSnapshot, userMessage } from "./timeline-fixture";

const nodeDid = node().nodeDid;
const sessionId = "session-1";
const summary = { nodeDid, sessionId, requesterDid: null };
const granted = node({ sessions: [summary] });
const refused = { ...granted, runtimeConnection: "refused" };
const tip = sessionSnapshot({ sessionId, nodeDid });
const page: SessionRowsView = {
  sessionId,
  nodeDid,
  rows: [userMessage({ itemKey: "old", content: "old" })],
  coveredFrom: 1,
  coveredThrough: null,
  hasOlder: false,
  hasNewer: false,
  complete: true,
  unreadable: null,
  queryCount: 1,
};

function opening() {
  const full = deferred<DesktopSessionSnapshot>();
  const rows = deferred<SessionRowsView>();
  const reload = deferred();
  const fetchSessionSnapshot = vi.fn().mockResolvedValue(tip);
  const app = testApp({
    deployments: [granted],
    selection: { nodeDid, sessionId },
    api: {
      fetchSessionSnapshot,
      fetchSessionRows: () => rows.promise,
      reloadSession: () => reload.promise,
    },
  });
  const refresh = () => {
    fetchSessionSnapshot.mockReturnValueOnce(full.promise);
    return app.actions.refreshSession(sessionId);
  };
  return { app, refresh, full, rows, reload, fetchSessionSnapshot };
}

type App = ReturnType<typeof testApp>;
const withdrawals: [string, (app: App) => void][] = [
  ["runtime refusal", (app) => publish(app, [refused])],
  ["node removal", (app) => publish(app, [])],
  [
    "operator withdrawal",
    (app) => publish(app, [{ ...granted, operatorAccess: false }]),
  ],
  [
    "client change",
    (app) => {
      const snapshot = app.stores.client.getState().snapshot!;
      publishSnapshot(app, {
        ...snapshot,
        client: { ...snapshot.client!, clientDid: "other" },
      });
    },
  ],
  [
    "requester change through an omitted list entry",
    (app) => {
      publish(app, [node()]);
      publish(app, [node({ sessions: [{ ...summary, requesterDid: "other" }] })]);
    },
  ],
  [
    "unreadable session",
    (app) =>
      publish(app, [node({ sessions: [{ ...summary, unreadableReason: "denied" }] })]),
  ],
];

describe("selected reads across fleet publications", () => {
  afterEach(() => vi.useRealTimers());

  it.each(withdrawals)(
    "rejects a cold read and its preview across %s and regrant",
    async (_, withdraw) => {
      const { app, refresh, full, rows } = opening();
      const { actions, stores } = app;
      actions.followSessionReads(() => {});
      const pending = refresh();
      withdraw(app);
      publish(app, [granted]);
      rows.resolve(page);
      await rows.promise;
      expect.soft(stores.session.getState().preview).toBeNull();
      full.resolve(tip);
      expect.soft(await pending).toBeNull();
      expect
        .soft(stores.session.getState())
        .toMatchObject({ session: null, load: { phase: "failed", reread: false } });
      actions.selectSession("other");
      actions.selectSession(sessionId);
      actions.selectionMoved();
      expect.soft(stores.session.getState().session).toBeNull();
      expect(await actions.refreshSession(sessionId)).toBe(tip);
    },
  );

  it("never publishes the late success after a refusal, even transiently", async () => {
    vi.useFakeTimers({ toFake: ["performance", "setTimeout", "clearTimeout"] });
    const { app, refresh, full } = opening();
    const writes: number[] = [];
    app.stores.session.subscribe(({ session }) => {
      if (session) writes.push(performance.now());
    });
    const pending = refresh();
    await vi.advanceTimersByTimeAsync(170);
    publish(app, [refused]);
    await vi.advanceTimersByTimeAsync(1950);
    full.resolve(tip);
    await pending;
    expect(writes).toEqual([]);
  });

  it("does not carry terminal feedback or revision order across a regrant", async () => {
    const { app, refresh, full, fetchSessionSnapshot } = opening();
    const running = sessionSnapshot({
      nodeDid,
      sessionId,
      latestRequestId: "turn",
      latestRequestDocId: "turn-doc",
      turnState: "running",
      projectionRevision: { storeVersion: 9, provenanceVersion: 4 },
    });
    fetchSessionSnapshot.mockResolvedValueOnce(running);
    await app.actions.refreshSession(sessionId);
    // An older terminal fact can settle this turn without rolling its tip back.
    fetchSessionSnapshot.mockResolvedValueOnce({
      ...running,
      turnState: "completed",
      projectionRevision: { storeVersion: 8, provenanceVersion: 3 },
    });
    expect(await app.actions.refreshSession(sessionId)).toMatchObject({
      turnState: "completed",
      projectionRevision: running.projectionRevision,
    });
    const pending = refresh();
    publish(app, [refused]);
    publish(app, [granted]);
    const fresh = {
      ...running,
      projectionRevision: { storeVersion: 1, provenanceVersion: 1 },
    };
    fetchSessionSnapshot.mockResolvedValueOnce(fresh);
    expect(await app.actions.refreshSession(sessionId)).toMatchObject(fresh);
    full.resolve({ ...running, turnState: "completed" });
    expect(await pending).toBeNull();
    expect(app.stores.session.getState().session).toMatchObject(fresh);
  });

  it("drops an already drawn preview on withdrawal", async () => {
    const { app, refresh, full, rows } = opening();
    app.actions.followSessionReads(() => {});
    const pending = refresh();
    rows.resolve(page);
    await rows.promise;
    expect(app.stores.session.getState().preview).toBe(page);
    publish(app, [refused]);
    expect(app.stores.session.getState().preview).toBeNull();
    full.resolve(tip);
    await pending;
  });

  it("does not let a page or reload cross a regrant even with a fresh tip", async () => {
    const { app, rows, reload, fetchSessionSnapshot } = opening();
    await app.actions.refreshSession(sessionId);
    const older = app.actions.loadSessionRows({ kind: "before", sequence: 4 });
    const hydration = app.actions.reloadSession(sessionId);
    publish(app, [refused]);
    expect.soft(app.stores.session.getState().session).toBeNull();
    publish(app, [granted]);
    await app.actions.refreshSession(sessionId);
    rows.resolve(page);
    reload.resolve();
    expect.soft(await older).toBeNull();
    expect.soft(await hydration).toBeNull();
    expect(fetchSessionSnapshot).toHaveBeenCalledTimes(2);
  });

  it("keeps a history denial closed against a pending refresh", async () => {
    const { app, rows, refresh, full } = opening();
    await app.actions.refreshSession(sessionId);
    const pending = refresh();
    const older = app.actions.loadSessionRows({ kind: "before", sequence: 4 });
    const denied = new BridgeInvokeError({
      code: "permissionDenied",
      message: "denied",
      endpoint: null,
      retryable: false,
    });
    rows.reject(denied);
    await expect(older).rejects.toBe(denied);
    full.resolve(tip);
    expect(await pending).toBeNull();
    expect(app.stores.session.getState().session).toBeNull();
  });

  it("accepts a null requester across loading, outage, omission and unrelated withdrawals", async () => {
    const { app, refresh, full } = opening();
    const pending = refresh();
    publishSnapshot(app, { bootstrap: {}, client: null } as DesktopClientSnapshot);
    publish(app, [node({ runtimeConnection: "disconnected" })]);
    publish(app, [node({ runtimeConnection: "connecting" })]);
    publish(app, [granted, { ...refused, nodeDid: "other" }]);
    full.resolve(tip);
    expect(await pending).toBe(tip);
  });

  it("does not send requests under an explicit refusal or another selection", async () => {
    const { app, fetchSessionSnapshot } = opening();
    publish(app, [refused]);
    expect(await app.actions.refreshSession(sessionId)).toBeNull();
    publish(app, [granted]);
    expect(await app.actions.refreshSession(sessionId, "other-node")).toBeNull();
    expect(await app.actions.refreshSession("other-session")).toBeNull();
    expect(fetchSessionSnapshot).not.toHaveBeenCalled();
    expect(await app.actions.refreshSession(sessionId)).toBe(tip);
  });

  it.each([false, true])(
    "retires the held copy behind an uncached listed selection (return: %s)",
    async (back) => {
      const { app, refresh, full, fetchSessionSnapshot } = opening();
      const other = { ...summary, sessionId: "other" };
      const fleet = (requesterDid: string | null) =>
        publish(app, [node({ sessions: [{ ...summary, requesterDid }, other] })]);
      fleet(null);
      fetchSessionSnapshot.mockResolvedValueOnce({
        ...tip,
        turnState: "running",
        latestRequestId: "old-turn",
      });
      await app.actions.refreshSession(sessionId);
      app.actions.selectSession(other.sessionId);
      app.actions.selectionMoved();
      const pending = deferred<DesktopSessionSnapshot>();
      fetchSessionSnapshot.mockReturnValueOnce(pending.promise);
      const read = app.actions.refreshSession(other.sessionId);
      fleet("another");
      if (back) {
        app.actions.selectSession(sessionId);
        app.actions.selectionMoved();
        const fresh = refresh();
        expect.soft(app.stores.session.getState().session).toBeNull();
        full.resolve(tip);
        await fresh;
      }
      const next = sessionSnapshot(other);
      pending.resolve(next);
      expect(await read).toBe(back ? null : next);
      expect(app.stores.session.getState().session).toBe(back ? tip : next);
    },
  );

  it.each(["regrant", "navigation", "same selection"])(
    "binds a deferred Steer to the queue read and selection that started it: %s",
    async (route) => {
      const owner = { nodeDid, sessionId, requestId: "turn", requestDocId: "doc" };
      const running = sessionSnapshot({
        nodeDid,
        sessionId,
        turnState: "running",
        latestRequestId: owner.requestId,
        latestRequestDocId: owner.requestDocId,
      });
      const listed = {
        ...running,
        pendingQueue: [
          {
            requestId: "queued",
            requestDocId: "queued-doc",
            content: "message",
            editable: true,
            steerable: true,
            editGroup: "group",
          },
        ],
      };
      const read = deferred<DesktopSessionSnapshot>();
      const steerPendingMessage = vi.fn();
      const fetchSessionSnapshot = vi.fn().mockResolvedValue(listed);
      const app = testApp({
        session: running,
        deployments: [granted],
        api: { fetchSessionSnapshot, steerPendingMessage },
      });
      fetchSessionSnapshot.mockReturnValueOnce(read.promise);
      const steer = app.actions.steerSentMessage(owner, "queued");
      expect(fetchSessionSnapshot).toHaveBeenCalledOnce();
      if (route === "regrant") {
        publish(app, [refused]);
        publish(app, [granted]);
        await app.actions.refreshSession(sessionId);
      } else if (route === "navigation") {
        app.actions.selectSession("other");
        app.actions.selectSession(sessionId);
      }
      read.resolve(listed);
      await steer;
      expect(steerPendingMessage).toHaveBeenCalledTimes(
        route === "same selection" ? 1 : 0,
      );
    },
  );

  it("keeps another selection's reads when the old requester changes", async () => {
    const { app, refresh, full, fetchSessionSnapshot } = opening();
    await app.actions.refreshSession(sessionId);
    app.actions.selectSession("other");
    app.actions.selectionMoved();
    const other = sessionSnapshot({ sessionId: "other", nodeDid });
    fetchSessionSnapshot.mockResolvedValueOnce(other);
    const pending = app.actions.refreshSession("other");
    publish(app, [node({ sessions: [{ ...summary, requesterDid: "new" }] })]);
    expect(await pending).toBe(other);
    app.actions.selectSession(sessionId);
    app.actions.selectionMoved();
    expect(app.stores.session.getState().session).not.toBe(tip);
    const next = refresh();
    full.resolve(tip);
    expect(await next).toBe(tip);
  });

  it("a full read denial fences pending pages and reloads", async () => {
    const { app, rows, reload, refresh, full, fetchSessionSnapshot } = opening();
    await app.actions.refreshSession(sessionId);
    const older = app.actions.loadSessionRows({ kind: "before", sequence: 4 });
    const hydration = app.actions.reloadSession(sessionId);
    const pending = refresh();
    full.reject(
      new BridgeInvokeError({
        code: "permissionDenied",
        message: "denied",
        endpoint: null,
        retryable: false,
      }),
    );
    await pending;
    rows.resolve(page);
    reload.resolve();
    expect(await older).toBeNull();
    expect(await hydration).toBeNull();
    expect(app.stores.session.getState().session).toBeNull();
    expect(fetchSessionSnapshot).toHaveBeenCalledTimes(2);
  });

  it("rejects same-session replies from another node", async () => {
    const { app, refresh, full, rows } = opening();
    app.actions.followSessionReads(() => {});
    const pending = refresh();
    rows.resolve({ ...page, nodeDid: "other" });
    await rows.promise;
    expect.soft(app.stores.session.getState().preview).toBeNull();
    full.resolve({ ...tip, nodeDid: "other" });
    expect(await pending).toBeNull();
    expect(app.stores.session.getState().session).toBeNull();
  });
});

import { useLayoutEffect } from "react";
import { act, renderHook, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type {
  DesktopSessionSnapshot,
  CausedCallView,
  DesktopSessionProvenanceRequest,
  LinkedSessionView,
  RenderedTimelineItem,
  RenderedToolCallView,
  RequestLifecycleState,
  SessionProvenanceView,
} from "@source-inc/gents-desktop-client";
import type { DesktopApiAdapter } from "@source-inc/gents-desktop-client";
import type { DesktopApp } from "../src/hooks/desktopApp";
import { node, publish, testApp, withApp } from "./app-fixture";

import { workersOf, useSessionProvenance, useWorkers } from "../src/ui/screens/workers";
import { workerNow } from "../src/ui/screens/WorkerStep";
import { writeSession } from "../src/hooks/sessionStore";

const AGENT = "did:key:parent";
const PERSON = "did:key:person";
const call = (
  requestId: string,
  toolCallId: string,
  statusKind = "success",
  action: "start" | "message" = "start",
): RenderedToolCallView =>
  ({
    itemKey: `item-${toolCallId}`,
    toolName: "agent",
    toolCallId,
    statusKind,
    requestId,
    awaitMode: "background",
    presentation: {
      kind: "agent",
      action,
      name: "crew-explorer",
      sessionId: null,
      description: "explore",
      output: null,
    },
  }) as unknown as RenderedToolCallView;

const group = (...tools: RenderedToolCallView[]): RenderedTimelineItem =>
  ({
    kind: "toolGroup",
    itemKey: `group-${tools[0]?.itemKey}`,
    messageSequence: null,
    tools,
  }) as RenderedTimelineItem;

const caused = (
  requestId: string,
  sessionId: string,
  lifecycleState: RequestLifecycleState,
  byRequest: string,
  byToolCall: string,
  nodeDid = AGENT,
): CausedCallView => ({
  requestId: byRequest,
  toolCallId: byToolCall,
  caused: {
    requestId,
    nodeDid,
    sessionId,
    requesterDid: null,
    lifecycleState,
    createdAt: null,
  },
});

const link = (sessionId: string): LinkedSessionView => ({
  nodeDid: AGENT,
  sessionId,
  requesterDid: null,
  causeRequestDocId: "doc-req-1",
});

const view = (
  calls: CausedCallView[],
  started: string[] = calls.map((c) => c.caused.sessionId),
): SessionProvenanceView => ({
  sessionId: "parent-session",
  startedBy: null,
  started: started.map(link),
  sent: [],
  received: [],
  senders: [],
  calls,
});

const nodeListing = (sessions: unknown[]) => [node({ nodeDid: AGENT, sessions })];

const apps = new WeakMap<RenderedTimelineItem[], Map<string, DesktopApp>>();
function appFor(
  api: object,
  timelineItems: RenderedTimelineItem[],
  {
    sessionId = "parent-session",
    sessions = null as unknown[] | null,
  }: { sessionId?: string; sessions?: unknown[] | null } = {},
): DesktopApp {
  const bySession = apps.get(timelineItems) ?? new Map<string, DesktopApp>();
  apps.set(timelineItems, bySession);
  const deployments = nodeListing(
    sessions ?? [{ nodeDid: AGENT, sessionId, requesterDid: PERSON }],
  );
  const known = bySession.get(sessionId);
  if (known) {
    publish(known, deployments);
    return known;
  }
  const app = testApp({
    api,
    deployments,
    session: { sessionId, timelineItems } as unknown as DesktopSessionSnapshot,
    selection: { nodeDid: AGENT, sessionId },
  });
  bySession.set(sessionId, app);
  return app;
}

function apiWith(
  provenance: (
    request: DesktopSessionProvenanceRequest,
  ) => Promise<SessionProvenanceView>,
) {
  return {
    sessionProvenance: vi.fn(provenance),
    fetchOperationsSnapshot: vi.fn().mockResolvedValue({ backgroundedTools: [] }),
  } as unknown as DesktopApiAdapter & {
    sessionProvenance: ReturnType<typeof vi.fn>;
    fetchOperationsSnapshot: ReturnType<typeof vi.fn>;
  };
}

function useBoth() {
  return useWorkers(useSessionProvenance());
}

function renderWorkers(app: DesktopApp) {
  return renderHook(() => useBoth(), { wrapper: withApp(app) });
}

describe("agents of a session", () => {
  it("are the lineage owner's started sessions, matched to summaries by full scope", () => {
    const all = workersOf(view([], ["session-a"]), [
      {
        nodeDid: AGENT,
        sessionId: "session-a",
        requesterDid: null,
        title: "Explorer",
      },
      { nodeDid: AGENT, sessionId: "session-a", requesterDid: PERSON, title: "Other" },
    ] as never);
    expect(all.map((s) => s.sessionId)).toEqual(["session-a"]);
    expect(all[0]!.summary?.title).toBe("Explorer");
  });

  it("joins each call to the request it caused, worker or not", async () => {
    const started = caused("r-done", "session-done", "completed", "req-1", "call-done");
    const messaged = caused("r-m", "session-old", "processing", "req-1", "call-m");
    const api = apiWith(async () => view([started, messaged], ["session-done"]));
    const start = call("req-1", "call-done");
    const message = call("req-1", "call-m", "running", "message");
    const { result } = renderWorkers(appFor(api, [group(start, message)]));

    await waitFor(() => expect(result.current.byToolCall(start)).toBeTruthy());
    const reachedStart = result.current.byToolCall(start)!;
    expect(reachedStart.request.requestId).toBe("r-done");
    expect(reachedStart.worker?.sessionId).toBe("session-done");
    expect(workerNow(start, reachedStart, Date.now())).toEqual({
      tone: "done",
      text: "finished",
    });

    const reachedMessage = result.current.byToolCall(message)!;
    expect(reachedMessage.request.sessionId).toBe("session-old");
    expect(
      reachedMessage.worker,
      "a messaged session is not a started session",
    ).toBeNull();
    expect(result.current.all.map((s) => s.sessionId)).toEqual(["session-done"]);
  });

  it("asks for the session's exact scope, requester included", async () => {
    const api = apiWith(async () => view([]));
    renderWorkers(appFor(api, [group(call("req-1", "call-1"))]));
    await waitFor(() =>
      expect(api.sessionProvenance).toHaveBeenCalledWith({
        sessionId: "parent-session",
        nodeDid: AGENT,
        requesterDid: PERSON,
      }),
    );
  });

  it("does not ask while the session's scope is unknown", async () => {
    const api = apiWith(async () => view([]));
    renderWorkers(appFor(api, [group(call("req-1", "call-1"))], { sessions: [] }));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(api.sessionProvenance).not.toHaveBeenCalled();
  });

  it("does not ask while two listed scopes share the session's label", async () => {
    const api = apiWith(async () => view([]));
    renderWorkers(
      appFor(api, [group(call("req-1", "call-1"))], {
        sessions: [
          { nodeDid: AGENT, sessionId: "parent-session", requesterDid: PERSON },
          { nodeDid: AGENT, sessionId: "parent-session", requesterDid: null },
        ],
      }),
    );
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(api.sessionProvenance).not.toHaveBeenCalled();
  });

  it("never makes a steering message into a started session a start", async () => {
    const steer = caused("r-steer", "session-a", "processing", "req-2", "call-steer");
    const api = apiWith(async () => view([steer], ["session-a"]));
    const message = call("req-2", "call-steer", "running", "message");
    const { result } = renderWorkers(appFor(api, [group(message)]));
    await waitFor(() => expect(result.current.byToolCall(message)).toBeTruthy());
    expect(result.current.byToolCall(message)!.worker?.sessionId).toBe("session-a");
    expect(message.presentation.kind === "agent" && message.presentation.action).toBe(
      "message",
    );
  });

  it("joins a call only through the lineage, never through a summary's latest request", async () => {
    const api = apiWith(async () => view([]));
    const unknown = call("req-1", "call-unknown", "running");
    const app = appFor(api, [group(unknown)], {
      sessions: [
        { nodeDid: AGENT, sessionId: "parent-session", requesterDid: PERSON },
        {
          nodeDid: AGENT,
          sessionId: "unrelated-session",
          latestRequestId: "call-unknown",
        },
      ],
    });
    const { result } = renderWorkers(app);
    await waitFor(() => expect(result.current.loaded).toBe(true));
    expect(result.current.byToolCall(unknown)).toBeNull();
  });

  it("does not join a call from another request with the same call id", async () => {
    const api = apiWith(async () =>
      view([caused("r-1", "session-1", "completed", "req-1", "call-1")]),
    );
    const other = call("req-2", "call-1");
    const { result } = renderWorkers(appFor(api, [group(other)]));
    await waitFor(() => expect(result.current.loaded).toBe(true));
    expect(result.current.byToolCall(other)).toBeNull();
  });

  it("does not keep another session's provenance for the render that switches", async () => {
    const api = apiWith(async () =>
      view([caused("r-a", "session-a", "completed", "req-1", "call-a")]),
    );
    const items = [group(call("req-1", "call-a"))];
    const app = appFor(api, items, { sessionId: "session-x" });
    const { result } = renderWorkers(app);
    await waitFor(() => expect(result.current.all).toHaveLength(1));
    api.sessionProvenance.mockImplementationOnce(() => new Promise(() => {}));
    act(() => {
      publish(
        app,
        nodeListing([{ nodeDid: AGENT, sessionId: "session-y", requesterDid: PERSON }]),
      );
      app.stores.selection.setState({ sessionId: "session-y" });
      writeSession(app.stores.session, {
        sessionId: "session-y",
        timelineItems: items,
      } as unknown as DesktopSessionSnapshot);
    });
    expect(result.current.all).toHaveLength(0);
  });
});

describe("the provenance owner", () => {
  it("asks once for every screen showing the session, and afresh after they all leave", async () => {
    const api = apiWith(async () => view([]));
    const app = appFor(api, [group(call("req-1", "call-1"))]);
    const first = app.actions.watchSessionProvenance();
    const second = app.actions.watchSessionProvenance();
    await waitFor(() => expect(app.stores.provenance.getState().shown).not.toBeNull());
    expect(api.sessionProvenance).toHaveBeenCalledTimes(1);

    first();
    second();
    const again = app.actions.watchSessionProvenance();
    expect(app.stores.provenance.getState().shown).not.toBeNull();
    await waitFor(() => expect(api.sessionProvenance).toHaveBeenCalledTimes(2));
    again();
  });
});

describe("agent lineage freshness", () => {
  it("asks again only when a session its lineage names, or a new child, changes", async () => {
    const api = apiWith(async () =>
      view([caused("r-1", "session-1", "processing", "req-1", "call-1")]),
    );
    const tool = call("req-1", "call-1", "success");
    const own = { nodeDid: AGENT, sessionId: "parent-session", requesterDid: PERSON };
    const child = { nodeDid: AGENT, sessionId: "session-1", turnState: "running" };
    const app = appFor(api, [group(tool)], { sessions: [own, child] });
    const { result } = renderWorkers(app);
    await waitFor(() => expect(result.current.byToolCall(tool)).toBeTruthy());
    await act(async () => {});
    expect(
      api.sessionProvenance,
      "a lineage that names a listed session is not itself a change",
    ).toHaveBeenCalledTimes(1);

    for (const turnState of ["running", "completed"])
      act(() =>
        publish(app, nodeListing([own, child, { sessionId: "unrelated", turnState }])),
      );
    await act(async () => {});
    expect(api.sessionProvenance, "an unrelated session").toHaveBeenCalledTimes(1);

    const done = { ...child, turnState: "completed" };
    act(() => publish(app, nodeListing([own, done, { sessionId: "unrelated" }])));
    await waitFor(() => expect(api.sessionProvenance).toHaveBeenCalledTimes(2));

    act(() =>
      publish(
        app,
        nodeListing([
          own,
          done,
          { sessionId: "unrelated" },
          {
            sessionId: "new-child",
            turnState: "running",
            startedBy: { ...link("parent-session"), requesterDid: PERSON },
          },
        ]),
      ),
    );
    await waitFor(() => expect(api.sessionProvenance).toHaveBeenCalledTimes(3));
  });

  it("asks again when a session its lineage names changes and keeps the last view on a failed ask", async () => {
    let state: RequestLifecycleState = "processing";
    const api = apiWith(async () =>
      view([caused("r-1", "session-1", state, "req-1", "call-1")]),
    );
    const tool = call("req-1", "call-1", "success");
    const items = [group(tool)];
    const own = { nodeDid: AGENT, sessionId: "parent-session", requesterDid: PERSON };
    const app = appFor(api, items, { sessions: [own] });
    const { result } = renderWorkers(app);
    await waitFor(() =>
      expect(result.current.byToolCall(tool)?.request.lifecycleState).toBe(
        "processing",
      ),
    );

    api.sessionProvenance.mockRejectedValueOnce(new Error("bridge busy"));
    act(() =>
      publish(
        app,
        nodeListing([own, { sessionId: "session-1", turnState: "running" }]),
      ),
    );
    await waitFor(() => expect(api.sessionProvenance).toHaveBeenCalledTimes(2));
    expect(result.current.byToolCall(tool)?.request.lifecycleState).toBe("processing");

    state = "completed";
    act(() =>
      publish(
        app,
        nodeListing([own, { sessionId: "session-1", turnState: "completed" }]),
      ),
    );
    await waitFor(() =>
      expect(result.current.byToolCall(tool)?.request.lifecycleState).toBe("completed"),
    );
  });

  it("asks again when remote lineage inputs change, with no timer of its own", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      let state: RequestLifecycleState = "processing";
      const api = apiWith(async () =>
        view([
          caused(
            "r-remote",
            "session-remote",
            state,
            "req-1",
            "call-1",
            "did:key:remote",
          ),
        ]),
      );
      const tool = call("req-1", "call-1", "success");
      const items = [group(tool)];
      const app = appFor(api, items);
      const observe = (storeVersion: number) =>
        writeSession(app.stores.session, (session) =>
          session
            ? {
                ...session,
                projectionRevision: { storeVersion, provenanceVersion: storeVersion },
              }
            : session,
        );
      observe(1);
      const { result } = renderWorkers(app);
      await waitFor(() => expect(api.sessionProvenance).toHaveBeenCalledTimes(1));
      await vi.advanceTimersByTimeAsync(60_000);
      expect(api.sessionProvenance).toHaveBeenCalledTimes(1);

      state = "completed";
      act(() => observe(2));
      await waitFor(() =>
        expect(result.current.byToolCall(tool)?.request.lifecycleState).toBe(
          "completed",
        ),
      );
    } finally {
      vi.useRealTimers();
    }
  });

  it.each(["pending", "empty", "completed"])(
    "discovers new remote lineage after an initially %s read",
    async (initial) => {
      let finishFirst!: (value: SessionProvenanceView) => void;
      let reads = 0;
      const api = apiWith(() => {
        if (++reads === 1)
          return new Promise((resolve) => {
            finishFirst = resolve;
          });
        return Promise.resolve(
          view([
            caused(
              "new-child",
              "remote-session",
              "completed",
              "req-1",
              "call-1",
              "did:key:remote",
            ),
          ]),
        );
      });
      const tool = call("req-1", "call-1", "success");
      const app = appFor(api, [group(tool)]);
      const observe = (version: number) =>
        writeSession(app.stores.session, (session) =>
          session
            ? {
                ...session,
                projectionRevision: {
                  storeVersion: version,
                  provenanceVersion: version,
                },
              }
            : session,
        );
      observe(1);
      const { result } = renderWorkers(app);
      await waitFor(() => expect(api.sessionProvenance).toHaveBeenCalledTimes(1));
      if (initial !== "pending") {
        await act(async () =>
          finishFirst(
            view(
              initial === "empty"
                ? []
                : [caused("old-child", "old-session", "completed", "req-1", "call-1")],
            ),
          ),
        );
      }
      act(() => observe(2));
      if (initial === "pending") await act(async () => finishFirst(view([])));
      await waitFor(() =>
        expect(result.current.byToolCall(tool)?.request.requestId).toBe("new-child"),
      );
      expect(api.sessionProvenance).toHaveBeenCalledTimes(2);
    },
  );

  it("shows a lineage read that took longer than the stream moved", async () => {
    const held: ((value: SessionProvenanceView) => void)[] = [];
    const api = apiWith(async () =>
      held.length === 0 && api.sessionProvenance.mock.calls.length === 1
        ? view([caused("r-1", "session-1", "processing", "req-1", "call-1")])
        : new Promise((resolve) => held.push(resolve)),
    );
    const tool = call("req-1", "call-1", "success");
    const app = appFor(api, [group(tool)]);
    const observe = (storeVersion: number) =>
      writeSession(app.stores.session, (session) =>
        session
          ? {
              ...session,
              projectionRevision: { storeVersion, provenanceVersion: storeVersion },
            }
          : session,
      );
    observe(1);
    const { result } = renderWorkers(app);
    await waitFor(() =>
      expect(result.current.byToolCall(tool)?.request.lifecycleState).toBe(
        "processing",
      ),
    );

    act(() => observe(2));
    await waitFor(() => expect(held).toHaveLength(1));
    act(() => observe(3));
    await act(async () =>
      held[0]!(view([caused("r-1", "session-1", "processing", "req-1", "call-1")])),
    );
    await waitFor(() => expect(held).toHaveLength(2));
    await act(async () =>
      held[1]!(view([caused("r-1", "session-1", "completed", "req-1", "call-1")])),
    );
    expect(result.current.byToolCall(tool)?.request.lifecycleState).toBe("completed");
    expect(api.sessionProvenance).toHaveBeenCalledTimes(3);
  });

  it.each<RequestLifecycleState>(["processing", "completed"])(
    "does not reread %s lineage for parent chunks, and observes a remote completion",
    async (initial) => {
      let lifecycle = initial;
      const api = apiWith(async () =>
        view([
          caused(
            "r-1",
            "session-remote",
            lifecycle,
            "req-1",
            "call-1",
            "did:key:remote",
          ),
        ]),
      );
      const tool = call("req-1", "call-1", "success");
      const toolRow = group(tool);
      const app = appFor(api, [toolRow]);
      const stream = (storeVersion: number, provenanceVersion = 1) =>
        writeSession(app.stores.session, (session) =>
          session
            ? {
                ...session,
                timelineItems: [
                  toolRow,
                  {
                    kind: "liveAssistant",
                    itemKey: "live",
                    content: `chunk ${storeVersion}`,
                    reasoning: null,
                  } as RenderedTimelineItem,
                ],
                projectionRevision: { storeVersion, provenanceVersion },
              }
            : session,
        );
      stream(1);
      const { result } = renderWorkers(app);
      await waitFor(() =>
        expect(result.current.byToolCall(tool)?.request.lifecycleState).toBe(initial),
      );
      for (let version = 2; version <= 50; version += 1) {
        act(() => stream(version));
        await act(async () => {});
      }
      expect(api.sessionProvenance).toHaveBeenCalledTimes(1);

      if (initial === "processing") {
        lifecycle = "completed";
        act(() => stream(51, 2));
        await waitFor(() =>
          expect(result.current.byToolCall(tool)?.request.lifecycleState).toBe(
            "completed",
          ),
        );
        expect(api.sessionProvenance).toHaveBeenCalledTimes(2);
      }
    },
  );

  it("asks for operations facts only when the transcript has a background process", async () => {
    const api = apiWith(async () => view([]));
    renderWorkers(appFor(api, [group(call("req-1", "call-1"))]));
    await waitFor(() => expect(api.sessionProvenance).toHaveBeenCalled());
    expect(api.fetchOperationsSnapshot).not.toHaveBeenCalled();

    const process = {
      ...call("req-1", "call-p"),
      toolName: "process",
      presentation: { kind: "process", action: "spawn", target: "bash" },
    } as unknown as RenderedToolCallView;
    renderWorkers(appFor(api, [group(process)]));
    await waitFor(() => expect(api.fetchOperationsSnapshot).toHaveBeenCalled());
  });

  it("drops operations facts in the frame the last background process leaves", async () => {
    const process = {
      ...call("req-1", "call-p"),
      toolName: "process",
      presentation: { kind: "process", action: "spawn", target: "bash" },
    } as unknown as RenderedToolCallView;
    const api = apiWith(async () => view([]));
    api.fetchOperationsSnapshot.mockResolvedValue({
      backgroundedTools: [{ requestId: "req-1", toolCallId: "call-p" }],
    });
    const app = appFor(api, [group(process)]);
    const frames: boolean[] = [];
    const { result } = renderHook(
      () => {
        const workers = useBoth();
        useLayoutEffect(() => {
          frames.push(workers.background(process) !== null);
        });
        return workers;
      },
      { wrapper: withApp(app) },
    );
    await waitFor(() => expect(result.current.background(process)).not.toBeNull());
    frames.length = 0;
    act(() =>
      writeSession(app.stores.session, (session) =>
        session
          ? { ...session, timelineItems: [group(call("req-1", "call-1"))] }
          : session,
      ),
    );
    expect(frames).toEqual([false]);
  });

  it("answers a background process that returns from its own read, not the one before it", async () => {
    const process = {
      ...call("req-1", "call-p"),
      toolName: "process",
      presentation: { kind: "process", action: "spawn", target: "bash" },
    } as unknown as RenderedToolCallView;
    const snapshot = {
      backgroundedTools: [{ requestId: "req-1", toolCallId: "call-p" }],
    };
    const api = apiWith(async () => view([]));
    api.fetchOperationsSnapshot.mockResolvedValueOnce(snapshot);
    const app = appFor(api, [group(process)]);
    const frames: boolean[] = [];
    const { result } = renderHook(
      () => {
        const workers = useBoth();
        useLayoutEffect(() => {
          frames.push(workers.background(process) !== null);
        });
        return workers;
      },
      { wrapper: withApp(app) },
    );
    await waitFor(() => expect(result.current.background(process)).not.toBeNull());
    const show = (tool: RenderedToolCallView) =>
      act(() =>
        writeSession(app.stores.session, (session) =>
          session ? { ...session, timelineItems: [group(tool)] } : session,
        ),
      );
    show(call("req-1", "call-1"));
    /* the process is back, and its read has not landed */
    let land: (value: typeof snapshot) => void = () => {};
    api.fetchOperationsSnapshot.mockReturnValueOnce(
      new Promise((resolve) => (land = resolve)),
    );
    frames.length = 0;
    show(process);
    await waitFor(() => expect(api.fetchOperationsSnapshot).toHaveBeenCalledTimes(2));
    expect(frames.length).toBeGreaterThan(0);
    expect(frames).not.toContain(true);

    await act(async () => land(snapshot));
    expect(result.current.background(process)).not.toBeNull();
  });
});

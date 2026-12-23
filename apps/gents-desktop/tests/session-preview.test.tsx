import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MemoryNavProvider } from "@gents/shell";
import type {
  RenderedToolCallView,
  SessionRowsView,
} from "@source-inc/gents-desktop-client";
import { BridgeInvokeError, sessionGoalReadOf } from "@source-inc/gents-desktop-client";

import { startClientObservation } from "../src/hooks/clientObservation";
import { BURST_MS } from "../src/hooks/projectionController";
import { waitingRereadDelay } from "../src/hooks/sessionReads";

import {
  writeSessionLoad,
  writeSessionPreview,
  writeSessionRead,
} from "../src/hooks/sessionStore";
import { SessionScreen } from "../src/ui/screens/SessionScreen";
import { sessionViews } from "../src/ui/app/sessionViews";
import { node, testApp, withApp } from "./app-fixture";
import {
  assistantMessage,
  sessionContext,
  sessionSnapshot,
  userMessage,
} from "./timeline-fixture";

vi.mock("../src/ui/screens/BehaviorPicker", () => ({
  AgentPicker: () => <button type="button">Agent</button>,
}));

beforeEach(() => {
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
});
afterEach(cleanup);

const NODE = node().nodeDid;
const SESSION = "session-cold";

const edited = {
  itemKey: "tool-2",
  toolName: "edit",
  statusKind: "success",
  requestId: "request-1",
  toolCallDocId: "call-2",
  reconstruction: { state: "ready" },
  presentation: {
    kind: "fileEdit",
    operation: "edit",
    path: "/work/plan.md",
    applied: true,
    created: false,
    replacementsApplied: 1,
    diff: [{ kind: "added", text: "+ next" }],
    fallbackOutput: null,
  },
} as unknown as RenderedToolCallView;

const rows = [
  userMessage({ itemKey: "user-1", sequence: 1, content: "Where were we?" }),
  {
    kind: "toolGroup" as const,
    itemKey: "group-2",
    messageSequence: 2,
    tools: [edited],
  },
  assistantMessage({ itemKey: "assistant-3", sequence: 3, content: "On the plan." }),
];

const preview: SessionRowsView = {
  sessionId: SESSION,
  nodeDid: NODE,
  rows,
  coveredFrom: 1,
  coveredThrough: 2,
  hasOlder: false,
  hasNewer: false,
  complete: true,
  unreadable: null,
  queryCount: 1,
};

const loading = {
  sessionId: SESSION,
  nodeDid: NODE,
  found: null,
  error: null,
  reread: true,
} as const;

function show(api: object = {}) {
  const app = testApp({
    api: {
      ...api,
      sessionProvenance: vi.fn().mockResolvedValue(null),
      fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
    },
    deployments: [
      node({
        sessions: [{ sessionId: SESSION, nodeDid: NODE, title: "The plan" }],
      }),
    ],
    selection: { nodeDid: NODE, sessionId: SESSION },
  });
  writeSessionLoad(app.stores.session, { phase: "loading", ...loading });
  writeSessionPreview(app.stores.session, preview);
  render(
    <MemoryNavProvider initial={{ name: "session", sessionId: SESSION }}>
      <SessionScreen />
    </MemoryNavProvider>,
    { wrapper: withApp(app) },
  );
  return app;
}

describe("a cold session open", () => {
  it("draws its newest rows with the loading status and nothing that acts on the session", () => {
    show();
    expect(screen.getByText("Where were we?")).toBeInTheDocument();
    expect(screen.getByText("On the plan.")).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "The plan" })).toBeInTheDocument();
    expect(
      screen.getByText("Showing the newest messages while the rest is read."),
    ).toBeInTheDocument();
    expect(screen.queryByTestId("session-loading")).toBeNull();
    expect(screen.queryByRole("textbox", { name: "Message" })).toBeNull();
    expect(screen.queryByRole("button", { name: /send/i })).toBeNull();
    expect(screen.queryByRole("button", { name: /stop/i })).toBeNull();
    expect(screen.queryByRole("button", { name: /goal/i })).toBeNull();
    expect(screen.queryByText(/queued/i)).toBeNull();
    /* the rows may end mid-turn and begin mid-session, so no reply is drawn
       as a turn's end */
    expect(screen.queryByTestId("turn-changes")).toBeNull();
  });

  it("restarts automatic reads on Try again and restores the composer on success", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    const fetchDesktopSnapshot = vi.fn();
    const fetchSessionSnapshot = vi.fn().mockRejectedValue(
      new BridgeInvokeError({
        code: "projectionPending",
        message: "Waiting for session update",
        retryable: true,
        endpoint: null,
      }),
    );
    const app = show({
      fetchDesktopSnapshot,
      fetchSessionSnapshot,
      setSelectedNode: vi.fn().mockResolvedValue(null),
    });
    fetchDesktopSnapshot.mockResolvedValue(app.stores.client.getState().snapshot);
    const stop = startClientObservation(app, async () => () => {});
    const advance = (ms: number) =>
      act(async () => {
        await vi.advanceTimersByTimeAsync(ms);
      });
    try {
      await advance(BURST_MS);
      expect(screen.getByTestId("session-loading")).toBeInTheDocument();
      let retries = 0;
      for (
        let delay = waitingRereadDelay(0);
        delay !== null;
        delay = waitingRereadDelay(++retries)
      ) {
        await advance(delay + BURST_MS);
      }
      expect(fetchSessionSnapshot).toHaveBeenCalledTimes(1 + retries);
      expect(screen.queryByTestId("session-loading")).toBeNull();
      await act(async () => {
        fireEvent.click(screen.getByRole("button", { name: "Try again" }));
      });
      expect(fetchSessionSnapshot).toHaveBeenCalledTimes(2 + retries);
      expect(screen.getByTestId("session-loading")).toBeInTheDocument();
      expect(screen.queryByRole("textbox", { name: "Message" })).toBeNull();
      fetchSessionSnapshot.mockResolvedValueOnce(
        sessionSnapshot({
          sessionId: SESSION,
          nodeDid: NODE,
          turnState: "completed",
          context: sessionContext(),
          timelineItems: rows,
        }),
      );
      await advance(waitingRereadDelay(0)! + BURST_MS);
      expect(fetchSessionSnapshot).toHaveBeenCalledTimes(3 + retries);
      expect(screen.getByText("On the plan.")).toBeInTheDocument();
      expect(screen.getByRole("textbox", { name: "Message" })).toBeInTheDocument();
    } finally {
      stop();
      vi.useRealTimers();
    }
  });

  it("restores the saved place once a preview can read the surrounding page", async () => {
    const fetchSessionRows = vi.fn().mockResolvedValue(null);
    sessionViews.setPlace(SESSION, { key: "user-0", offset: 26, sequence: 0 });
    try {
      const app = show({ fetchSessionRows });
      await act(async () => {});
      expect(fetchSessionRows).not.toHaveBeenCalled();
      const session = sessionSnapshot({
        sessionId: SESSION,
        nodeDid: NODE,
        turnState: "completed",
        context: sessionContext(),
        timelineItems: rows,
      });
      await act(async () => {
        writeSessionRead(app.stores.session, session, sessionGoalReadOf(session));
        writeSessionLoad(app.stores.session, {
          ...loading,
          phase: "loaded",
          found: true,
        });
      });
      expect(fetchSessionRows).toHaveBeenCalledWith(
        expect.objectContaining({
          sessionId: SESSION,
          nodeDid: NODE,
          window: { kind: "around", sequence: 0 },
        }),
      );
    } finally {
      sessionViews.setPlace(SESSION, null);
    }
  });

  it("gives way to the session once its read lands", () => {
    const app = show();
    const session = sessionSnapshot({
      sessionId: SESSION,
      nodeDid: NODE,
      title: "The plan",
      turnState: "completed",
      context: sessionContext(),
      timelineItems: [
        ...rows,
        userMessage({ itemKey: "user-4", sequence: 4, content: "And next?" }),
      ],
    });
    act(() => {
      writeSessionRead(app.stores.session, session, sessionGoalReadOf(session));
      writeSessionLoad(app.stores.session, {
        ...loading,
        phase: "loaded",
        found: true,
      });
    });
    expect(app.stores.session.getState().preview).toBeNull();
    expect(screen.getByText("And next?")).toBeInTheDocument();
    expect(screen.getByTestId("turn-changes")).toBeInTheDocument();
    expect(screen.getByRole("textbox", { name: "Message" })).toBeInTheDocument();
  });
});

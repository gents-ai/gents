import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MemoryNavProvider } from "@gents/shell";
import type { SessionRowsView } from "@source-inc/gents-desktop-client";
import { sessionGoalReadOf } from "@source-inc/gents-desktop-client";

import {
  writeSessionLoad,
  writeSessionPreview,
  writeSessionRead,
} from "../src/hooks/sessionStore";
import { SessionScreen } from "../src/ui/screens/SessionScreen";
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

const rows = [
  userMessage({ itemKey: "user-1", sequence: 1, content: "Where were we?" }),
  assistantMessage({ itemKey: "assistant-2", sequence: 2, content: "On the plan." }),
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

function show() {
  const app = testApp({
    api: {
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
        userMessage({ itemKey: "user-3", sequence: 3, content: "And next?" }),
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
    expect(screen.getByRole("textbox", { name: "Message" })).toBeInTheDocument();
  });
});

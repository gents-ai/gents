import { act, cleanup, fireEvent, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SessionSummary } from "@source-inc/gents-desktop-client";
import { SessionsScreen } from "../src/ui/screens/SessionsScreen";
import { resetListViews } from "../src/ui/app/listViews";
import { node, publish, renderIn, testApp } from "./app-fixture";

/* every row draws one of these, so it counts the rows' own draws */
const drawn = vi.hoisted(() => [] as string[]);
vi.mock("../src/ui/screens/StartedCount", async (original) => ({
  ...(await original<typeof import("../src/ui/screens/StartedCount")>()),
  StartedCount: ({ session }: { session: SessionSummary }) => {
    drawn.push(session.sessionId);
    return null;
  },
}));

const session = (sessionId: string, startedBy?: string): SessionSummary => ({
  sessionId,
  nodeDid: "did:test:owner",
  requesterDid: null,
  startedBy: startedBy
    ? {
        sessionId: startedBy,
        nodeDid: "did:test:owner",
        requesterDid: null,
        causeRequestDocId: `request-${startedBy}`,
      }
    : null,
  latestRequestDocId: `request-${sessionId}`,
  latestRequestId: `logical-${sessionId}`,
  closedAt: null,
  archivedAt: null,
  archiveRevision: "0",
  tags: [],
  provenance: null,
  title: sessionId,
  previewText: null,
  status: "completed",
  agentDid: null,
  taskId: null,
  taskName: null,
  triggerId: null,
  triggerKind: null,
  createdAt: null,
  updatedAt: null,
  turnState: "completed",
  messageCount: null,
  toolCallCount: null,
});
const list = (sessions: SessionSummary[]) => [
  node({ nodeDid: "did:test:owner", sessions }),
];
const toggle = (sessionId: string) =>
  screen.getByTestId(`sessions-toggle-${sessionId}`);

beforeEach(() => {
  drawn.length = 0;
  resetListViews();
});
afterEach(cleanup);

describe("what redraws in the sessions list", () => {
  it("is only the row whose session changed", () => {
    const [a, b, c] = [session("a"), session("b"), session("c")];
    const app = testApp({ deployments: list([a, b, c]) });
    renderIn(app, <SessionsScreen />);
    expect(new Set(drawn)).toEqual(new Set(["a", "b", "c"]));
    drawn.length = 0;
    act(() => publish(app, list([a, { ...b, title: "Renamed" }, c])));
    expect(screen.getByText("Renamed")).toBeVisible();
    expect(new Set(drawn)).toEqual(new Set(["b"]));
  });

  it("includes a starter when a session it started changes state", () => {
    const [lead, other, child] = [
      session("lead"),
      session("other"),
      session("child", "lead"),
    ];
    const app = testApp({ deployments: list([lead, other, child]) });
    renderIn(app, <SessionsScreen />);
    drawn.length = 0;
    act(() => publish(app, list([lead, other, { ...child, turnState: "failed" }])));
    expect(new Set(drawn)).toEqual(new Set(["lead"]));
  });

  it("leaves a row that didn't redraw able to open and close what is listed now", () => {
    const [lead, other, child] = [
      session("lead"),
      session("other"),
      session("child", "lead"),
    ];
    const app = testApp({ deployments: list([lead, other, child]) });
    renderIn(app, <SessionsScreen />);
    act(() => publish(app, list([{ ...other, title: "Moved up" }, lead, child])));
    fireEvent.click(toggle("lead"));
    expect(screen.getByTestId("session-child")).toBeVisible();
    act(() => publish(app, list([lead, other, child, session("late", "child")])));
    fireEvent.click(toggle("child"));
    expect(screen.getByTestId("session-late")).toBeVisible();
    fireEvent.click(toggle("lead"));
    expect(screen.queryByTestId("session-child")).toBeNull();
    /* closing took the group inside along, so it opens closed again */
    fireEvent.click(toggle("lead"));
    expect(screen.getByTestId("session-child")).toBeVisible();
    expect(screen.queryByTestId("session-late")).toBeNull();
  });
});

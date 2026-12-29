import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MemoryNavProvider } from "@gents/shell";
import type {
  DesktopApiAdapter,
  DesktopClientSnapshot,
  DesktopSessionSnapshot,
  SessionForkBeforeRequest,
} from "@source-inc/gents-desktop-client";

import { createChatActions } from "@/hooks/chatActions";
import type { DesktopApp } from "@/hooks/desktopApp";
import { writeSession } from "@/hooks/sessionStore";
import { sessionDraftKey } from "@/hooks/shellView";
import type { ShellProjection } from "@/hooks/shellProjection";
import { SessionScreen } from "@/ui/screens/SessionScreen";
import { node, testApp, withApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";
import { shellStores } from "./shell-fixture";
import { pendingUserTurn, userMessage } from "./timeline-fixture";
import { composerText } from "./composer-field";
import { memorySendAttachments } from "./send-attachments-fixture";
import { goalDeliveryStorage } from "./goal-delivery-storage";

const navigate = vi.hoisted(() => vi.fn());
vi.mock("@/ui/screens/Markdown", () => ({
  CopyButton: () => null,
  Markdown: ({ children }: { children: string }) => <div>{children}</div>,
}));
vi.mock("@/ui/lib/router", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/ui/lib/router")>()),
  navigate,
}));
vi.mock("@/ui/screens/BehaviorPicker", () => ({
  AgentPicker: () => null,
}));
vi.stubGlobal(
  "IntersectionObserver",
  class {
    observe() {}
    disconnect() {}
  },
);

const NODE = deployment.nodeDid;
const CLIENT = "did:key:desktop-client";
const REFUSAL =
  "the selected user message is missing, ambiguous, or not editable: message-2";

function heldSession(over: Partial<DesktopSessionSnapshot> = {}) {
  return {
    sessionId: "source",
    nodeDid: NODE,
    agentDid: "default",
    title: "Source",
    turnState: "completed",
    timelineItems: [
      userMessage({ itemKey: "message-1", requestId: "r1", content: "first ask" }),
      userMessage({ itemKey: "message-2", requestId: "r2", content: "second ask" }),
    ],
    timelinePage: { hasOlder: false },
    latestRequestId: "r2",
    latestRequestOutcome: null,
    goal: null,
    context: null,
    queuedTurns: [],
    foldedInputs: [],
    ...over,
  } as unknown as DesktopSessionSnapshot;
}

function screenApp(
  forkSessionBeforeMessage: ReturnType<typeof vi.fn>,
  nodeOverrides: Record<string, unknown> = {},
) {
  const reportFailure = vi.fn();
  const session = heldSession();
  const app = testApp({
    api: {
      forkSessionBeforeMessage,
      fetchDesktopSnapshot: vi.fn().mockResolvedValue(null),
      sessionProvenance: vi.fn().mockResolvedValue(null),
      fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
    },
    snapshot: {
      bootstrap: {},
      client: { clientDid: CLIENT, deployments: [node(nodeOverrides)] },
    },
    session,
    reportFailure,
  });
  render(
    <MemoryNavProvider initial={{ name: "session", sessionId: session.sessionId }}>
      <SessionScreen />
    </MemoryNavProvider>,
    { wrapper: withApp(app) },
  );
  return { app, reportFailure };
}

const branchButtons = () => screen.getAllByRole("button", { name: "Fork" });

describe("edit an earlier message in a new branch", () => {
  it("forks before the message and opens the branch with its text in the composer", async () => {
    navigate.mockClear();
    const fork = vi.fn(async (request: SessionForkBeforeRequest) => ({
      nodeDid: NODE,
      sessionId: request.childSessionId,
    }));
    const { app } = screenApp(fork);

    fireEvent.click(branchButtons()[1]!);
    const branch = fork.mock.calls[0][0].childSessionId;
    await waitFor(() =>
      expect(navigate).toHaveBeenCalledWith({
        name: "session",
        sessionId: branch,
        nodeDid: NODE,
      }),
    );
    expect(fork).toHaveBeenCalledWith({
      nodeDid: NODE,
      sessionId: "source",
      messageKey: "message-2",
      clientDid: CLIENT,
      childSessionId: expect.any(String),
    });
    expect(app.drafts.getState().drafts[sessionDraftKey(NODE, branch)]).toBe(
      "second ask",
    );

    act(() => {
      app.stores.selection.setState({ sessionId: branch });
      writeSession(app.stores.session, heldSession({ sessionId: branch }));
    });
    const composer = screen.getByLabelText("Message");
    expect(composerText(composer)).toBe("second ask");
    expect(composer).toHaveFocus();
    expect(app.drafts.getState().drafts[sessionDraftKey(NODE, "source")]).toBe(
      undefined,
    );
  });

  it("disables the action while the fork is in flight", async () => {
    let resolve!: (result: { nodeDid: string; sessionId: string }) => void;
    const fork = vi.fn(
      (_request: SessionForkBeforeRequest) =>
        new Promise((done) => {
          resolve = done;
        }),
    );
    screenApp(fork);

    fireEvent.click(branchButtons()[0]!);
    await waitFor(() => expect(branchButtons()[0]).toBeDisabled());
    await act(async () =>
      resolve({ nodeDid: NODE, sessionId: fork.mock.calls[0][0].childSessionId }),
    );
    expect(branchButtons()[0]).toBeEnabled();
  });

  it("reports a refusal and stays on the original session", async () => {
    navigate.mockClear();
    const fork = vi.fn().mockRejectedValue(new Error(REFUSAL));
    const { app, reportFailure } = screenApp(fork);

    fireEvent.click(branchButtons()[1]!);
    await waitFor(() =>
      expect(reportFailure).toHaveBeenCalledWith(`Couldn’t start a branch: ${REFUSAL}`),
    );
    expect(reportFailure).toHaveBeenCalledTimes(1);
    expect(navigate).not.toHaveBeenCalled();
    expect(app.drafts.getState().drafts).toEqual({});
    expect(app.stores.selection.getState().sessionId).toBe("source");
    await waitFor(() => expect(branchButtons()[1]).toBeEnabled());
  });

  it("isn't offered on a joined node whose operator endpoint this app doesn't hold", () => {
    screenApp(vi.fn(), { local: false, operatorAccess: false });
    expect(screen.getByText("second ask")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Fork" })).toBeNull();
  });

  it("is offered on a joined node that advertised its operator endpoint", () => {
    screenApp(vi.fn(), { local: false, operatorAccess: true });
    expect(screen.getByText("second ask")).toBeVisible();
    expect(screen.queryAllByRole("button", { name: "Fork" }).length).toBeGreaterThan(0);
  });

  it("is offered only on sent messages, not on ones still waiting", () => {
    const app: DesktopApp = testApp({
      api: {
        sessionProvenance: vi.fn().mockResolvedValue(null),
        fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
      },
      snapshot: {
        bootstrap: {},
        client: { clientDid: CLIENT, deployments: [node()] },
      },
      session: heldSession({
        timelineItems: [
          userMessage({ itemKey: "message-1", requestId: "r1", content: "sent" }),
          pendingUserTurn({ itemKey: "pending", requestId: "r2", content: "waiting" }),
        ],
      }),
    });
    render(
      <MemoryNavProvider initial={{ name: "session", sessionId: "source" }}>
        <SessionScreen />
      </MemoryNavProvider>,
      { wrapper: withApp(app) },
    );
    expect(branchButtons()).toHaveLength(1);
    expect(screen.getAllByRole("button", { name: "Copy" })).toHaveLength(2);
  });
});

describe("forkBeforeMessage", () => {
  beforeEach(() => vi.stubGlobal("localStorage", goalDeliveryStorage()));
  afterEach(() => vi.unstubAllGlobals());

  function harness(forkSessionBeforeMessage: ReturnType<typeof vi.fn>) {
    const stores = shellStores({ selection: { nodeDid: NODE, sessionId: "source" } });
    stores.client.setState({
      snapshot: {
        bootstrap: {},
        client: { clientDid: CLIENT, deployments: [deployment] },
      } as unknown as DesktopClientSnapshot,
    });
    stores.chat.setState({ folders: { source: "/work/project" } });
    const reportFailure = vi.fn();
    const refreshSnapshot = vi.fn(async () => {});
    const actions = createChatActions({
      api: { forkSessionBeforeMessage } as unknown as DesktopApiAdapter,
      stores,
      project: () => ({}) as ShellProjection,
      refreshSession: async () => null,
      refreshSnapshot,
      reportFailure,
      sendAttachments: memorySendAttachments(),
    });
    return { actions, stores, reportFailure, refreshSnapshot };
  }

  it("recovers the same branch after a lost reply and reload, then starts a fresh one", async () => {
    const fork = vi
      .fn()
      .mockRejectedValueOnce(new Error("reply lost"))
      .mockImplementation(async (request: { childSessionId: string }) => ({
        nodeDid: NODE,
        sessionId: request.childSessionId,
      }));
    const { actions, reportFailure } = harness(fork);

    await expect(actions.forkBeforeMessage("source", "message-2")).rejects.toThrow(
      "reply lost",
    );
    expect(reportFailure).toHaveBeenCalledWith("Couldn’t start a branch: reply lost");
    const reopened = harness(fork);
    const recovered = await reopened.actions.forkBeforeMessage("source", "message-2");
    const another = await reopened.actions.forkBeforeMessage("source", "message-2");

    const destinations = fork.mock.calls.map(([request]) => request.childSessionId);
    expect(destinations[1]).toBe(destinations[0]);
    expect(destinations[2]).not.toBe(destinations[0]);
    expect(recovered.sessionId).toBe(destinations[0]);
    expect(reopened.stores.chat.getState().folders).toMatchObject({
      source: "/work/project",
      [recovered.sessionId]: "/work/project",
      [another.sessionId]: "/work/project",
    });
    expect(reopened.refreshSnapshot).toHaveBeenCalledTimes(2);
  });

  it("keeps a lost fork reply scoped to its original client and message", async () => {
    const fork = vi.fn().mockRejectedValue(new Error("reply lost"));
    const { actions, stores } = harness(fork);
    await expect(actions.forkBeforeMessage("source", "message-2")).rejects.toThrow();
    await expect(actions.forkBeforeMessage("source", "message-1")).rejects.toThrow();
    stores.client.setState({
      snapshot: { client: { clientDid: "another-client" } } as DesktopClientSnapshot,
    });
    await expect(actions.forkBeforeMessage("source", "message-2")).rejects.toThrow();
    const children = fork.mock.calls.map(([request]) => request.childSessionId);
    expect(new Set(children).size).toBe(3);
  });

  it("retains the original destination after a mismatched reply", async () => {
    const fork = vi
      .fn()
      .mockResolvedValueOnce({ nodeDid: NODE, sessionId: "another-branch" })
      .mockImplementation(async (request: SessionForkBeforeRequest) => ({
        nodeDid: NODE,
        sessionId: request.childSessionId,
      }));
    const { actions, stores } = harness(fork);
    await expect(actions.forkBeforeMessage("source", "message-2")).rejects.toThrow();
    expect(stores.chat.getState().folders).toEqual({ source: "/work/project" });
    await harness(fork).actions.forkBeforeMessage("source", "message-2");
    expect(fork.mock.calls[1][0]).toEqual(fork.mock.calls[0][0]);
  });

  it("refuses to dispatch when the destination cannot be saved", async () => {
    const fork = vi.fn();
    const { actions } = harness(fork);
    vi.spyOn(localStorage, "setItem").mockImplementationOnce(() => {
      throw new Error("Storage is full");
    });
    await expect(actions.forkBeforeMessage("source", "message-2")).rejects.toThrow(
      "Storage is full",
    );
    expect(fork).not.toHaveBeenCalled();
  });

  it("refuses without a running desktop client", async () => {
    const fork = vi.fn();
    const { actions, stores, reportFailure } = harness(fork);
    stores.client.setState({ snapshot: null });

    await expect(actions.forkBeforeMessage("source", "message-2")).rejects.toThrow();
    expect(fork).not.toHaveBeenCalled();
    expect(reportFailure).toHaveBeenCalledWith(
      "Couldn’t start a branch: the desktop client is not running",
    );
  });
});

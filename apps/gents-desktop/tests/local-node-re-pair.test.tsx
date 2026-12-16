import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { MemoryNavProvider } from "@gents/shell";
import type {
  DesktopClientSnapshot,
  SessionSummary,
} from "@source-inc/gents-desktop-client";
import { SessionsScreen } from "../src/ui/screens/SessionsScreen";
import { SessionScreen } from "../src/ui/screens/SessionScreen";
import { node, renderIn, testApp, withApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";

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

const OLD_NODE_DID = deployment.nodeDid;
const NEW_NODE_DID = "did:key:z6MkReplacedLocalHome";

const restoredSession: SessionSummary = {
  sessionId: "restored-session-1",
  nodeDid: NEW_NODE_DID,
  requesterDid: null,
  startedBy: null,
  latestRequestDocId: "req-doc-1",
  latestRequestId: "req-1",
  closedAt: null,
  archivedAt: null,
  archiveRevision: "0",
  tags: [],
  provenance: null,
  title: "Imported session after home replacement",
  previewText: null,
  status: "completed",
  agentDid: "default",
  taskId: null,
  taskName: null,
  triggerId: null,
  triggerKind: null,
  createdAt: null,
  updatedAt: null,
  turnState: "idle",
  messageCount: 2,
  toolCallCount: 0,
};

describe("local home replacement re-pairing", () => {
  it("offers Pair with this node on an empty refused sessions panel, re-pairs without resetting the home, and loads sessions", async () => {
    const user = userEvent.setup();
    let paired = false;
    const resetManagedServer = vi.fn();
    const enrollManagedServer = vi.fn(async () => {
      paired = true;
    });
    const refreshedSnapshot = (): DesktopClientSnapshot =>
      ({
        bootstrap: {
          initNodeDid: paired ? NEW_NODE_DID : OLD_NODE_DID,
        },
        client: {
          clientDid: "test-client",
          deployments: [
            paired
              ? node({
                  nodeDid: NEW_NODE_DID,
                  local: true,
                  label: "This node",
                  runtimeConnection: "connected",
                  node: {
                    ...deployment.node,
                    nodeDid: NEW_NODE_DID,
                    displayName: "This node",
                  },
                  sessions: [restoredSession],
                })
              : node({
                  nodeDid: OLD_NODE_DID,
                  local: true,
                  label: "This node",
                  runtimeConnection: "refused",
                  node: {
                    ...deployment.node,
                    nodeDid: OLD_NODE_DID,
                    displayName: "This node",
                  },
                  sessions: [],
                }),
          ],
        },
      }) as unknown as DesktopClientSnapshot;

    const app = testApp({
      api: {
        enrollManagedServer,
        resetManagedServer,
        fetchDesktopSnapshot: vi.fn(async () => refreshedSnapshot()),
      },
      snapshot: refreshedSnapshot(),
      selection: { nodeDid: OLD_NODE_DID },
    });

    renderIn(app, <SessionsScreen />);

    expect(
      await screen.findByText("This node doesn’t accept this app"),
    ).toBeVisible();
    const pairButton = screen.getByRole("button", { name: "Pair with this node" });
    expect(pairButton).toBeVisible();

    await user.click(pairButton);

    await waitFor(() => expect(enrollManagedServer).toHaveBeenCalledTimes(1));
    expect(resetManagedServer).not.toHaveBeenCalled();

    expect(
      await screen.findByText("Imported session after home replacement"),
    ).toBeVisible();
    expect(app.stores.selection.getState().nodeDid).toBe(NEW_NODE_DID);
  });

  it("offers Pair with this node in the composer for a refused local node, but not for a remote node", async () => {
    const enrollManagedServer = vi.fn(async () => undefined);
    const localApp = testApp({
      api: {
        enrollManagedServer,
        sessionProvenance: vi.fn().mockResolvedValue(null),
        fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
      },
      deployments: [
        node({
          nodeDid: OLD_NODE_DID,
          local: true,
          runtimeConnection: "refused",
        }),
      ],
      selection: { nodeDid: OLD_NODE_DID, sessionId: null },
    });
    const localView = render(
      <MemoryNavProvider initial={{ name: "session", sessionId: null }}>
        <SessionScreen />
      </MemoryNavProvider>,
      { wrapper: withApp(localApp) },
    );

    expect(screen.getByTestId("composer-reason")).toHaveTextContent(
      /doesn't accept this app/,
    );
    expect(
      screen.getByRole("button", { name: "Pair with this node" }),
    ).toBeVisible();
    localView.unmount();

    const remoteDid = "did:key:z6MkRemotePeer";
    const remoteApp = testApp({
      api: {
        enrollManagedServer,
        sessionProvenance: vi.fn().mockResolvedValue(null),
        fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
      },
      snapshot: {
        bootstrap: { initNodeDid: OLD_NODE_DID },
        client: {
          deployments: [
            node({
              nodeDid: remoteDid,
              local: false,
              runtimeConnection: "refused",
              node: {
                ...deployment.node,
                nodeDid: remoteDid,
                displayName: "Remote",
              },
            }),
          ],
        },
      },
      selection: { nodeDid: remoteDid, sessionId: null },
    });
    render(
      <MemoryNavProvider initial={{ name: "session", sessionId: null }}>
        <SessionScreen />
      </MemoryNavProvider>,
      { wrapper: withApp(remoteApp) },
    );

    expect(screen.getByTestId("composer-reason")).toHaveTextContent(
      /doesn't accept this app/,
    );
    expect(
      screen.queryByRole("button", { name: "Pair with this node" }),
    ).toBeNull();
  });
});

import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  ClientAccessRequestView,
  DesktopClientSnapshot,
} from "@source-inc/gents-desktop-client";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";
import { publishSnapshot, renderIn, testApp } from "./app-fixture";
import { deferred } from "./deferred";
import { preferences } from "../src/ui/preferences";
import { AgentsScreen } from "../src/ui/screens/AgentsScreen";

const remote = "did:key:remote-runtime";
const address = "https://runtime.example/api/v0/graphql";
function snapshot(
  state: string,
  connection: string | null = "connecting",
): DesktopClientSnapshot {
  const connected = connection === "connected";
  return {
    bootstrap: {
      ...bootstrap,
      savedRuntimes: [
        { nodeDid: remote, label: "Shared node", graphql: address, local: false },
      ],
    },
    client: {
      clientDid: "did:key:client",
      syncHealth: {
        state: connected ? "healthy" : "blocked",
        cause: connected ? null : "runtime_refused",
        nextAction: null,
        runtimeCount: 1,
        connectedRuntimeCount: connected ? 1 : 0,
      },
      accessRequests: [
        {
          nodeDid: remote,
          clientDid: "did:key:client",
          requestId: "request-retained",
          state,
        },
      ],
      rowCount: 0,
      approxSerializedBytes: 0,
      deployments: [
        {
          ...deployment,
          nodeDid: remote,
          local: false,
          label: "Shared node",
          graphql: address,
          node: { ...deployment.node, nodeDid: remote, displayName: "Shared node" },
          runtimeConnection: connection,
          chatSafe: connected,
        },
      ],
      unkeptChanges: [],
    },
  };
}

const other = "did:key:other-runtime";
function pair(connection: string, otherConnection: string) {
  const next = snapshot("pending", connection);
  const peer = {
    nodeDid: other,
    label: "Other node",
    graphql: "https://other.example/api/v0/graphql",
    local: false,
  };
  next.bootstrap.savedRuntimes.unshift(peer);
  next.client!.accessRequests.unshift({
    ...next.client!.accessRequests[0]!,
    nodeDid: other,
    requestId: "other-pending",
  });
  next.client!.deployments.unshift({
    ...next.client!.deployments[0]!,
    ...peer,
    node: { ...deployment.node, nodeDid: other, displayName: peer.label },
    runtimeConnection: otherConnection,
    chatSafe: otherConnection === "connected",
  });
  const { syncHealth } = next.client!;
  syncHealth.runtimeCount = 2;
  if (otherConnection === "connected") syncHealth.connectedRuntimeCount++;
  return next;
}

describe("runtime access recovery", () => {
  afterEach(() => localStorage.removeItem("gents.config.packGroups.nodes"));

  it.each([
    [null, "Connecting"],
    ["connecting", "Connecting"],
    ["disconnected", "Reconnecting"],
    ["refused", "Refused"],
    ["noEndpoint", "No address"],
  ])("keeps a pending request separate from %s", (status, label) => {
    const app = testApp({
      api: { reconnectNode: vi.fn() },
      snapshot: snapshot("pending", status),
    });
    renderIn(app, <AgentsScreen />);
    const row = screen.getByTestId("pending-node");
    expect(row).toHaveTextContent("Access request pending");
    expect(row).toHaveTextContent(`Connection: ${label}`);
    expect(row).not.toHaveTextContent("Request access again");
    const check = within(row).queryByRole("button", { name: "Check connection" });
    if (status === "noEndpoint") expect(check).toBeNull();
    else expect(check).toBeEnabled();
  });

  it("checks only the pending node and picks up its ready snapshot without another request or event", async () => {
    const answer = deferred<string>();
    const api = {
      reconnectNode: vi.fn(() => answer.promise),
      fetchDesktopSnapshot: vi.fn().mockResolvedValue(pair("connected", "connected")),
      requestRuntimeAccess: vi.fn(),
    };
    const app = testApp({
      api,
      snapshot: pair("refused", "connected"),
      selection: { nodeDid: other },
    });
    renderIn(app, <AgentsScreen />);
    expect(screen.getByRole("link", { name: "Other node sessions" })).toBeVisible();
    expect(screen.getByRole("heading", { name: "Remote nodes 2" })).toBeVisible();
    expect(screen.queryByText("No remote connections.")).toBeNull();
    const row = screen.getByTestId("pending-node");
    expect(row).toHaveTextContent("request-retained");
    const check = within(row).getByRole("button", { name: "Check connection" });
    await userEvent.click(check);
    expect(check).toBeDisabled();
    expect(api.fetchDesktopSnapshot).not.toHaveBeenCalled();
    await userEvent.click(check);
    expect(api.reconnectNode.mock.calls).toEqual([[remote]]);
    await act(async () => answer.resolve("connected"));
    expect(api.fetchDesktopSnapshot).toHaveBeenCalledOnce();
    expect(screen.queryByTestId("pending-node")).not.toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Shared node sessions" })).toBeVisible();
    expect(app.stores.selection.getState().nodeDid).toBe(other);
    expect(api.requestRuntimeAccess).not.toHaveBeenCalled();
  });

  it("keeps two non-ready nodes independent while only one recovers", async () => {
    const answer = deferred<string>();
    const api = {
      reconnectNode: vi.fn(() => answer.promise),
      fetchDesktopSnapshot: vi.fn().mockResolvedValue(pair("connected", "refused")),
      requestRuntimeAccess: vi.fn(),
    };
    const app = testApp({ api, snapshot: pair("connecting", "refused") });
    renderIn(app, <AgentsScreen />);
    expect(screen.getAllByTestId("pending-node")).toHaveLength(2);
    expect(screen.queryByText("No remote connections.")).toBeNull();
    const check = (id: string) =>
      within(screen.getByText(id).closest("li")!).getByRole("button", {
        name: "Check connection",
      });
    await userEvent.click(check("request-retained"));
    expect(check("other-pending")).toBeEnabled();
    await act(async () => answer.resolve("connected"));
    expect(screen.getByTestId("pending-node")).toHaveTextContent("other-pending");
    expect(screen.getByTestId("pending-node")).toHaveTextContent("Connection: Refused");
    expect(api.reconnectNode.mock.calls).toEqual([[remote]]);
    expect(api.requestRuntimeAccess).not.toHaveBeenCalled();
  });

  it("keeps an independent failure when the other node's check refreshes the fleet", async () => {
    const first = deferred<string>();
    const second = deferred<string>();
    const api = {
      reconnectNode: vi.fn((did: string) =>
        did === remote ? first.promise : second.promise,
      ),
      fetchDesktopSnapshot: vi.fn().mockResolvedValue(pair("connected", "refused")),
      requestRuntimeAccess: vi.fn(),
    };
    const app = testApp({ api, snapshot: pair("connecting", "refused") });
    renderIn(app, <AgentsScreen />);
    for (const id of ["request-retained", "other-pending"]) {
      const row = screen.getByText(id).closest("li")!;
      await userEvent.click(
        within(row).getByRole("button", { name: "Check connection" }),
      );
    }
    expect(api.reconnectNode.mock.calls).toEqual([[remote], [other]]);
    await act(async () => second.reject(new Error("Other check failed")));
    expect(screen.getByRole("alert")).toHaveTextContent("Other check failed");
    await act(async () => first.resolve("connected"));
    expect(screen.getByRole("link", { name: "Shared node sessions" })).toBeVisible();
    expect(screen.getByRole("alert")).toHaveTextContent("Other check failed");
    expect(api.requestRuntimeAccess).not.toHaveBeenCalled();
  });

  it("keeps a hidden deployment out of Remote until shown", async () => {
    preferences.setNodeHidden(other, true);
    const app = testApp({
      api: { reconnectNode: vi.fn() },
      snapshot: pair("connecting", "refused"),
    });
    renderIn(app, <AgentsScreen />);
    expect(screen.getByRole("heading", { name: "Remote nodes 1" })).toBeVisible();
    const hidden = screen.getByRole("button", { name: "Hidden 1" });
    expect(hidden).toHaveAttribute("aria-expanded", "false");
    await userEvent.click(hidden);
    expect(screen.queryByText("other-pending")).toBeNull();
    expect(screen.getByRole("button", { name: "Other node actions" })).toBeVisible();
    await userEvent.click(screen.getByRole("button", { name: "Show" }));
    expect(screen.getByRole("heading", { name: "Remote nodes 2" })).toBeVisible();
    const shown = screen.getByText("other-pending").closest("li")!;
    expect(shown).toHaveTextContent("Connection: Refused");
    expect(
      within(shown).getByRole("button", { name: "Check connection" }),
    ).toBeEnabled();
  });

  it("keeps connection management for a hidden, refused node", async () => {
    preferences.setNodeHidden(remote, true);
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    const api = { removeRuntime: vi.fn(), requestRuntimeAccess: vi.fn() };
    const app = testApp({ api, snapshot: snapshot("pending", "refused") });
    renderIn(app, <AgentsScreen />);
    await user.click(screen.getByRole("button", { name: "Hidden 1" }));
    await user.click(screen.getByRole("button", { name: "Shared node actions" }));
    expect(await screen.findByRole("menuitem", { name: "Rename" })).toBeVisible();
    await user.click(screen.getByRole("menuitem", { name: "Remove connection" }));
    const confirmation = await screen.findByRole("alertdialog");
    expect(confirmation).toHaveTextContent("Remove Shared node?");
    await user.click(
      within(confirmation).getByRole("button", { name: "Keep connection" }),
    );
    expect(api.removeRuntime).not.toHaveBeenCalled();
    expect(api.requestRuntimeAccess).not.toHaveBeenCalled();
  });

  it("does not turn a check gesture into a request when the answer changes", async () => {
    const api = { reconnectNode: vi.fn(), requestRuntimeAccess: vi.fn() };
    const app = testApp({ api, snapshot: snapshot("pending") });
    const user = userEvent.setup();
    renderIn(app, <AgentsScreen />);
    const check = screen.getByRole("button", { name: "Check connection" });
    await user.pointer({ target: check, keys: "[MouseLeft>]" });
    act(() => publishSnapshot(app, snapshot("revoked")));
    const ask = screen.getByRole("button", { name: "Request access again" });
    expect(ask).not.toBe(check);
    await user.pointer({ target: ask, keys: "[/MouseLeft]" });
    expect(api.requestRuntimeAccess).not.toHaveBeenCalled();
    expect(api.reconnectNode).not.toHaveBeenCalled();
  });

  it("guards a re-request through navigation and a transition to the ordinary node row", async () => {
    const answer = deferred<ClientAccessRequestView>();
    const initial = pair("refused", "refused");
    initial.client!.accessRequests.find((r) => r.nodeDid === remote)!.state = "revoked";
    const api = {
      removeRuntime: vi.fn(),
      renameRuntime: vi.fn(),
      reconnectNode: vi.fn(),
    };
    const app = testApp({ api, snapshot: initial });
    const ask = vi
      .spyOn(app.actions, "requestRuntimeAccess")
      .mockReturnValue(answer.promise);
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    const view = renderIn(app, <AgentsScreen />);
    await user.click(screen.getByRole("button", { name: "Request access again" }));
    view.unmount();
    renderIn(app, <AgentsScreen />);
    expect(screen.getByRole("button", { name: "Requesting…" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Check connection" })).toBeEnabled();
    act(() => publishSnapshot(app, pair("connected", "refused")));
    await user.click(screen.getByRole("button", { name: "Shared node actions" }));
    for (const name of ["Rename", "Remove connection"]) {
      expect(await screen.findByRole("menuitem", { name })).toHaveAttribute(
        "aria-disabled",
        "true",
      );
    }
    await user.keyboard("{Escape}");
    await act(async () =>
      answer.resolve(snapshot("pending").client!.accessRequests[0]!),
    );
    await user.click(screen.getByRole("button", { name: "Shared node actions" }));
    expect(
      await screen.findByRole("menuitem", { name: "Remove connection" }),
    ).not.toHaveAttribute("aria-disabled", "true");
    expect(ask.mock.calls).toEqual([[address]]);
    expect(api.removeRuntime).not.toHaveBeenCalled();
    expect(api.renameRuntime).not.toHaveBeenCalled();
  });

  it("keeps check failures through navigation but clears them on a newer snapshot", async () => {
    const answer = deferred<string>();
    const app = testApp({
      api: { reconnectNode: () => answer.promise },
      snapshot: snapshot("pending"),
    });
    const view = renderIn(app, <AgentsScreen />);
    await userEvent.click(screen.getByRole("button", { name: "Check connection" }));
    view.unmount();
    await act(async () => answer.reject(new Error("Check unavailable")));
    renderIn(app, <AgentsScreen />);
    expect(screen.getByRole("alert")).toHaveTextContent("Check unavailable");
    act(() => publishSnapshot(app, snapshot("pending", "connected")));
    act(() => publishSnapshot(app, snapshot("pending", "disconnected")));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("never offers a fleet-wide or unsupported connection check", () => {
    const initial = snapshot("pending");
    initial.client!.accessRequests[0]!.nodeDid = "  ";
    const app = testApp({ api: { reconnectNode: vi.fn() }, snapshot: initial });
    const view = renderIn(app, <AgentsScreen />);
    expect(screen.queryByRole("button", { name: "Check connection" })).toBeNull();
    view.unmount();
    renderIn(testApp({ snapshot: snapshot("pending") }), <AgentsScreen />);
    expect(screen.queryByRole("button", { name: "Check connection" })).toBeNull();
  });

  it("keeps an unanswered check pending with the observed refusal", async () => {
    const current = snapshot("pending", "refused");
    const api = {
      reconnectNode: vi.fn().mockResolvedValue(null),
      fetchDesktopSnapshot: vi.fn().mockResolvedValue(current),
      requestRuntimeAccess: vi.fn(),
    };
    renderIn(testApp({ api, snapshot: current }), <AgentsScreen />);
    const check = screen.getByRole("button", { name: "Check connection" });
    await userEvent.click(check);
    expect(check).toBeEnabled();
    const row = screen.getByTestId("pending-node");
    expect(row).toHaveTextContent("request-retained");
    expect(row).toHaveTextContent("Connection: Refused");
    expect(row).not.toHaveTextContent("Request access again");
    expect(api.reconnectNode.mock.calls).toEqual([[remote]]);
    expect(api.requestRuntimeAccess).not.toHaveBeenCalled();
  });

  it("does not take the check result as admission after withdrawal", async () => {
    const api = {
      reconnectNode: vi.fn().mockResolvedValue("connected"),
      fetchDesktopSnapshot: vi.fn().mockResolvedValue(snapshot("revoked", "refused")),
      requestRuntimeAccess: vi.fn(),
    };
    const app = testApp({ api, snapshot: snapshot("approved", "disconnected") });
    renderIn(app, <AgentsScreen />);
    expect(screen.getByTestId("pending-node")).toHaveTextContent(
      "Connection: Reconnecting",
    );
    await userEvent.click(screen.getByRole("button", { name: "Check connection" }));
    expect(screen.getByTestId("pending-node")).toHaveTextContent("Access revoked");
    expect(screen.queryByRole("button", { name: "Check connection" })).toBeNull();
    expect(screen.getByRole("button", { name: "Request access again" })).toBeEnabled();
    expect(api.requestRuntimeAccess).not.toHaveBeenCalled();
  });

  it.each([
    ["revoked", "refused", "Request access again"],
    ["approved", "connecting", "Check connection"],
    ["pending", "disconnected", "Check connection"],
  ])(
    "does not carry a late check error over to %s / %s",
    async (state, status, next) => {
      const answer = deferred<string>();
      const api = {
        reconnectNode: vi.fn(() => answer.promise),
        requestRuntimeAccess: vi.fn(),
      };
      const app = testApp({ api, snapshot: snapshot("pending") });
      renderIn(app, <AgentsScreen />);
      await userEvent.click(screen.getByRole("button", { name: "Check connection" }));
      act(() => publishSnapshot(app, snapshot(state, status)));
      expect(screen.queryByText("Requesting…")).toBeNull();
      await act(async () => answer.reject(new Error("Late failure")));
      expect(screen.queryByRole("alert")).toBeNull();
      expect(screen.getByRole("button", { name: next })).toBeEnabled();
      expect(api.requestRuntimeAccess).not.toHaveBeenCalled();
    },
  );

  it("keeps the last snapshot if the read after a check fails", async () => {
    const api = {
      reconnectNode: vi.fn().mockResolvedValue("connected"),
      fetchDesktopSnapshot: vi
        .fn()
        .mockRejectedValue(new Error("Snapshot unavailable")),
      requestRuntimeAccess: vi.fn(),
    };
    const app = testApp({ api, snapshot: snapshot("pending", "refused") });
    renderIn(app, <AgentsScreen />);
    const check = screen.getByRole("button", { name: "Check connection" });
    await userEvent.click(check);
    expect(check).toBeEnabled();
    expect(app.stores.client.getState().error).toContain("Snapshot unavailable");
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByTestId("pending-node")).toHaveTextContent("Connection: Refused");
    expect(api.requestRuntimeAccess).not.toHaveBeenCalled();
  });

  it("surfaces a failed check without resubmitting the request", async () => {
    const api = {
      reconnectNode: vi.fn().mockRejectedValue(new Error("Observer unavailable")),
      requestRuntimeAccess: vi.fn(),
    };
    renderIn(testApp({ api, snapshot: snapshot("pending") }), <AgentsScreen />);
    const check = screen.getByRole("button", { name: "Check connection" });
    await userEvent.click(check);
    expect(screen.getByRole("alert")).toHaveTextContent("Observer unavailable");
    expect(check).toBeEnabled();
    expect(api.requestRuntimeAccess).not.toHaveBeenCalled();
  });

  it.each([
    ["revoked", "Access revoked"],
    [
      "rejected",
      "Shared node declined this device. Request access again, then ask its owner to approve.",
    ],
  ])(
    "offers a new request for %s access even when the configured runtime has a placeholder row",
    async (state, shown) => {
      const initial = snapshot(state);
      const app = testApp({ snapshot: initial });
      const requested: ClientAccessRequestView = {
        nodeDid: remote,
        clientDid: "did:key:client",
        requestId: "request-new",
        state: "pending",
      };
      const request = vi
        .spyOn(app.actions, "requestRuntimeAccess")
        .mockResolvedValue(requested);
      renderIn(app, <AgentsScreen />);
      expect(screen.getByTestId("pending-node")).toHaveTextContent(shown);
      await userEvent.click(
        screen.getByRole("button", { name: "Request access again" }),
      );
      expect(request).toHaveBeenCalledWith(address);
      act(() => publishSnapshot(app, snapshot("pending")));
      expect(screen.getByTestId("pending-node")).toHaveTextContent(
        "Access request pending",
      );
      expect(
        screen.queryByRole("button", { name: "Request access again" }),
      ).not.toBeInTheDocument();
    },
  );

  it("offers a new request when native authority refuses an approved receipt", () => {
    const initial = snapshot("approved", "refused");
    const app = testApp({ snapshot: initial });
    renderIn(app, <AgentsScreen />);
    expect(screen.getByTestId("pending-node")).toHaveTextContent("Access refused");
    expect(screen.getByRole("button", { name: "Request access again" })).toBeVisible();
  });

  it("replaces the retained request with the runtime row only after the authenticated connection is ready", () => {
    const app = testApp({ snapshot: snapshot("approved") });
    renderIn(app, <AgentsScreen />);
    const row = screen.getByTestId("pending-node");
    expect(row).toHaveTextContent("Access approved");
    expect(row).toHaveTextContent("Connection: Connecting");
    act(() => publishSnapshot(app, snapshot("approved", "connected")));
    expect(screen.queryByTestId("pending-node")).not.toBeInTheDocument();
    expect(screen.getByText("Shared node", { exact: true })).toBeVisible();
  });
});

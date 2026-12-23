import { act, fireEvent, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type {
  DesktopClientSnapshot,
  ClientAccessRequestView,
} from "@source-inc/gents-desktop-client";
import { publishSnapshot, renderIn, testApp } from "./app-fixture";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";
import { SetupScreen } from "../src/ui/screens/setup/SetupScreen";
import { AgentsScreen } from "../src/ui/screens/AgentsScreen";
import { SETUP_COMPLETE_DWELL_MS } from "../src/ui/screens/setup/StartupProgress";

vi.mock("../src/lib/shellPlatform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/lib/shellPlatform")>()),
  supportsLocalManagedServer: () => false,
}));

const request: ClientAccessRequestView = {
  requestId: "request-phone",
  nodeDid: "did:key:target",
  clientDid: "did:key:client",
  state: "pending",
};

function inviteLink(
  issued = "2030-01-01T00:00:00.000Z",
  expires = "2030-01-01T01:00:00.000Z",
) {
  return `gents://invite?${new URLSearchParams({
    v: "1",
    id: "invite-1",
    node: request.nodeDid,
    admin: "did:key:admin",
    graphql: "https://my-node.example:8787/api/v0/graphql",
    label: "Workshop Node",
    scope: "node",
    issued,
    expires,
    sig: "c2lnbmF0dXJl",
  })}`;
}

function snapshot(
  requests: ClientAccessRequestView[] | null,
  ready = false,
): DesktopClientSnapshot {
  return {
    bootstrap,
    client: {
      deployments: [
        deployment,
        {
          ...deployment,
          nodeDid: request.nodeDid,
          label: "My computer",
          local: false,
          chatSafe: ready,
          runtimeConnection: ready ? "connected" : "connecting",
        },
      ],
      accessRequests: requests,
    },
  } as DesktopClientSnapshot;
}

describe("remote onboarding", () => {
  it("requests access at the supplied server address", async () => {
    const app = testApp({ snapshot: snapshot([]), supportsManagedServer: false });
    const enroll = vi
      .spyOn(app.actions, "requestRuntimeAccess")
      .mockResolvedValue(request);
    renderIn(app, <SetupScreen onDone={vi.fn()} />);
    const invite = "https://my-node.example:8787";
    await userEvent.type(
      screen.getByRole("textbox", { name: "Server address" }),
      invite,
    );
    await userEvent.click(screen.getByRole("button", { name: "Request access" }));
    expect(enroll).toHaveBeenCalledWith(invite);
    expect(
      await screen.findByRole("heading", { name: "Waiting for access" }),
    ).toBeVisible();
  });

  it("reviews an invitation before sending an access request", async () => {
    const app = testApp({ snapshot: snapshot([]), supportsManagedServer: false });
    const enroll = vi
      .spyOn(app.actions, "requestRuntimeAccess")
      .mockResolvedValue(request);
    const link = inviteLink();
    renderIn(app, <SetupScreen onDone={vi.fn()} />);

    fireEvent.change(screen.getByRole("textbox", { name: "Server address" }), {
      target: { value: link },
    });
    await userEvent.click(screen.getByRole("button", { name: "Request access" }));

    expect(enroll).not.toHaveBeenCalled();
    expect(screen.getByText("Workshop Node invited this device.")).toBeVisible();
    expect(
      screen.getByText("Full node access after the administrator approves this device"),
    ).toBeVisible();
    expect(
      screen.getByText("https://my-node.example:8787/api/v0/graphql"),
    ).toBeVisible();
    expect(
      screen.getByText("Accepting sends an access request. It does not grant access by itself."),
    ).toBeVisible();

    await userEvent.click(screen.getByRole("button", { name: "Accept invitation" }));

    expect(enroll).toHaveBeenCalledWith(link);
    expect(
      await screen.findByRole("heading", { name: "Waiting for access" }),
    ).toBeVisible();
  });

  it("refuses an expired invitation before requesting access", async () => {
    const app = testApp({ snapshot: snapshot([]), supportsManagedServer: false });
    const enroll = vi.spyOn(app.actions, "requestRuntimeAccess");
    renderIn(app, <SetupScreen onDone={vi.fn()} />);

    fireEvent.change(screen.getByRole("textbox", { name: "Server address" }), {
      target: {
        value: inviteLink(
          "2020-01-01T00:00:00.000Z",
          "2020-01-01T01:00:00.000Z",
        ),
      },
    });
    await userEvent.click(screen.getByRole("button", { name: "Request access" }));

    expect(screen.getByText("This invitation has expired.")).toBeVisible();
    expect(screen.getByRole("button", { name: "Accept invitation" })).toBeDisabled();
    expect(enroll).not.toHaveBeenCalled();
  });

  it("waits for approval and the requested secure route, then completes directly on that node", async () => {
    const app = testApp({ snapshot: snapshot([]), supportsManagedServer: false });
    const enroll = vi
      .spyOn(app.actions, "requestRuntimeAccess")
      .mockResolvedValue(request);
    const config = vi.spyOn(app.actions, "changeConfig");
    const onDone = vi.fn();
    renderIn(app, <SetupScreen onDone={onDone} />);
    expect(screen.queryByText("Local node")).not.toBeInTheDocument();
    await userEvent.type(
      screen.getByRole("textbox", { name: "Server address" }),
      "https://my-node.example:8787{enter}",
    );
    expect(enroll).toHaveBeenCalledWith("https://my-node.example:8787");
    expect(
      await screen.findByRole("heading", { name: "Waiting for access" }),
    ).toBeVisible();
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    expect(onDone).not.toHaveBeenCalled();
    act(() => publishSnapshot(app, snapshot([{ ...request, state: "approved" }])));
    expect(
      screen.getByRole("heading", { name: "Connecting to your node" }),
    ).toBeVisible();
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    const ready = snapshot([], true);
    act(() => publishSnapshot(app, ready));
    await userEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(onDone).toHaveBeenCalledWith(ready, request.nodeDid);
    expect(config).not.toHaveBeenCalled();
    expect(screen.queryByText("Choose an inference provider")).not.toBeInTheDocument();
  });

  it("continues by itself once the approved connection is ready", async () => {
    const app = testApp({
      snapshot: snapshot([request]),
      supportsManagedServer: false,
    });
    const onDone = vi.fn();
    renderIn(app, <SetupScreen onDone={onDone} />);
    await userEvent.click(
      screen.getByRole("button", { name: "View request to did:key:target" }),
    );
    vi.useFakeTimers();
    try {
      const ready = snapshot([{ ...request, state: "approved" }], true);
      act(() => publishSnapshot(app, ready));
      expect(
        screen.getByRole("heading", { name: "Connected to your node" }),
      ).toBeVisible();
      expect(onDone).not.toHaveBeenCalled();
      act(() => vi.advanceTimersByTime(SETUP_COMPLETE_DWELL_MS));
      expect(onDone).toHaveBeenCalledTimes(1);
      expect(onDone).toHaveBeenCalledWith(ready, request.nodeDid);
    } finally {
      vi.useRealTimers();
    }
  });

  it("says waiting, then approval received, not no access, while the node still refuses", async () => {
    const app = testApp({
      snapshot: snapshot([request]),
      supportsManagedServer: false,
    });
    renderIn(app, <SetupScreen onDone={vi.fn()} />);
    await userEvent.click(
      screen.getByRole("button", { name: "View request to did:key:target" }),
    );
    const refused = (state: string): DesktopClientSnapshot => {
      const next = snapshot([{ ...request, state }]);
      const target = next.client!.deployments[1] as { runtimeConnection: string };
      target.runtimeConnection = "refused";
      return next;
    };
    act(() => publishSnapshot(app, refused("pending")));
    expect(screen.getByRole("heading", { name: "Waiting for access" })).toBeVisible();
    expect(screen.queryByRole("alert")).toBeNull();
    act(() => publishSnapshot(app, refused("approved")));
    expect(
      screen.getByRole("heading", { name: "Connecting to your node" }),
    ).toBeVisible();
    expect(screen.getByText(/Approval received/)).toBeVisible();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("says no access again when the refusal outlasts the approval", async () => {
    const app = testApp({
      snapshot: snapshot([request]),
      supportsManagedServer: false,
    });
    renderIn(app, <SetupScreen onDone={vi.fn()} />);
    await userEvent.click(
      screen.getByRole("button", { name: "View request to did:key:target" }),
    );
    vi.useFakeTimers();
    try {
      const next = snapshot([{ ...request, state: "approved" }]);
      (next.client!.deployments[1] as { runtimeConnection: string }).runtimeConnection =
        "refused";
      act(() => publishSnapshot(app, next));
      expect(screen.queryByRole("alert")).toBeNull();
      act(() => vi.advanceTimersByTime(15_000));
      expect(screen.getByRole("alert").textContent).toContain(
        "This device has no access",
      );
    } finally {
      vi.useRealTimers();
    }
  });

  it("says the node declined this device and waits on a new request", async () => {
    const app = testApp({
      snapshot: snapshot([request]),
      supportsManagedServer: false,
    });
    const renewed = { ...request, requestId: "request-again" };
    const ask = vi
      .spyOn(app.actions, "requestRuntimeAccess")
      .mockResolvedValue(renewed);
    renderIn(app, <SetupScreen onDone={vi.fn()} />);
    await userEvent.click(
      screen.getByRole("button", { name: "View request to did:key:target" }),
    );
    const address = "https://my-node.example:8787/api/v0/graphql";
    const at = (requests: ClientAccessRequestView[], connection: string) => {
      const next = snapshot(requests);
      Object.assign(next.client!.deployments[1]!, {
        graphql: address,
        runtimeConnection: connection,
      });
      return next;
    };
    act(() => publishSnapshot(app, at([{ ...request, state: "rejected" }], "refused")));
    expect(screen.getByRole("heading", { name: "Access declined" })).toBeVisible();
    const sentence =
      "My computer declined this device. Request access again, then ask its owner to approve.";
    expect(screen.getByRole("alert")).toHaveTextContent(sentence);
    /* said once, by the alert, not again under the title */
    expect(screen.getAllByText(sentence)).toHaveLength(1);
    /* there is no way on but a new request */
    expect(screen.queryByRole("button", { name: "Continue" })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Request access again" }));
    expect(ask).toHaveBeenCalledWith(address);
    act(() => publishSnapshot(app, at([renewed], "refused")));
    expect(screen.getByRole("heading", { name: "Waiting for access" })).toBeVisible();
    expect(screen.getByText(renewed.requestId)).toBeInTheDocument();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(
      screen.queryByRole("button", { name: "Request access again" }),
    ).not.toBeInTheDocument();
  });

  it("files one new request however often it is asked, and waits on it", async () => {
    const app = testApp({
      snapshot: snapshot([request]),
      supportsManagedServer: false,
    });
    let finish!: (value: ClientAccessRequestView) => void;
    const ask = vi.spyOn(app.actions, "requestRuntimeAccess").mockReturnValue(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    renderIn(app, <SetupScreen onDone={vi.fn()} />);
    await userEvent.click(
      screen.getByRole("button", { name: "View request to did:key:target" }),
    );
    const declined = snapshot([{ ...request, state: "rejected" }]);
    Object.assign(declined.client!.deployments[1]!, {
      graphql: "https://my-node.example:8787/api/v0/graphql",
      runtimeConnection: "refused",
    });
    act(() => publishSnapshot(app, declined));
    const again = screen.getByRole("button", { name: "Request access again" });
    await userEvent.click(again);
    expect(screen.getByRole("button", { name: "Requesting…" })).toBeDisabled();
    await userEvent.click(screen.getByRole("button", { name: "Requesting…" }));
    await act(async () => finish({ ...request, requestId: "request-again" }));
    /* the new request is not listed yet: it waits, with nothing to ask again */
    expect(screen.getByRole("heading", { name: "Waiting for access" })).toBeVisible();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(
      screen.queryByRole("button", { name: "Request access again" }),
    ).not.toBeInTheDocument();
    expect(ask).toHaveBeenCalledTimes(1);
  });

  it("says access was revoked and stops trying the node", () => {
    vi.useFakeTimers();
    try {
      const revoked = snapshot([{ ...request, state: "revoked" }]);
      Object.assign(revoked.client!.deployments[1]!, {
        graphql: "https://my-node.example:8787/api/v0/graphql",
        runtimeConnection: "refused",
      });
      const app = testApp({ snapshot: revoked, supportsManagedServer: false });
      const reconnect = vi.fn(async () => null);
      app.actions.reconnectNode = reconnect;
      renderIn(app, <SetupScreen onDone={vi.fn()} />);
      fireEvent.click(
        screen.getByRole("button", { name: "View request to did:key:target" }),
      );
      expect(screen.getByRole("heading", { name: "Access revoked" })).toBeVisible();
      const sentence =
        "This device has no access. Ask the administrator to approve a new request.";
      expect(screen.getByRole("alert")).toHaveTextContent(sentence);
      expect(screen.getAllByText(sentence)).toHaveLength(1);
      expect(
        screen.queryByRole("button", { name: "Continue" }),
      ).not.toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: "Request access again" }),
      ).toBeVisible();
      act(() => vi.advanceTimersByTime(15_000));
      expect(reconnect).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it("tries the node again every few seconds while it waits", () => {
    vi.useFakeTimers();
    try {
      const app = testApp({
        snapshot: snapshot([request]),
        supportsManagedServer: false,
      });
      const reconnect = vi.fn(async () => null);
      app.actions.reconnectNode = reconnect;
      renderIn(app, <SetupScreen onDone={vi.fn()} />);
      fireEvent.click(
        screen.getByRole("button", { name: "View request to did:key:target" }),
      );
      act(() => vi.advanceTimersByTime(5_000));
      expect(reconnect).toHaveBeenCalledWith(request.nodeDid);
      act(() =>
        publishSnapshot(app, snapshot([{ ...request, state: "approved" }], true)),
      );
      const calls = reconnect.mock.calls.length;
      act(() => vi.advanceTimersByTime(15_000));
      expect(reconnect.mock.calls.length).toBe(calls);
    } finally {
      vi.useRealTimers();
    }
  });

  it("leaves a connection ready when the screen opens to Continue", async () => {
    const app = testApp({
      snapshot: snapshot([{ ...request, state: "approved" }], true),
      supportsManagedServer: false,
    });
    const onDone = vi.fn();
    renderIn(app, <SetupScreen onDone={onDone} />);
    await userEvent.click(
      screen.getByRole("button", { name: "View request to did:key:target" }),
    );
    vi.useFakeTimers();
    try {
      act(() => vi.advanceTimersByTime(SETUP_COMPLETE_DWELL_MS * 2));
      expect(onDone).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it("offers a saved pending request and never treats disappearance as approval", async () => {
    const app = testApp({
      snapshot: snapshot([request]),
      supportsManagedServer: false,
    });
    const onDone = vi.fn();
    renderIn(app, <SetupScreen onDone={onDone} />);
    await userEvent.click(
      screen.getByRole("button", { name: "View request to did:key:target" }),
    );
    expect(
      await screen.findByRole("heading", { name: "Waiting for access" }),
    ).toBeVisible();
    act(() => publishSnapshot(app, snapshot([])));
    expect(screen.getByText(/request is no longer listed/i)).toBeVisible();
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    expect(onDone).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(screen.getByRole("button", { name: "Request access" })).toBeVisible();
  });

  it("offers a ready connection that arrives while the welcome screen is open", async () => {
    const app = testApp({ snapshot: snapshot([]), supportsManagedServer: false });
    const onDone = vi.fn();
    renderIn(app, <SetupScreen onDone={onDone} />);
    const ready = snapshot([], true);
    act(() => publishSnapshot(app, ready));
    await userEvent.click(
      screen.getByRole("button", { name: "Continue with My computer" }),
    );
    expect(onDone).toHaveBeenCalledWith(ready, request.nodeDid);
  });

  it("lets the user choose among saved requests instead of resuming the first ID", async () => {
    const other = {
      ...request,
      requestId: "a-first",
      nodeDid: "did:key:other",
    };
    const app = testApp({
      snapshot: snapshot([other, request]),
      supportsManagedServer: false,
    });
    renderIn(app, <SetupScreen onDone={vi.fn()} />);
    expect(screen.getByRole("heading", { name: "Connect to your node" })).toBeVisible();
    await userEvent.click(
      screen.getByRole("button", { name: "View request to did:key:target" }),
    );
    expect(screen.getByRole("heading", { name: "Waiting for access" })).toBeVisible();
    expect(screen.getByText("My computer", { exact: true })).toBeVisible();
  });

  it("distinguishes unreadable approval state", async () => {
    const app = testApp({
      snapshot: snapshot([request]),
      supportsManagedServer: false,
    });
    renderIn(app, <SetupScreen onDone={vi.fn()} />);
    await userEvent.click(
      screen.getByRole("button", { name: "View request to did:key:target" }),
    );
    expect(screen.getByRole("status")).toHaveAttribute("aria-live", "polite");
    act(() => publishSnapshot(app, snapshot(null)));
    expect(screen.getByRole("heading", { name: "Checking access" })).toBeVisible();
    expect(
      screen.getByText("Approval status is unavailable. Refresh to check again."),
    ).toBeVisible();
    expect(screen.getByRole("button", { name: "Refresh status" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
  });

  it("keeps a pending send on the address form without claiming the server is connected", async () => {
    const app = testApp({ snapshot: snapshot([]), supportsManagedServer: false });
    let finish!: (value: ClientAccessRequestView) => void;
    vi.spyOn(app.actions, "requestRuntimeAccess").mockReturnValue(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    renderIn(app, <SetupScreen onDone={vi.fn()} />);
    await userEvent.type(
      screen.getByRole("textbox", { name: "Server address" }),
      "https://my-node.example:8787",
    );
    await userEvent.click(screen.getByRole("button", { name: "Request access" }));
    expect(screen.getByRole("heading", { name: "Connect to your node" })).toBeVisible();
    expect(screen.getByTestId("setup-next")).toBeDisabled();
    expect(screen.queryByText("Connect to server")).not.toBeInTheDocument();
    await act(async () => finish(request));
    expect(screen.getByRole("heading", { name: "Waiting for access" })).toBeVisible();
  });

  it("keeps enrollment errors retryable without configuring another node", async () => {
    const app = testApp({ snapshot: snapshot([]), supportsManagedServer: false });
    vi.spyOn(app.actions, "requestRuntimeAccess").mockImplementation(async () => {
      act(() => publishSnapshot(app, snapshot([request])));
      throw new Error("Address unavailable");
    });
    const onDone = vi.fn();
    renderIn(app, <SetupScreen onDone={onDone} />);
    await userEvent.type(
      screen.getByRole("textbox", { name: "Server address" }),
      "https://my-node.example:8787",
    );
    await userEvent.click(screen.getByRole("button", { name: "Request access" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Address unavailable");
    expect(screen.getByRole("button", { name: "Request access" })).toBeEnabled();
    expect(
      screen.getByRole("button", { name: "View request to did:key:target" }),
    ).toBeVisible();
    expect(screen.getByRole("heading", { name: "Connect to your node" })).toBeVisible();
    expect(onDone).not.toHaveBeenCalled();
  });
  it("keeps saved node choices disabled while submitting access", async () => {
    const app = testApp({
      snapshot: snapshot([request], true),
      supportsManagedServer: false,
    });
    let finish!: (value: ClientAccessRequestView) => void;
    vi.spyOn(app.actions, "requestRuntimeAccess").mockReturnValue(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    renderIn(app, <SetupScreen onDone={vi.fn()} />);
    await userEvent.type(
      screen.getByRole("textbox", { name: "Server address" }),
      "https://other.example",
    );
    await userEvent.click(screen.getByRole("button", { name: "Request access" }));
    expect(
      screen.getByRole("button", { name: "View request to did:key:target" }),
    ).toBeDisabled();
    expect(
      screen.getByRole("button", { name: "Continue with My computer" }),
    ).toBeDisabled();
    await act(async () => finish(request));
  });
  it("lists a waiting request among the remote nodes, until its node takes its place", () => {
    const waiting = snapshot([request]);
    waiting.client!.deployments = [deployment];
    const app = testApp({ snapshot: waiting, supportsManagedServer: false });
    renderIn(app, <AgentsScreen />);
    const remote = screen
      .getByRole("heading", { name: /Remote nodes/ })
      .closest("section")!;
    const row = within(remote).getByTestId("pending-node");
    expect(row).toHaveTextContent(request.nodeDid);
    expect(row).toHaveTextContent(`Waiting for ${request.nodeDid} to accept`);
    /* a request on its way is not "nothing paired" */
    expect(screen.queryByText("No remote nodes paired.")).not.toBeInTheDocument();

    /* once the node is listed, its own row stands in the request's place */
    act(() =>
      publishSnapshot(app, snapshot([{ ...request, state: "approved" }], true)),
    );
    expect(screen.queryByTestId("pending-node")).not.toBeInTheDocument();
    expect(within(remote).getByText("My computer")).toBeVisible();
  });
});

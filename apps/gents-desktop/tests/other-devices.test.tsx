import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { renderIn, testApp } from "./app-fixture";
import type {
  DesktopApiAdapter,
  ManagedServerStatus,
  NodeReachView,
} from "@source-inc/gents-desktop-client";
import { OtherDevices } from "../src/ui/screens/agent/OtherDevices";

const originalPointerEvent = window.PointerEvent;
beforeAll(() => {
  window.PointerEvent = MouseEvent as typeof PointerEvent;
});
afterAll(() => {
  window.PointerEvent = originalPointerEvent;
});

const running: ManagedServerStatus = {
  state: "running",
  autoStart: true,
  nodeName: "Workshop Node",
  nodeDid: "did:key:node",
  graphql: "http://127.0.0.1:9191/graphql",
  effectiveToolCeiling: "readwrite",
  effectiveToolRoot: "/Users/test",
  suggestedToolRoot: "/Users/test",
  pairingReady: true,
  approvalRequired: false,
  runtimeBooting: false,
  error: null,
};

const lan = { address: "192.168.99.26", interface: "Ethernet" };
const tailnet = { address: "100.64.0.7", interface: "tailscale0" };

function apiReaching(...views: NodeReachView[]) {
  const managedServerReach = vi.fn<() => Promise<NodeReachView>>();
  for (const view of views) managedServerReach.mockResolvedValueOnce(view);
  managedServerReach.mockResolvedValue(views[views.length - 1]!);
  return {
    managedServerStatus: vi.fn(async () => running),
    managedServerReach,
    setManagedServerReach: vi.fn(async () => running),
  } as unknown as DesktopApiAdapter;
}

describe("letting other devices reach the local node", () => {
  it("listens on the computer's address and shows the address a phone enters", async () => {
    const user = userEvent.setup();
    const api = apiReaching(
      { listenAddress: null, port: 9191, offered: [lan], advertisedAddress: null },
      {
        listenAddress: lan.address,
        port: 9191,
        offered: [lan],
        advertisedAddress: null,
      },
    );
    renderIn(testApp({ api }), <OtherDevices nodeDid="did:key:node" />);

    await user.click(
      await screen.findByRole("switch", { name: "Allow devices on this network" }),
    );

    expect(api.setManagedServerReach).toHaveBeenCalledWith(lan.address);
    expect(await screen.findByText("http://192.168.99.26:9191")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Copy node address" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("img", { name: "QR code for http://192.168.99.26:9191" }),
    ).toBeInTheDocument();
  });

  it("returns the node to this computer only", async () => {
    const user = userEvent.setup();
    const api = apiReaching(
      {
        listenAddress: lan.address,
        port: 9191,
        offered: [lan],
        advertisedAddress: null,
      },
      { listenAddress: null, port: 9191, offered: [lan], advertisedAddress: null },
    );
    renderIn(testApp({ api }), <OtherDevices nodeDid="did:key:node" />);
    expect(await screen.findByText("http://192.168.99.26:9191")).toBeInTheDocument();

    await user.click(
      screen.getByRole("switch", { name: "Allow devices on this network" }),
    );

    expect(api.setManagedServerReach).toHaveBeenCalledWith(null);
    expect(
      await screen.findByRole("switch", { name: "Allow devices on this network" }),
    ).not.toBeChecked();
    expect(screen.queryByText("http://192.168.99.26:9191")).not.toBeInTheDocument();
  });

  it("listens on the network the person picks", async () => {
    const user = userEvent.setup();
    const api = apiReaching({
      listenAddress: null,
      port: 9191,
      offered: [lan, tailnet],
      advertisedAddress: null,
    });
    renderIn(testApp({ api }), <OtherDevices nodeDid="did:key:node" />);

    await user.click(await screen.findByRole("combobox", { name: "Network" }));
    await user.click(await screen.findByRole("option", { name: /100\.64\.0\.7/ }));
    expect(api.setManagedServerReach).not.toHaveBeenCalled();
    await user.click(
      screen.getByRole("switch", { name: "Allow devices on this network" }),
    );

    expect(api.setManagedServerReach).toHaveBeenCalledWith(tailnet.address);
  });

  it("cannot be turned on off a private network", async () => {
    const api = apiReaching({
      listenAddress: null,
      port: 9191,
      offered: [],
      advertisedAddress: null,
    });
    renderIn(testApp({ api }), <OtherDevices nodeDid="did:key:node" />);

    expect(
      await screen.findByText(/This computer isn't on a private network/),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("switch", { name: "Allow devices on this network" }),
    ).toHaveAttribute("aria-disabled", "true");
  });

  it("keeps saying why a change failed after reading the node again", async () => {
    const user = userEvent.setup();
    const api = apiReaching({
      listenAddress: null,
      port: 9191,
      offered: [lan],
      advertisedAddress: null,
    });
    vi.mocked(api.setManagedServerReach!).mockRejectedValue(
      new Error("192.168.99.26 is not an address of this computer"),
    );
    renderIn(testApp({ api }), <OtherDevices nodeDid="did:key:node" />);

    await user.click(
      await screen.findByRole("switch", { name: "Allow devices on this network" }),
    );

    expect(
      await screen.findByText("192.168.99.26 is not an address of this computer"),
    ).toBeInTheDocument();
  });

  it("says when the computer no longer has the address the node listens on", async () => {
    const api = apiReaching({
      listenAddress: "10.0.0.5",
      port: 9191,
      offered: [lan],
      advertisedAddress: null,
    });
    renderIn(testApp({ api }), <OtherDevices nodeDid="did:key:node" />);

    expect(
      await screen.findByText(/This computer no longer has 10\.0\.0\.5/),
    ).toBeInTheDocument();
    expect(screen.queryByText("http://10.0.0.5:9191")).not.toBeInTheDocument();
  });

  it("shows the address the node advertises, as when a port forward fronts it", async () => {
    const api = apiReaching({
      listenAddress: null,
      port: 9191,
      offered: [{ address: "172.29.92.134", interface: "eth0" }],
      advertisedAddress: "http://192.168.99.26:9191",
    });
    renderIn(testApp({ api }), <OtherDevices nodeDid="did:key:node" />);

    expect(
      await screen.findByRole("img", { name: "QR code for http://192.168.99.26:9191" }),
    ).toBeInTheDocument();
    expect(screen.getByText("http://192.168.99.26:9191")).toBeInTheDocument();
    expect(
      screen.queryByRole("switch", { name: "Allow devices on this network" }),
    ).not.toBeInTheDocument();
  });

  it("creates a signed invitation link to share", async () => {
    const user = userEvent.setup();
    const api = apiReaching({
      listenAddress: lan.address,
      port: 9191,
      offered: [lan],
      advertisedAddress: null,
    });
    const query = new URLSearchParams({
      v: "1",
      id: "invite-1",
      node: "did:key:node",
      admin: "did:key:admin",
      graphql: "http://192.168.99.26:9191/api/v0/graphql",
      label: "Workshop Node",
      scope: "node",
      issued: new Date().toISOString(),
      expires: new Date(Date.now() + 3600000).toISOString(),
      sig: "c2lnbmF0dXJl",
    });
    const link = `gents://invite?${query}`;
    api.createRuntimeInvite = vi.fn(async () => link);
    renderIn(
      testApp({ api, snapshot: { client: { deployments: [] } } }),
      <OtherDevices nodeDid="did:key:node" />,
    );

    await user.click(await screen.findByRole("button", { name: "Create invitation" }));

    expect(api.createRuntimeInvite).toHaveBeenCalledWith("did:key:node");
    expect(await screen.findByText(link)).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Copy invitation link" }),
    ).toBeInTheDocument();
    expect(screen.getByText(/Expires/)).toBeInTheDocument();
    expect(screen.getByText(/full node access/)).toBeInTheDocument();

    vi.mocked(api.createRuntimeInvite).mockRejectedValueOnce(new Error("Disconnected"));
    await user.click(screen.getByRole("button", { name: "New invitation" }));
    expect(await screen.findByText(/Disconnected/)).toBeInTheDocument();
    expect(screen.getByText(link)).toBeInTheDocument();

    query.set("node", "did:key:another");
    api.createRuntimeInvite = vi.fn(async () => `gents://invite?${query}`);
    await user.click(screen.getByRole("button", { name: "New invitation" }));
    expect(
      await screen.findByText(/Could not create a current invitation/),
    ).toBeInTheDocument();
    expect(screen.getByText(link)).toBeInTheDocument();
    expect(screen.queryByText(`gents://invite?${query}`)).toBeNull();
  });
});

import { Profiler } from "react";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { DesktopApp } from "@/hooks/desktopApp";
import { renderIn, renderRouted, testApp } from "./app-fixture";
import { navigate, parseRoute, pathFor } from "@/ui/lib/router";

const toast = vi.hoisted(() => vi.fn());
vi.mock("sonner", () => ({ toast }));

import type {
  DeploymentView,
  ManagedServerAuthorityInput,
  ManagedServerStatus,
} from "@source-inc/gents-desktop-client";
import { DEFAULT_NODE_NAME } from "@source-inc/gents-desktop-fleet";
import { AgentsScreen, LocalNodeSettings } from "@/ui/screens/AgentsScreen";
import { SetupScreen } from "@/ui/screens/setup/SetupScreen";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";

const FORGE_DID = "did:key:z6MkForgeIdentity0123456789";
const forgeBootstrap = {
  ...bootstrap,
  initNodeName: "Forge",
  initNodeDid: FORGE_DID,
};
const forge: DeploymentView = {
  ...deployment,

  label: "Forge",
  nodeDid: FORGE_DID,
  local: true,
  nodeConfig: { node_did: FORGE_DID, display_name: "Forge" },
  node: {
    ...deployment.node,
    nodeDid: FORGE_DID,
    displayName: "Forge",
  },
};
const remote: DeploymentView = {
  ...deployment,

  label: "Remote",
  nodeDid: "did:key:z6MkRemote",
  local: false,
  node: {
    ...deployment.node,
    nodeDid: "did:key:z6MkRemote",
    displayName: "Remote",
  },
};

function inviteLink() {
  return `gents://invite?${new URLSearchParams({
    v: "1",
    id: "invite-1",
    node: "did:key:z6MkInvited",
    admin: "did:key:admin",
    graphql: "https://invited.example/api/v0/graphql",
    label: "Invited node",
    scope: "node",
    issued: "2030-01-01T00:00:00.000Z",
    expires: "2030-01-01T01:00:00.000Z",
    sig: "c2lnbmF0dXJl",
  })}`;
}

function status(overrides: Partial<ManagedServerStatus> = {}): ManagedServerStatus {
  return {
    state: "running",
    autoStart: true,
    nodeName: "Forge",
    nodeDid: FORGE_DID,
    graphql: null,
    effectiveToolCeiling: "readwrite",
    effectiveToolRoot: "/tmp/work",
    suggestedToolRoot: "/tmp",
    pairingReady: true,
    approvalRequired: false,
    runtimeBooting: false,
    error: null,
    ...overrides,
  };
}

function fleet(listed: DeploymentView[], read: string[] = []) {
  const api = {
    managedServerStatus: vi.fn(async () => status()),
    startManagedServer: vi.fn(async () => status()),
    fetchDesktopSnapshot: vi.fn(async () => ({
      bootstrap: forgeBootstrap,
      client: { deployments: listed, operatorConfigAuthoritativeNodeDids: read },
    })),
    requestRuntimeAccess: vi.fn(async (_address: string) => ({
      requestId: "request-1",
    })),
    initLocalStandardRuntime: vi.fn(),
    renameRuntime: vi.fn(async () => ({
      bootstrap: forgeBootstrap,
      client: { deployments: listed },
    })),
  };
  const app = testApp({
    api,
    snapshot: {
      bootstrap: forgeBootstrap,
      client: { deployments: listed, operatorConfigAuthoritativeNodeDids: read },
    },
    reportFailure: toast,
  });
  return { api, app };
}

async function openAddAgent(app: DesktopApp) {
  renderIn(app, <AgentsScreen />);
  await userEvent.click(screen.getByRole("button", { name: /Add node/ }));
  return screen.findByRole("dialog");
}

beforeEach(() => vi.clearAllMocks());

describe("Add node enrollment", () => {
  it("offers local setup after a remote-only enrollment and can return to the node list", async () => {
    const { app } = fleet([remote]);
    const snapshot = app.stores.client.getState().snapshot!;
    app.stores.client.setState({
      snapshot: {
        ...snapshot,
        bootstrap: {
          ...snapshot.bootstrap,
          initConfigStatus: "absent",
          initNodeDid: null,
          nodeHomeExists: false,
        },
      },
    });
    renderIn(app, <AgentsScreen />);
    await userEvent.click(screen.getByRole("button", { name: "Set up local node" }));
    expect(screen.getByText("Local node")).toBeVisible();
    expect(screen.queryByText("Remote connect")).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: /Back/ }));
    expect(screen.getByText("Remote")).toBeVisible();
  });

  const absentLocal = (app: DesktopApp) => {
    const snapshot = app.stores.client.getState().snapshot!;
    app.stores.client.setState({
      snapshot: {
        ...snapshot,
        bootstrap: {
          ...snapshot.bootstrap,
          initConfigStatus: "absent",
          initNodeDid: null,
          nodeHomeExists: false,
        },
      },
    });
  };
  /* the sessions page, then whatever place the menu bar menu opened */
  const fromSessions = (app: DesktopApp, place: string, drawn = () => {}) => {
    const view = renderRouted(app, { name: "sessions" }, (route) =>
      route.name === "localNodeSetup" ? (
        <Profiler id="setup" onRender={drawn}>
          <AgentsScreen setUpLocal />
        </Profiler>
      ) : route.name === "localNodeSettings" ? (
        <LocalNodeSettings item={route.item} />
      ) : route.name === "nodes" ? (
        <AgentsScreen />
      ) : (
        <p>{pathFor(route)}</p>
      ),
    );
    act(() => navigate(parseRoute(place)));
    return view;
  };

  it("keeps setup opened from its own place open while setup configures the node", async () => {
    const { app } = fleet([remote]);
    absentLocal(app);
    const { nav } = fromSessions(app, "/local-node/setup");
    expect(screen.getByText("Local node")).toBeVisible();
    expect(screen.queryByText("Remote")).not.toBeInTheDocument();

    /* what setup's own provisioning does to the snapshot */
    act(() => {
      const snapshot = app.stores.client.getState().snapshot!;
      app.stores.client.setState({
        snapshot: {
          ...snapshot,
          bootstrap: {
            ...snapshot.bootstrap,
            initConfigStatus: "configured",
            initNodeDid: FORGE_DID,
          },
        },
      });
    });
    expect(screen.getByText("Local node")).toBeVisible();
    expect(screen.queryByText("Remote")).not.toBeInTheDocument();
    expect(nav().route).toEqual({ name: "localNodeSetup" });

    await userEvent.click(screen.getByRole("button", { name: /Back/ }));
    expect(screen.getByText("Remote")).toBeVisible();
    expect(nav().route).toEqual({ name: "nodes" });
    act(() => nav().back());
    expect(nav().route).toEqual({ name: "sessions" });
  });

  it("gives way to the local node's own page once it is configured", () => {
    const { app } = fleet([forge]);
    const frames: boolean[] = [];
    const { nav } = fromSessions(app, "/local-node/setup", () =>
      frames.push(screen.queryByTestId("agents-screen") !== null),
    );
    /* the nodes page never shows on the way */
    expect([...new Set(frames)]).toEqual([false]);
    expect(nav().route).toEqual({
      name: "agent",
      nodeDid: FORGE_DID,
      section: "agent",
    });
    act(() => nav().back());
    expect(nav().route).toEqual({ name: "sessions" });
  });

  it("opens the local node's settings where its row's Configure goes", () => {
    /* its configuration unread here, so its row asks for no setup */
    const { app } = fleet([forge]);
    const { nav } = fromSessions(app, "/local-node/settings");
    expect(nav().route).toEqual({
      name: "agent",
      nodeDid: FORGE_DID,
      section: "agent",
    });
    act(() => nav().back());
    expect(nav().route).toEqual({ name: "sessions" });
  });

  it("opens the local node's inference while its row says setup is needed", () => {
    /* read here, with no inference set up */
    const { app } = fleet([forge], [FORGE_DID]);
    const { nav } = fromSessions(app, "/local-node/settings");
    expect(nav().route).toEqual({
      name: "agent",
      nodeDid: FORGE_DID,
      section: "inference",
    });
  });

  it("opens the row a link is for, also while setup is needed", () => {
    const { app } = fleet([forge], [FORGE_DID]);
    const { nav } = fromSessions(app, "/local-node/settings/host-access");
    expect(nav().route).toEqual({
      name: "agent",
      nodeDid: FORGE_DID,
      section: "agent",
      item: "host-access",
    });
    act(() => nav().back());
    expect(nav().route).toEqual({ name: "sessions" });
  });

  it("opens the nodes page for settings when this machine has no node", () => {
    const { app } = fleet([remote]);
    absentLocal(app);
    const { nav } = fromSessions(app, "/local-node/settings");
    expect(nav().route).toEqual({ name: "nodes" });
  });

  it.each([[forge], [remote]])(
    "does not offer local reconnect for existing or removed local agents",
    async (listed) => {
      const { api, app } = fleet([listed]);
      const dialog = await openAddAgent(app);
      expect(
        within(dialog).queryByRole("button", { name: /reconnect/i }),
      ).not.toBeInTheDocument();
      expect(
        within(dialog).queryByRole("radio", { name: /Local node/ }),
      ).not.toBeInTheDocument();
      expect(within(dialog).getByLabelText("Node server address")).toBeInTheDocument();
      expect(api.startManagedServer).not.toHaveBeenCalled();
      expect(api.initLocalStandardRuntime).not.toHaveBeenCalled();
    },
  );

  it("hides impossible Remove for the managed runtime", async () => {
    const { app } = fleet([forge]);
    renderIn(app, <AgentsScreen />);
    await userEvent.click(screen.getByRole("button", { name: "Forge actions" }));
    expect(await screen.findByRole("menuitem", { name: "Rename" })).toBeInTheDocument();
    expect(
      screen.queryByRole("menuitem", { name: "Remove connection" }),
    ).not.toBeInTheDocument();
  });

  it("retains Remove for a remote enrolled peer", async () => {
    const { app } = fleet([remote]);
    renderIn(app, <AgentsScreen />);
    await userEvent.click(screen.getByRole("button", { name: "Remote actions" }));
    expect(
      await screen.findByRole("menuitem", { name: "Remove connection" }),
    ).toBeInTheDocument();
  });

  it("shows a failed request's reason, and opens clean the next time", async () => {
    const { api, app } = fleet([forge]);
    api.requestRuntimeAccess.mockRejectedValueOnce(new Error("server refused"));
    let dialog = await openAddAgent(app);
    await userEvent.type(
      within(dialog).getByLabelText("Node server address"),
      "server.example:9191",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Request access" }),
    );
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "server refused",
    );
    await userEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    await userEvent.click(screen.getByRole("button", { name: /Add node/ }));
    dialog = await screen.findByRole("dialog");
    expect(within(dialog).queryByRole("alert")).not.toBeInTheDocument();
  });

  it("retains initial remote enrollment", async () => {
    const { api, app } = fleet([forge]);
    api.requestRuntimeAccess.mockResolvedValue({ requestId: "request-1" });
    const dialog = await openAddAgent(app);
    await userEvent.type(
      within(dialog).getByLabelText("Node server address"),
      "server.example:9191",
    );
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Request access" }),
    );
    await waitFor(() =>
      expect(api.requestRuntimeAccess).toHaveBeenCalledWith("server.example:9191"),
    );
    expect(api.fetchDesktopSnapshot).toHaveBeenCalled();
  });

  it("reviews an invitation before requesting access from Add node", async () => {
    const { api, app } = fleet([forge]);
    api.requestRuntimeAccess.mockResolvedValue({ requestId: "request-1" });
    const link = inviteLink();
    const dialog = await openAddAgent(app);

    fireEvent.change(within(dialog).getByLabelText("Node server address"), {
      target: { value: link },
    });
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Request access" }),
    );

    expect(api.requestRuntimeAccess).not.toHaveBeenCalled();
    expect(within(dialog).getByText("Invited node invited this device.")).toBeVisible();
    await userEvent.click(
      within(dialog).getByRole("button", { name: "Accept invitation" }),
    );

    await waitFor(() => expect(api.requestRuntimeAccess).toHaveBeenCalledWith(link));
  });
});

describe("the local node's Setup needed", () => {
  it("shows once the node's configuration is read and it has no inference", async () => {
    const { app } = fleet([forge], [forge.nodeDid]);
    renderIn(app, <AgentsScreen />);
    expect(await screen.findByRole("button", { name: "Setup needed" })).toBeVisible();
  });

  it("does not show before the configuration is read: what it lacks is unread", async () => {
    const { app } = fleet([{ ...forge, inferenceBackends: [] }]);
    renderIn(app, <AgentsScreen />);
    expect(await screen.findByText("Forge")).toBeVisible();
    expect(
      screen.queryByRole("button", { name: "Setup needed" }),
    ).not.toBeInTheDocument();
  });
});

describe("renaming a deployment", () => {
  it("renaming a deployment saves its trimmed label", async () => {
    const { api, app } = fleet([remote]);
    renderIn(app, <AgentsScreen />);

    await userEvent.click(screen.getByRole("button", { name: "Remote actions" }));
    await userEvent.click(await screen.findByRole("menuitem", { name: "Rename" }));
    const dialog = await screen.findByRole("dialog");
    const input = within(dialog).getByRole("textbox");
    await userEvent.clear(input);
    await userEvent.type(input, " Edge 2 ");
    await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(api.renameRuntime).toHaveBeenCalledTimes(1));
    expect(api.renameRuntime).toHaveBeenCalledWith(remote.nodeDid, "Edge 2");
  });
});

describe("first-run local agent name", () => {
  function setup(opts: { existingHome: boolean; runtimeName: string }) {
    let reviewed: ManagedServerAuthorityInput | undefined;
    const api = {
      managedServerStatus: vi.fn(async () =>
        status({ state: "disabled", nodeName: null, nodeDid: null }),
      ),
      startManagedServer: vi.fn(
        async (_name: string, authority?: ManagedServerAuthorityInput) => {
          reviewed = authority;
          return status({
            nodeName: opts.runtimeName,
            effectiveToolCeiling: reviewed!.toolCeiling,
            effectiveToolRoot: reviewed!.toolRoot ?? null,
          });
        },
      ),
      enrollManagedServer: vi.fn(async () => {}),
      commitManagedServerAutoStart: vi.fn(async () => status()),
      fetchDesktopSnapshot: vi.fn(async () => ({
        bootstrap: forgeBootstrap,
        client: { deployments: [forge] },
      })),
      initLocalStandardRuntime: vi.fn(async () => ({ nodeDid: FORGE_DID })),
      saveNodeConfig: vi.fn(async () => ({
        bootstrap: forgeBootstrap,
        client: { deployments: [forge] },
      })),
      startDesktopClient: vi.fn(async () => ({
        bootstrap: forgeBootstrap,
        client: { deployments: [forge] },
      })),
      listProviderAccounts: vi.fn(async () => []),
      getInferenceSetupCatalog: vi.fn(async () => ({
        contractVersion: 1,
        defaultsVersion: "test",
        executionDefaults: {},
        providers: [],
      })),
    };
    const snapshotBootstrap = opts.existingHome
      ? forgeBootstrap
      : {
          ...bootstrap,
          initNodeName: null,
          initNodeDid: null,
          nodeHomeExists: false,
        };
    renderIn(
      testApp({ api, snapshot: { bootstrap: snapshotBootstrap } }),
      <SetupScreen onDone={vi.fn()} />,
    );
    return { api };
  }

  it("shows an existing home's agent by name instead of asking for one it would ignore", async () => {
    const { api } = setup({ existingHome: true, runtimeName: "Forge" });
    const name = screen.getByLabelText("Node name");
    expect(name).toHaveValue("Forge");
    expect(name).toHaveAttribute("readonly");
    await userEvent.type(name, "Scout");
    expect(name).toHaveValue("Forge");

    const next = screen.getByTestId("setup-next");
    await waitFor(() => expect(next).toBeEnabled());
    await userEvent.click(next);
    await waitFor(() =>
      expect(api.initLocalStandardRuntime).toHaveBeenCalledWith(
        expect.objectContaining({ label: "Forge" }),
      ),
    );
    expect(api.startManagedServer).toHaveBeenCalledWith("Forge", expect.anything());
  });

  it("persists the entered name for a new home", async () => {
    const { api } = setup({ existingHome: false, runtimeName: "Scout" });
    const name = screen.getByLabelText("Node name");
    expect(name).toHaveValue(DEFAULT_NODE_NAME);
    await userEvent.clear(name);
    await userEvent.type(name, "Scout");
    const next = screen.getByTestId("setup-next");
    await waitFor(() => expect(next).toBeEnabled());
    await userEvent.click(next);

    await waitFor(() =>
      expect(api.initLocalStandardRuntime).toHaveBeenCalledWith(
        expect.objectContaining({ label: "Scout" }),
      ),
    );
    expect(api.startManagedServer).toHaveBeenCalledWith("Scout", expect.anything());
    await waitFor(() => expect(api.enrollManagedServer).toHaveBeenCalledOnce());
    expect(await screen.findByText(/Scout is running/)).toBeInTheDocument();
  });

  it("keeps the portrait rolled while naming the node", async () => {
    vi.stubGlobal(
      "Image",
      class {
        src = "";
        decode = () => Promise.resolve();
      },
    );
    const { api } = setup({ existingHome: false, runtimeName: "Forge" });
    const roll = screen.getByRole("button", { name: "Roll a new avatar" });
    const before = roll.querySelector("img")!.getAttribute("src");
    await userEvent.click(roll);
    /* the reel runs from the old portrait to the kept one */
    await waitFor(() => expect(roll.querySelectorAll("img").length).toBeGreaterThan(2));
    const reel = [...roll.querySelectorAll("img")].map((img) =>
      img.getAttribute("src")!,
    );
    expect(reel[0]).toBe(before);
    const picked = reel[reel.length - 1].replace(/\D/g, "");
    await userEvent.click(screen.getByTestId("setup-next"));

    await waitFor(() =>
      expect(api.saveNodeConfig).toHaveBeenCalledWith({
        document: expect.objectContaining({ node_did: FORGE_DID, avatar: picked }),
      }),
    );
    vi.unstubAllGlobals();
  });

  it("leaves the node's avatar to its name when none was rolled", async () => {
    const { api } = setup({ existingHome: false, runtimeName: "Forge" });
    await userEvent.click(screen.getByTestId("setup-next"));
    expect(await screen.findByText(/Forge is running/)).toBeInTheDocument();
    expect(api.saveNodeConfig).not.toHaveBeenCalled();
  });

  it("fails clearly instead of continuing under another agent's name", async () => {
    const { api } = setup({ existingHome: false, runtimeName: "Forge" });
    const name = screen.getByLabelText("Node name");
    await userEvent.clear(name);
    await userEvent.type(name, "Scout");
    const next = screen.getByTestId("setup-next");
    await waitFor(() => expect(next).toBeEnabled());
    await userEvent.click(next);

    const error = await screen.findByTestId("startup-error");
    expect(
      within(error).getByText(
        "This computer already has a local node named Forge, so Scout was not created.",
      ),
    ).toBeInTheDocument();
    expect(
      within(error).getByText("Go back to continue with Forge."),
    ).toBeInTheDocument();
    expect(api.initLocalStandardRuntime).not.toHaveBeenCalled();
    expect(api.fetchDesktopSnapshot).toHaveBeenCalled();
    expect(screen.queryByText(/Saved the connection/)).not.toBeInTheDocument();
    expect(screen.getByText("Try again")).toBeInTheDocument();
  });
});

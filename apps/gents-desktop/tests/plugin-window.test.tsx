/* A UX plugin's page in a window of its own: the address the shell opens
   it at, the page as the window's only content, the node it was opened
   from, closing when the plugin is gone, and every window following a
   toggle or a pack change made in another. */
import { useLayoutEffect } from "react";
import {
  act,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type {
  DesktopApiAdapter,
  DesktopClientSnapshot,
} from "@source-inc/gents-desktop-client";

import App from "@/App";
import { createUxContext } from "@/ui/contrib/plugin";
import {
  followOtherWindowsDecisions,
  publishUxPlugin,
  patchUxPlugin,
  resetUxPluginStore,
  uxPluginRecords,
} from "@/ui/contrib/plugins-store";
import {
  configureUxDoors,
  followOtherWindowsPackChanges,
  refreshRuntimePackUxPlugins,
  resetRuntimeDoor,
} from "@/ui/contrib/runtime-door";
import { PLUGIN_PAGE_AREA } from "@/ui/contrib/types";
import {
  pluginWindowStart,
  useClosesWhenPluginGone,
  useMainNavigation,
  usePluginWindowOpen,
} from "@/ui/app/pluginWindow";
import { useOpenedPlaces } from "@/ui/app/useOpenedPlaces";
import { paceDefaults } from "@/ui/lib/notify/pace";
import { buildUxHost, resetUxDoors } from "@/ui/hooks/useUxHost";
import { href } from "@/ui/lib/router";
import { PluginPageScreen } from "@/ui/screens/PluginPageScreen";
import { renderIn, testApp } from "./app-fixture";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";

const invoke = vi.hoisted(() => vi.fn(async () => undefined));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

/* the main window, the plugin windows open beside it, and what it's told */
const shell = vi.hoisted(() => {
  const listeners = new Map<string, (event: { payload: unknown }) => void>();
  const open = new Set<string>();
  const closed = vi.fn();
  /* which window this is */
  const here = { label: "main" };
  return {
    here,
    open,
    closed,
    tell: (event: string, payload: unknown) => listeners.get(event)?.({ payload }),
    reset: () => {
      here.label = "main";
      listeners.clear();
      open.clear();
      closed.mockClear();
    },
    module: {
      getCurrentWindow: () => ({
        get label() {
          return here.label;
        },
        listen: async (event: string, heard: (event: { payload: unknown }) => void) => {
          listeners.set(event, heard);
          return () => listeners.delete(event);
        },
      }),
      Window: {
        getByLabel: async (label: string) =>
          open.has(label) ? { close: async () => closed(label) } : null,
      },
    },
  };
});
vi.mock("@tauri-apps/api/window", () => shell.module);
const emitTo = vi.hoisted(() => vi.fn(async () => undefined));
vi.mock("@tauri-apps/api/event", async (original) => ({
  ...(await original<typeof import("@tauri-apps/api/event")>()),
  emitTo,
}));

const disposers: Array<() => void> = [];
afterEach(() => {
  disposers.splice(0).forEach((dispose) => dispose());
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  delete (navigator as { userActivation?: unknown }).userActivation;
  resetUxPluginStore();
  resetRuntimeDoor();
  resetUxDoors();
  invoke.mockClear();
  shell.reset();
  vi.restoreAllMocks();
});

function registerBoard() {
  const board = createUxContext("board", { onDispose: (d) => disposers.push(d) });
  board.register({
    id: "page",
    area: PLUGIN_PAGE_AREA,
    render: () => <p data-testid="board-page">the board</p>,
  });
}

describe("the address a plugin window opens at", () => {
  it("names the plugin and, when given, the node", () => {
    expect(
      pluginWindowStart(
        "?view=plugin&plugin=acme%2Fboard+%26+co&node=did%3Akey%3Az6Mk",
      ),
    ).toEqual({ pluginId: "acme/board & co", nodeDid: "did:key:z6Mk" });
    expect(pluginWindowStart("?view=plugin&plugin=board")).toEqual({
      pluginId: "board",
      nodeDid: null,
    });
  });

  it("is any other window without a plugin view", () => {
    expect(pluginWindowStart("")).toBeNull();
    expect(pluginWindowStart("?plugin=board")).toBeNull();
    expect(pluginWindowStart("?view=plugin")).toBeNull();
    expect(pluginWindowStart("?view=plugin&plugin=")).toBeNull();
  });
});

function running(): DesktopClientSnapshot {
  return {
    bootstrap: { ...bootstrap, initConfigStatus: "configured" },
    client: {
      clientDid: "did:key:plugin-window",
      p2pHealth: null,
      syncHealth: null,
      enrollmentRequests: [],
      rowCount: 1,
      approxSerializedBytes: 1,
      operatorConfigAuthoritativeNodeDids: [deployment.nodeDid],
      deployments: [deployment],
    },
  } as unknown as DesktopClientSnapshot;
}

describe("a plugin window", () => {
  it("shows only the page, with its data going to the node it was opened from", async () => {
    registerBoard();
    const api = {
      fetchDesktopSnapshot: vi.fn(async () => running()),
      startDesktopClient: vi.fn(async () => running()),
      fetchSessionSnapshot: vi.fn(async () => null),
      setSelectedNode: vi.fn(async () => undefined),
    } as unknown as DesktopApiAdapter;
    render(
      <App
        bridge={{
          api,
          listenToUpdates: async () => () => {},
          supportsManagedServer: false,
        }}
        start={{ pluginId: "board", nodeDid: deployment.nodeDid }}
      />,
    );

    expect(await screen.findByTestId("board-page")).toHaveTextContent("the board");
    expect(screen.getByTestId("plugin-window")).toBeInTheDocument();
    expect(screen.queryByTestId("app-shell")).toBeNull();
    expect(screen.queryByTestId("setup-screen")).toBeNull();
    expect(screen.queryByTestId("plugin-page-window")).toBeNull();
    await waitFor(() =>
      expect(api.setSelectedNode).toHaveBeenLastCalledWith(deployment.nodeDid),
    );
  });

  it("reads only its own plugin from the packs on disk", async () => {
    registerBoard();
    const listing = (pack: string, name: string) => ({
      id: `${pack}/${name}`,
      door: "pack" as const,
      file: `/home/packs/${pack}/plugins/${name}_ui.afb`,
      pack,
      defaultEnabled: true,
    });
    const readUxPluginSource = vi.fn(async (_id: string) => {
      throw new Error("not read in this test");
    });
    const api = {
      fetchDesktopSnapshot: vi.fn(async () => running()),
      startDesktopClient: vi.fn(async () => running()),
      fetchSessionSnapshot: vi.fn(async () => null),
      setSelectedNode: vi.fn(async () => undefined),
      listUxPlugins: vi.fn(async () => ({
        plugins: [listing("acme/tools", "notes"), listing("acme/games", "chess")],
      })),
      readUxPluginSource,
    } as unknown as DesktopApiAdapter;
    vi.spyOn(console, "warn").mockImplementation(() => {});
    render(
      <App
        bridge={{
          api,
          listenToUpdates: async () => () => {},
          supportsManagedServer: false,
        }}
        start={{ pluginId: "notes", nodeDid: deployment.nodeDid }}
      />,
    );
    await waitFor(() => expect(readUxPluginSource).toHaveBeenCalled());
    await act(async () => {});
    /* each scan asks again for a module it could not read */
    expect(new Set(readUxPluginSource.mock.calls.map(([id]) => id))).toEqual(
      new Set(["acme/tools/notes"]),
    );
  });

  it("closes once its plugin, having run, is turned off, but not one that never ran", async () => {
    const close = vi.fn();
    const record = { id: "board", name: "Board", door: "pack" as const };
    const { rerender } = renderHook(({ id }) => useClosesWhenPluginGone(id, close), {
      initialProps: { id: "board" },
    });
    act(() => publishUxPlugin({ ...record, status: "disabled" }));
    await act(async () => {});
    expect(close).not.toHaveBeenCalled();

    act(() => patchUxPlugin("board", { status: "loaded" }));
    rerender({ id: "board" });
    act(() => patchUxPlugin("board", { status: "disabled" }));
    await waitFor(() => expect(close).toHaveBeenCalledTimes(1));
  });
});

describe("the page's open-in-window action", () => {
  it("opens the page in a window of its own, on the selected node", () => {
    registerBoard();
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    publishUxPlugin({ id: "board", name: "Board", door: "pack", status: "loaded" });
    const app = testApp({ deployments: [deployment] });
    renderIn(app, <PluginPageScreen pluginId="board" />);

    fireEvent.click(screen.getByTestId("plugin-page-window"));
    expect(invoke).toHaveBeenCalledWith("desktop_open_plugin_window", {
      pluginId: "board",
      nodeDid: deployment.nodeDid,
      title: "Board",
    });
  });

  it("opens an installed pack page on its home node while this window stays on a remote node", () => {
    registerBoard();
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    publishUxPlugin({ id: "board", name: "Board", door: "pack", status: "loaded" });
    const remote = { ...deployment, nodeDid: "did:key:remote" };
    const app = testApp({
      snapshot: { bootstrap: { ...bootstrap, initNodeDid: deployment.nodeDid } },
      deployments: [deployment, remote],
      selection: { nodeDid: remote.nodeDid },
    });
    renderIn(app, <PluginPageScreen pluginId="board" />);

    expect(
      screen.getByText("Board is installed on the local node"),
    ).toBeInTheDocument();
    expect(screen.queryByTestId("board-page")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Open in a new window" }));
    expect(invoke).toHaveBeenCalledWith("desktop_open_plugin_window", {
      pluginId: "board",
      nodeDid: deployment.nodeDid,
      title: "Board",
    });
    expect(app.stores.selection.getState().nodeDid).toBe(remote.nodeDid);

    fireEvent.click(screen.getByRole("button", { name: "Switch to local node" }));
    expect(screen.getByTestId("board-page")).toBeInTheDocument();
    expect(app.stores.selection.getState().nodeDid).toBe(deployment.nodeDid);
  });

  it("is offered only in the desktop app, and not inside the window it opened", () => {
    registerBoard();
    const app = testApp({ deployments: [deployment] });
    const view = renderIn(app, <PluginPageScreen pluginId="board" />);
    expect(screen.queryByTestId("plugin-page-window")).toBeNull();

    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    view.rerender(<PluginPageScreen pluginId="board" windowed />);
    expect(screen.queryByTestId("plugin-page-window")).toBeNull();
  });
});

describe("the page while it has a window of its own", () => {
  const BOARD_WINDOW = "gents-plugin-626f617264";
  const told = (pluginId: string, open: boolean) =>
    act(() => shell.tell("desktop://plugin-window", { pluginId, open }));

  function renderBoard(windowed = false) {
    registerBoard();
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    publishUxPlugin({ id: "board", name: "Board", door: "pack", status: "loaded" });
    const app = testApp({ deployments: [deployment] });
    return renderIn(app, <PluginPageScreen pluginId="board" windowed={windowed} />);
  }

  it("stands aside while that window is open, and comes back when it closes", async () => {
    shell.open.add(BOARD_WINDOW);
    renderBoard();
    expect(await screen.findByTestId("plugin-page-elsewhere")).toHaveTextContent(
      "Board is open in its own window",
    );
    expect(screen.queryByTestId("board-page")).toBeNull();

    told("other", false);
    expect(screen.getByTestId("plugin-page-elsewhere")).toBeInTheDocument();
    told("board", false);
    expect(screen.getByTestId("board-page")).toBeInTheDocument();
    told("board", true);
    expect(screen.getByTestId("plugin-page-elsewhere")).toBeInTheDocument();
  });

  it("never takes one plugin's window for the next one's", async () => {
    shell.open.add(BOARD_WINDOW);
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    const frames: string[] = [];
    const { result, rerender } = renderHook(
      ({ pluginId }) => {
        const open = usePluginWindowOpen(pluginId, true);
        useLayoutEffect(() => {
          frames.push(`${pluginId} ${open ? "open" : "closed"}`);
        });
        return open;
      },
      { initialProps: { pluginId: "board" } },
    );
    await waitFor(() => expect(result.current).toBe(true));
    frames.length = 0;
    rerender({ pluginId: "notes" });
    await act(async () => {});
    expect([...new Set(frames)]).toEqual(["notes closed"]);
    /* back at the first, whose window has closed since */
    shell.open.clear();
    frames.length = 0;
    rerender({ pluginId: "board" });
    await act(async () => {});
    expect([...new Set(frames)]).toEqual(["board closed"]);
  });

  it("brings that window forward, or closes it to show the page here", async () => {
    shell.open.add(BOARD_WINDOW);
    renderBoard();
    fireEvent.click(await screen.findByRole("button", { name: "Bring it forward" }));
    expect(invoke).toHaveBeenCalledWith("desktop_open_plugin_window", {
      pluginId: "board",
      nodeDid: deployment.nodeDid,
      title: "Board",
    });
    fireEvent.click(screen.getByRole("button", { name: "Show it here" }));
    await waitFor(() => expect(shell.closed).toHaveBeenCalledWith(BOARD_WINDOW));
  });

  it("stays the page inside that window", async () => {
    shell.open.add(BOARD_WINDOW);
    renderBoard(true);
    await act(async () => {});
    expect(screen.getByTestId("board-page")).toBeInTheDocument();
    expect(screen.queryByTestId("plugin-page-elsewhere")).toBeNull();
  });
});

describe("a place a windowed page asks to go to", () => {
  it("stays in the window within its own page, and opens in the main window otherwise", async () => {
    const app = testApp({ deployments: [deployment] });
    const host = buildUxHost(
      app,
      () => ({ name: "plugin", pluginId: "board" }),
      "board",
    );

    host.shell.navigate({ name: "plugin", pluginId: "board", path: "items/42" });
    await act(async () => {});
    expect(invoke).not.toHaveBeenCalled();

    Object.defineProperty(navigator, "userActivation", {
      configurable: true,
      value: { isActive: true },
    });
    host.shell.navigate({ name: "session", nodeDid: "did:key:z6Mk", sessionId: "s1" });
    host.shell.navigate({ name: "plugin", pluginId: "other" });
    await waitFor(() => expect(invoke).toHaveBeenCalledTimes(2));
    expect(invoke.mock.calls).toEqual([
      [
        "desktop_plugin_window_navigate",
        { path: href({ name: "session", nodeDid: "did:key:z6Mk", sessionId: "s1" }) },
      ],
      ["desktop_plugin_window_navigate", { path: "/plugins/other" }],
    ]);
  });

  it("is gone to by the main window, and by no other", async () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    const go = vi.fn();
    const main = renderHook(() => useMainNavigation(go));
    await act(async () => {});
    act(() => shell.tell("desktop://main-navigate", { path: "/packs/acme%2Ftools" }));
    expect(go).toHaveBeenLastCalledWith({ name: "packs", item: "acme/tools" });
    act(() => shell.tell("desktop://main-navigate", { path: 7 }));
    expect(go).toHaveBeenCalledTimes(1);
    main.unmount();

    shell.reset();
    shell.here.label = "gents-view-2";
    renderHook(() => useMainNavigation(go));
    await act(async () => {});
    act(() => shell.tell("desktop://main-navigate", { path: "/packs" }));
    expect(go).toHaveBeenCalledTimes(1);
  });

  it("opens the menu bar menu's places in the main window", async () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    const go = vi.fn();
    renderHook(() => useMainNavigation(go));
    await act(async () => {});
    for (const path of [
      "/settings",
      "/sessions",
      "/sessions/new",
      "/local-node/setup",
      "/local-node/settings",
    ])
      act(() => shell.tell("desktop://main-navigate", { path }));
    expect(go.mock.calls).toEqual([
      [{ name: "settings" }],
      [{ name: "sessions" }],
      [{ name: "session", sessionId: null }],
      [{ name: "localNodeSetup" }],
      [{ name: "localNodeSettings" }],
    ]);
  });
});

describe("a place another window sends", () => {
  it("is gone to by whichever view it is sent to, on the sender's node when it names none", async () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    const steps: unknown[] = [];
    const selectNode = (nodeDid: string) => void steps.push(["node", nodeDid]);
    const go = (to: unknown) => void steps.push(["go", to]);
    shell.here.label = "gents-view-2";
    renderHook(() => useOpenedPlaces(selectNode, go));
    await act(async () => {});
    act(() =>
      shell.tell("desktop://open-place", {
        path: "/packs/acme%2Ftools",
        nodeDid: "did:key:a",
      }),
    );
    act(() =>
      shell.tell("desktop://open-place", {
        path: href({ name: "session", sessionId: "s1", nodeDid: "did:key:b" }),
        nodeDid: "did:key:a",
      }),
    );
    act(() => shell.tell("desktop://open-place", { path: 7, nodeDid: "did:key:a" }));
    expect(steps).toEqual([
      ["node", "did:key:a"],
      ["go", { name: "packs", item: "acme/tools" }],
      ["go", { name: "session", sessionId: "s1", nodeDid: "did:key:b" }],
    ]);
  });

  it("is sent by a click heard here to the view the shell brought forward, with this view's node", async () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    const { open } = paceDefaults(() => "did:key:a");
    open({ name: "sessions" }, "gents-view-2");
    expect(emitTo).toHaveBeenCalledWith("gents-view-2", "desktop://open-place", {
      path: href({ name: "sessions" }),
      nodeDid: "did:key:a",
    });
    emitTo.mockClear();
    open({ name: "sessions" }, "main");
    open({ name: "sessions" });
    expect(emitTo).not.toHaveBeenCalled();
  });
});

describe("following other windows", () => {
  const storage = (key: string, value: unknown) =>
    window.dispatchEvent(
      new StorageEvent("storage", { key, newValue: JSON.stringify(value) }),
    );

  it("applies a plugin turned off or on in another window", () => {
    const activate = vi.fn(() => patchUxPlugin("board", { status: "loaded" }));
    const deactivate = vi.fn();
    publishUxPlugin(
      { id: "board", name: "Board", door: "pack", status: "loaded" },
      { activate, deactivate },
    );
    disposers.push(followOtherWindowsDecisions());

    act(() => storage("gents.ux-decisions.v1", { board: false }));
    expect(deactivate).toHaveBeenCalledTimes(1);
    expect(uxPluginRecords().board?.status).toBe("disabled");

    act(() => storage("gents.ux-decisions.v1", { board: true }));
    expect(activate).toHaveBeenCalledTimes(1);
    expect(uxPluginRecords().board?.status).toBe("loaded");
  });

  it("reloads a changed pack's pages here and in every other window", async () => {
    const list = vi.fn(async () => ({ plugins: [] }));
    configureUxDoors({ list, source: vi.fn() });
    disposers.push(followOtherWindowsPackChanges());
    disposers.push(followOtherWindowsPackChanges());

    await refreshRuntimePackUxPlugins("acme/tools");
    expect(list).toHaveBeenCalledTimes(1);
    expect(
      JSON.parse(window.localStorage.getItem("gents.ux-plugins-changed.v1")!),
    ).toMatchObject({ pack: "acme/tools" });

    storage("gents.ux-plugins-changed.v1", { pack: "acme/tools", at: 1 });
    await waitFor(() => expect(list).toHaveBeenCalledTimes(3));
  });
});

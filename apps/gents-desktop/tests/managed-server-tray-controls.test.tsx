import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DesktopApiAdapter } from "@source-inc/gents-desktop-client";
import { testApp } from "./app-fixture";
import { useManagedServerTrayControls } from "../src/hooks/useManagedServerTrayControls";
import { MANAGED_SERVER_TRAY_STOP_EVENT } from "../src/lib/managedServerTray";
import { showAndFocusWindow } from "../src/lib/nativeShell";

const toastMocks = vi.hoisted(() => ({ error: vi.fn() }));
vi.mock("sonner", () => ({ toast: toastMocks }));

const view = vi.hoisted(() => ({
  label: "main",
  listen: vi.fn(),
  show: vi.fn(),
  setFocus: vi.fn(),
}));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => view }));

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

const status = {
  state: "running",
  autoStart: true,
  nodeName: "Workshop Node",
  nodeDid: null,
  graphql: "http://127.0.0.1:9191/api",
  effectiveToolCeiling: "readwrite",
  effectiveToolRoot: "/Users/test",
  suggestedToolRoot: "/Users/test",
  pairingReady: true,
  error: null,
} as const;

function apiFixture(): DesktopApiAdapter {
  return {
    managedServerStatus: vi.fn(async () => status),
    startManagedServer: vi.fn(),
    stopManagedServer: vi.fn(),
  } as unknown as DesktopApiAdapter;
}

describe("managed server tray control ownership", () => {
  beforeEach(() => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", {
      value: {},
      configurable: true,
    });
    Object.defineProperty(navigator, "platform", {
      value: "MacIntel",
      configurable: true,
    });
    Object.defineProperty(navigator, "maxTouchPoints", {
      value: 0,
      configurable: true,
    });
    view.label = "main";
    view.listen.mockReset().mockResolvedValue(vi.fn());
    view.show.mockReset().mockResolvedValue(undefined);
    view.setFocus.mockReset().mockResolvedValue(undefined);
    invoke.mockReset().mockResolvedValue(undefined);
    toastMocks.error.mockReset();
  });

  afterEach(() => {
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  });

  it("subscribes all controls only in main through window-scoped listeners", async () => {
    const api = apiFixture();
    const app = testApp({ api });
    renderHook(() => useManagedServerTrayControls(app));
    expect(view.listen).toHaveBeenCalledTimes(3);

    view.label = "gents-view-1";
    renderHook(() => useManagedServerTrayControls(app));
    expect(view.listen).toHaveBeenCalledTimes(3);

    const stop = view.listen.mock.calls.find(
      ([event]) => event === MANAGED_SERVER_TRAY_STOP_EVENT,
    );
    await act(async () => {
      stop?.[1]({ payload: null });
    });
    expect(api.stopManagedServer).toHaveBeenCalledExactlyOnceWith(false);
    expect(view.show).not.toHaveBeenCalled();
    expect(view.setFocus).not.toHaveBeenCalled();
    expect(invoke).not.toHaveBeenCalled();
    expect(toastMocks.error).not.toHaveBeenCalled();
  });

  it("reveals the owner and preserves the command error when bringing it forward fails", async () => {
    const api = apiFixture();
    vi.mocked(api.stopManagedServer!).mockRejectedValue(new Error("service busy"));
    invoke.mockRejectedValueOnce(new Error("focus denied"));
    const app = testApp({ api });
    renderHook(() => useManagedServerTrayControls(app));
    const stop = view.listen.mock.calls.find(
      ([event]) => event === MANAGED_SERVER_TRAY_STOP_EVENT,
    );

    await act(async () => {
      stop?.[1]({ payload: null });
    });
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledExactlyOnceWith("desktop_show_main"),
    );
    expect(toastMocks.error).toHaveBeenCalledExactlyOnceWith(
      "Node menu command failed: service busy",
    );
  });

  it("reveals the owner and reports a quit failure", async () => {
    const app = testApp({ api: apiFixture() });
    renderHook(() => useManagedServerTrayControls(app));
    const failed = view.listen.mock.calls.find(
      ([event]) => event === "desktop://app-quit-failed",
    );
    expect(failed).toBeDefined();
    await act(async () => {
      failed?.[1]({ payload: "service busy" });
    });
    expect(invoke).toHaveBeenCalledExactlyOnceWith("desktop_show_main");
    expect(toastMocks.error).toHaveBeenCalledExactlyOnceWith(
      "Could not quit: service busy. The desktop remains open.",
    );
  });

  it("brings the main view forward through the shell, which can unhide a hidden app", async () => {
    await showAndFocusWindow();
    expect(invoke).toHaveBeenCalledExactlyOnceWith("desktop_show_main");
    expect(view.show).not.toHaveBeenCalled();
    expect(view.setFocus).not.toHaveBeenCalled();
  });

  it("lets any other view show and focus itself", async () => {
    view.label = "gents-view-1";
    await showAndFocusWindow();
    expect(view.show).toHaveBeenCalledOnce();
    expect(view.setFocus).toHaveBeenCalledOnce();
    expect(invoke).not.toHaveBeenCalled();
  });

  it("cleans up subscriptions that resolve after unmount", async () => {
    const resolvers: Array<(cleanup: () => void) => void> = [];
    view.listen.mockImplementation(
      () => new Promise<() => void>((resolve) => resolvers.push(resolve)),
    );
    const cleanups = [vi.fn(), vi.fn(), vi.fn()];
    const app = testApp({ api: apiFixture() });
    const { unmount } = renderHook(() => useManagedServerTrayControls(app));
    unmount();
    await act(async () => {
      resolvers.forEach((resolve, index) => resolve(cleanups[index]));
      await Promise.resolve();
    });
    cleanups.forEach((cleanup) => expect(cleanup).toHaveBeenCalledOnce());
  });

  it("does not subscribe outside Tauri", () => {
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    const app = testApp({ api: apiFixture() });
    renderHook(() => useManagedServerTrayControls(app));
    expect(view.listen).not.toHaveBeenCalled();
  });
});

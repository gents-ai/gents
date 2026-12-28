import { act, renderHook } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { DesktopClientSnapshot } from "@source-inc/gents-desktop-client";

import { useFirstRun } from "../src/ui/app/useFirstRun";
import { supportsLocalManagedServer } from "../src/lib/shellPlatform";
import { node, publishSnapshot, testApp, withApp } from "./app-fixture";
import { bootstrap } from "./config-panel-wiring/fixtures";

vi.mock("../src/lib/shellPlatform", () => ({
  supportsLocalManagedServer: vi.fn(() => false),
}));

function remoteSnapshot(chatSafe: boolean): DesktopClientSnapshot {
  return {
    bootstrap: {
      ...bootstrap,
      initConfigStatus: "absent",
      initNodeDid: null,
      savedRuntimes: [
        {
          label: "Remote",
          nodeDid: "did:key:z6MkRemote",

          local: false,
          graphql: null,
        },
      ],
    },
    client: {
      deployments: [
        node({
          local: false,
          chatSafe,

          graphql: null,
          nodeConfig: null,
          agentConfigs: [],
          inferenceProfiles: [],
          inferenceBackends: [],
        }),
      ],
      accessRequests: [],
      operatorConfigAuthoritativeNodeDids: [],
    },
  } as unknown as DesktopClientSnapshot;
}

function replaceHome(app: ReturnType<typeof testApp>) {
  act(() => {
    app.stores.client.setState(({ home }) => ({
      home: { ...home, generation: home.generation + 1 },
    }));
  });
}

describe("first-run mobile reentry", () => {
  beforeEach(() => vi.mocked(supportsLocalManagedServer).mockReturnValue(false));

  it("reopens an enrolled remote without local init or operator access, while the signed route reconnects offline", () => {
    const app = testApp({ snapshot: remoteSnapshot(false) });
    const first = renderHook(() => useFirstRun(true), { wrapper: withApp(app) });
    expect(first.result.current.phase).toBe("done");
    first.unmount();
    const reopened = renderHook(() => useFirstRun(true), { wrapper: withApp(app) });
    expect(reopened.result.current.phase).toBe("done");
  });

  it("holds pending enrollment in setup until explicitly completed", () => {
    const pending = remoteSnapshot(false);
    pending.bootstrap.savedRuntimes = [];
    pending.client!.deployments = [];
    const app = testApp({ snapshot: pending });
    const { result } = renderHook(() => useFirstRun(true), {
      wrapper: withApp(app),
    });
    expect(result.current.phase).toBe("active");
    act(() => publishSnapshot(app, remoteSnapshot(true)));
    expect(result.current.phase).toBe("active");
    act(() => {
      expect(result.current.finish()).toBe(true);
    });
    expect(result.current.phase).toBe("done");
  });

  it("ignores a previous home's completion while a replacement enrollment awaits confirmation", () => {
    const pending = remoteSnapshot(false);
    pending.bootstrap.savedRuntimes = [];
    pending.client!.deployments = [];
    const app = testApp({ snapshot: pending });
    const { result } = renderHook(() => useFirstRun(true), {
      wrapper: withApp(app),
    });
    const oldFinish = result.current.finish;
    replaceHome(app);
    act(() => publishSnapshot(app, remoteSnapshot(true)));
    expect(result.current.phase).toBe("active");
    act(() => {
      expect(oldFinish()).toBe(false);
    });
    expect(result.current.phase).toBe("active");
    act(() => {
      expect(result.current.finish()).toBe(true);
    });
    expect(result.current.phase).toBe("done");
  });

  it("waits for startup and unreadable bootstrap before deciding", () => {
    const snapshot = remoteSnapshot(true);
    snapshot.bootstrap.initConfigStatus = "unreadable";
    const app = testApp({ snapshot });
    const { result, rerender } = renderHook(({ ready }) => useFirstRun(ready), {
      initialProps: { ready: false },
      wrapper: withApp(app),
    });
    expect(result.current.phase).toBe("unknown");
    rerender({ ready: true });
    expect(result.current.phase).toBe("unknown");
    act(() => publishSnapshot(app, remoteSnapshot(true)));
    expect(result.current.phase).toBe("done");
  });

  it("reopens a desktop's saved enrollment without a local home before its route is ready, including after restart", () => {
    vi.mocked(supportsLocalManagedServer).mockReturnValue(true);
    const offline = remoteSnapshot(false);
    offline.client = null;
    const app = testApp({ snapshot: offline });
    const { result, rerender } = renderHook(({ ready }) => useFirstRun(ready), {
      initialProps: { ready: false },
      wrapper: withApp(app),
    });
    expect(result.current.phase).toBe("unknown");
    rerender({ ready: true });
    expect(result.current.phase).toBe("done");
    replaceHome(app);
    expect(result.current.phase).toBe("done");
  });

  it("keeps absent local-home setup on a desktop without a saved enrollment", () => {
    vi.mocked(supportsLocalManagedServer).mockReturnValue(true);
    const snapshot = remoteSnapshot(true);
    snapshot.bootstrap.savedRuntimes = [];
    const app = testApp({ snapshot });
    const { result } = renderHook(() => useFirstRun(true), {
      wrapper: withApp(app),
    });
    expect(result.current.phase).toBe("active");
  });
});

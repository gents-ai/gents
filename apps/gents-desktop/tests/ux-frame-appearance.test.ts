/* A pack's frame draws as the app does: the theme and reduced motion on the
   shell's root cross to the frame's own root when it loads and as they
   change. */
import { afterEach, expect, it } from "vitest";

import { installUxHost, type UxHost } from "@/ui/contrib/plugin";
import { SandboxHost, setSandboxTransportFactory } from "@/ui/contrib/sandbox-host";
import { createSandboxRuntime, type SandboxRuntime } from "@/ui/sandbox/runtime";
import { settle } from "./sandbox-fixture";

const host = {
  shell: {
    route: () => ({ name: "sessions" }),
    navigate: () => {},
    deployments: () => [],
    selectedDeployment: () => null,
    selectedSessionId: () => null,
    send: async () => {},
  },
} as unknown as UxHost;

let runtime: SandboxRuntime | null = null;
afterEach(() => {
  runtime?.dispose();
  runtime = null;
  setSandboxTransportFactory(null);
  delete document.documentElement.dataset.theme;
  delete document.documentElement.dataset.reduceMotion;
});

it("carries reduced motion and the theme to the frame's root, and keeps them current", async () => {
  installUxHost(host);
  const frame = document.implementation.createHTMLDocument("frame");
  setSandboxTransportFactory(() => {
    let toFrame: ((message: never) => void) | null = null;
    runtime = createSandboxRuntime(
      {
        post: () => {},
        onMessage: (handler) => {
          toFrame = handler as never;
        },
      },
      {
        mount: frame.body,
        document: frame,
        importModule: () => new Promise(() => {}),
      },
    );
    return {
      post: (message) => toFrame?.(structuredClone(message) as never),
      onMessage: () => {},
      destroy: () => {},
    };
  });
  document.documentElement.dataset.reduceMotion = "";
  const sandbox = new SandboxHost("export default {}", { key: "k", pluginId: "p" });
  sandbox.load().catch(() => {});
  await settle();
  expect(frame.documentElement.dataset.reduceMotion).toBe("");

  delete document.documentElement.dataset.reduceMotion;
  await settle();
  expect(frame.documentElement.dataset.reduceMotion).toBeUndefined();

  document.documentElement.dataset.theme = "dark";
  document.documentElement.dataset.reduceMotion = "";
  await settle();
  expect(frame.documentElement.dataset.theme).toBe("dark");
  expect(frame.documentElement.dataset.reduceMotion).toBe("");
  sandbox.dispose();
});

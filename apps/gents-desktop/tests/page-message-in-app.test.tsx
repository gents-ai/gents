import { act, render } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { DesktopApp, DesktopBridge } from "@/hooks/desktopApp";

const made = vi.hoisted(() => ({ app: undefined as unknown }));
vi.mock("@/hooks/desktopApp", async (original) => {
  const actual = await original<typeof import("@/hooks/desktopApp")>();
  return {
    ...actual,
    createDesktopApp: (params: Parameters<typeof actual.createDesktopApp>[0]) =>
      (made.app = actual.createDesktopApp(params)),
  };
});

import App from "@/App";
import { uxHost } from "@/ui/contrib/plugin";
import { answer } from "./app-fixture";

/* the shell lets a page send only just after a click or a key press */
beforeEach(() => {
  Object.defineProperty(navigator, "userActivation", {
    configurable: true,
    value: { isActive: true },
  });
});
afterEach(() => {
  Reflect.deleteProperty(navigator, "userActivation");
});

it("draws the question a pack page's message is confirmed in", async () => {
  const bridge = {
    api: { fetchDesktopSnapshot: () => new Promise(() => {}) },
    listenToUpdates: async () => () => {},
  } as unknown as DesktopBridge;
  render(<App bridge={bridge} />);
  const app = made.app as DesktopApp;
  const send = vi.spyOn(app.actions, "sendMessage").mockResolvedValue(null);
  act(() =>
    app.stores.selection.setState({ sessionId: "s1", nodeDid: "n1", agentDid: "a1" }),
  );
  const page = { id: "b", name: "Board" };
  const refused = uxHost()!.shell.send("First", page);
  const said = expect(refused).rejects.toThrow("not confirmed");
  await answer("Send this message?", "Don't send");
  await said;
  const sent = uxHost()!.shell.send("Second", page);
  await answer("Send this message?", "Send message");
  await sent;
  expect(send.mock.calls).toEqual([["Second", "a1"]]);
});

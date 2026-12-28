import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import type { DesktopSessionSnapshot } from "@source-inc/gents-desktop-client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { writeSession } from "../src/hooks/sessionStore";
import { MemoryNavProvider } from "@gents/shell";
import { SessionScreen } from "../src/ui/screens/SessionScreen";
import { node, testApp, withApp } from "./app-fixture";

const NODE = node().nodeDid;
let scrolledOut: (out: boolean) => void = () => {};

beforeEach(() => {
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      constructor(seen: (entries: { isIntersecting: boolean }[]) => void) {
        scrolledOut = (out) => seen([{ isIntersecting: !out }]);
      }
      observe() {}
      disconnect() {}
    },
  );
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const session = (title: string) =>
  ({
    sessionId: "chat",
    nodeDid: NODE,
    agentDid: "default",
    title,
    turnState: "completed",
    timelineItems: [],
    timelinePage: { hasOlder: false },
    latestRequestId: "request",
    latestRequestOutcome: null,
    goal: null,
    context: null,
    queuedTurns: [],
    foldedInputs: [],
  }) as unknown as DesktopSessionSnapshot;

const field = () => screen.getByRole("textbox", { name: /^Rename / });

it("keeps a name being typed through a new title and the header scrolling out", async () => {
  const app = testApp({
    api: {
      sessionProvenance: vi.fn().mockResolvedValue(null),
      fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
    },
    snapshot: {
      bootstrap: {},
      client: { clientDid: "client", deployments: [node()] },
    },
    session: session("First"),
    selection: { nodeDid: NODE, sessionId: "chat" },
  });
  render(
    <MemoryNavProvider initial={{ name: "session", sessionId: "chat" }}>
      <SessionScreen />
    </MemoryNavProvider>,
    { wrapper: withApp(app) },
  );
  fireEvent.click(screen.getAllByRole("button", { name: "Rename First" }).at(-1)!);
  fireEvent.change(field(), { target: { value: "My na" } });

  act(() => writeSession(app.stores.session, session("Named by the agent")));
  await waitFor(() =>
    expect(field()).toHaveAccessibleName("Rename Named by the agent"),
  );
  expect(field()).toHaveValue("My na");

  act(() => scrolledOut(true));
  expect(field()).toHaveValue("My na");

  fireEvent.keyDown(field(), { key: "Escape" });
  expect(screen.queryByRole("textbox", { name: /^Rename / })).toBeNull();
  fireEvent.click(
    screen.getAllByRole("button", { name: "Rename Named by the agent" })[0]!,
  );
  expect(field()).toHaveValue("Named by the agent");
});

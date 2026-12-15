import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MemoryNavProvider } from "@gents/shell";
import type { DesktopSessionSnapshot } from "@source-inc/gents-desktop-client";

const shell = vi.hoisted(() => ({ folders: true }));
vi.mock("../src/lib/nativeShell", async (actual) => ({
  ...(await actual<typeof import("../src/lib/nativeShell")>()),
  canPickDirectory: () => shell.folders,
}));

import { SessionScreen } from "../src/ui/screens/SessionScreen";
import { composerActions } from "../src/ui/screens/session/composerActions";
import { ComposerActionsMenu } from "../src/ui/screens/session/ComposerActionsMenu";
import { node, testApp, withApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";

beforeEach(() => {
  shell.folders = true;
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
});

afterEach(cleanup);

const NODE = deployment.nodeDid;

function show(
  overrides: Record<string, unknown> = {},
  session: DesktopSessionSnapshot | null = null,
) {
  const app = testApp({
    api: {
      sessionProvenance: vi.fn().mockResolvedValue(null),
      fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
    },
    snapshot: {
      bootstrap: {},
      client: {
        clientDid: "test-client",
        operatorConfigAuthoritativeNodeDids: [NODE],
        deployments: [node(overrides)],
      },
    },
    session,
    selection: { nodeDid: NODE, sessionId: session?.sessionId ?? null },
  });
  render(
    <MemoryNavProvider
      initial={{ name: "session", sessionId: session?.sessionId ?? null }}
    >
      <SessionScreen />
    </MemoryNavProvider>,
    { wrapper: withApp(app) },
  );
}

function showOpenSession() {
  show(
    {
      sessions: [
        {
          sessionId: "chat",
          nodeDid: NODE,
          requesterDid: NODE,
          agentDid: "default",
          turnState: "completed",
          latestRequestId: "request",
        },
      ],
    },
    {
      sessionId: "chat",
      nodeDid: NODE,
      agentDid: "default",
      title: "Chat",
      turnState: "completed",
      timelineItems: [],
      timelinePage: { hasOlder: false },
      latestRequestId: "request",
      latestRequestOutcome: null,
      goal: null,
      context: null,
      queuedTurns: [],
      foldedInputs: [],
    } as unknown as DesktopSessionSnapshot,
  );
}

const plus = () => screen.getByRole("button", { name: "Add to message" });

async function openMenu() {
  fireEvent.click(plus());
  return screen.findByRole("menu");
}

/* each element comes after the one before it in the action row */
function inOrder(...elements: Element[]) {
  elements.slice(1).forEach((element, i) => {
    expect(
      elements[i]!.compareDocumentPosition(element) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });
}

const labels = (menu: HTMLElement) =>
  within(menu)
    .getAllByRole("menuitem")
    .map((item) => item.textContent);

describe("the composer's + menu", () => {
  it("leads a new chat's action row and lists what can be added there", async () => {
    show();
    inOrder(
      plus(),
      screen.getByRole("button", { name: "Agent" }),
      screen.getByTestId("composer-model"),
      screen.getByRole("button", { name: "Send" }),
    );
    expect(screen.queryByRole("button", { name: "Attach files" })).toBeNull();
    expect(labels(await openMenu())).toEqual([
      "Add files or photos",
      "Work in a folder",
    ]);
  });

  it("leaves out the folder where this app can't pick one", async () => {
    shell.folders = false;
    showOpenSession();
    inOrder(
      plus(),
      screen.getByTestId("composer-model"),
      screen.getByRole("button", { name: "Send" }),
    );
    expect(labels(await openMenu())).toEqual(["Add files or photos"]);
  });

  it("adds files through the same picker as before, within the click", async () => {
    show();
    const click = vi.spyOn(screen.getByLabelText("Choose attachments"), "click");
    fireEvent.click(
      within(await openMenu()).getByRole("menuitem", { name: "Add files or photos" }),
    );
    /* a browser opens a file chooser only within the person's gesture */
    expect(click).toHaveBeenCalledOnce();
  });

  it("gives the focus back to the + when dismissed", async () => {
    show();
    const menu = await openMenu();
    fireEvent.keyDown(menu, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
    expect(plus()).toHaveFocus();
  });

  it("opens the footer's folder picker", async () => {
    showOpenSession();
    fireEvent.click(
      within(await openMenu()).getByRole("menuitem", { name: "Work in a folder" }),
    );
    expect(
      await screen.findByRole("menuitem", { name: "Choose a folder…" }),
    ).toBeInTheDocument();
  });

  it("shows adding files as unavailable where the composer can't attach", async () => {
    const attach = vi.fn();
    const menu = (folder: (() => void) | null) => (
      <ComposerActionsMenu
        actions={composerActions({ attach: { run: attach, disabled: true }, folder })}
      />
    );
    const { rerender } = render(menu(vi.fn()));
    const item = within(await openMenu()).getByRole("menuitem", {
      name: "Add files or photos",
    });
    expect(item).toHaveAttribute("aria-disabled", "true");
    fireEvent.click(item);
    expect(attach).not.toHaveBeenCalled();
    /* with nothing it could do, the + itself is unavailable */
    fireEvent.keyDown(item, { key: "Escape" });
    rerender(menu(null));
    await waitFor(() => expect(plus()).toBeDisabled());
  });
});

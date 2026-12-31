import {
  act,
  cleanup,
  fireEvent,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { TooltipProvider } from "@gents/ui/components/tooltip";
import type { SessionSummary } from "@source-inc/gents-desktop-client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { NavPanel, RailFlyout } from "@/ui/app/RailFlyout";
import { resetListViews } from "@/ui/app/listViews";
import { preferences, resetPreferences } from "@/ui/preferences";
import { sessionKeyOf } from "@/hooks/fleetStore";
import { deployment } from "./config-panel-wiring/fixtures";
import { node, publish, renderIn, renderRouted, testApp } from "./app-fixture";

const toast = vi.hoisted(() => Object.assign(vi.fn(), { error: vi.fn() }));
vi.mock("sonner", () => ({ toast }));

const NODE = deployment.nodeDid;

const summary = (overrides: Partial<SessionSummary>): SessionSummary => ({
  sessionId: "first",
  nodeDid: NODE,
  requesterDid: null,
  startedBy: null,
  latestRequestDocId: null,
  latestRequestId: null,
  closedAt: null,
  archivedAt: null,
  archiveRevision: "7",
  tags: [],
  provenance: null,
  title: "First",
  previewText: null,
  status: null,
  agentDid: null,
  taskId: null,
  taskName: null,
  triggerId: null,
  triggerKind: null,
  createdAt: null,
  updatedAt: "2026-10-26T11:00:00Z",
  turnState: "completed",
  messageCount: null,
  toolCallCount: null,
  ...overrides,
});
const first = summary({});
const second = summary({
  sessionId: "second",
  title: "Second",
  updatedAt: "2026-10-26T10:00:00Z",
});

function showNav(sessions: SessionSummary[], api: Record<string, unknown> = {}) {
  const app = testApp({
    api: {
      fetchDesktopSnapshot: vi.fn().mockResolvedValue({ bootstrap: {}, client: null }),
      ...api,
    },
    deployments: [node({ sessions })],
  });
  renderIn(
    app,
    <TooltipProvider>
      <NavPanel route={{ name: "sessions" }} settings={null} syncRow={false} />
    </TooltipProvider>,
  );
  return app;
}

/* a row's link; its name leads with the session's status */
const rowLink = (title: string) => screen.getByText(title).closest("a")!;
const titlesIn = (list: Element | null | undefined) =>
  list
    ? within(list as HTMLElement)
        .getAllByRole("link")
        .map((a) => a.querySelector(".truncate")?.textContent)
    : [];
/* the titles under a section's heading, in order */
const listOf = (section: string) =>
  screen.queryByTestId(`nav-section-${section}`)?.querySelector("ul");
const recent = () => titlesIn(listOf("recent"));
const pinned = () => titlesIn(listOf("pinned"));

const itemsOf = (menu: HTMLElement) =>
  within(menu)
    .getAllByRole("menuitem")
    .map((item) => item.textContent);

const menuClosed = () => waitFor(() => expect(screen.queryByRole("menu")).toBeNull());

async function openActions(title: string) {
  await menuClosed();
  const u = userEvent.setup({ pointerEventsCheck: 0 });
  await u.click(screen.getByRole("button", { name: `${title} actions` }));
  return { u, menu: await screen.findByRole("menu") };
}

beforeEach(() => {
  toast.mockClear();
  resetListViews();
  resetPreferences();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  resetPreferences();
});

describe("a recent session's menu in the side nav", () => {
  it("opens the session's items from a right-click, not the sidebar's menu", async () => {
    showNav([first, second]);
    const u = userEvent.setup();
    await u.pointer({
      keys: "[MouseRight]",
      target: rowLink("First"),
    });
    const menu = await screen.findByRole("menu");
    expect(itemsOf(menu)).toEqual(["Rename", "Pin", "Copy", "Archive"]);
    expect(screen.getAllByRole("menu")).toHaveLength(1);
  });

  it("opens the same menu from a button named for the session", async () => {
    showNav([first, second]);
    const row = rowLink("Second").closest("li")!;
    expect(
      within(row).getByRole("button", { name: "Second actions" }),
    ).toBeInTheDocument();
    const { menu } = await openActions("Second");
    expect(itemsOf(menu)).toEqual(["Rename", "Pin", "Copy", "Archive"]);
  });

  it("keeps the row a link to its session", () => {
    showNav([first]);
    const link = rowLink("First");
    expect(link.getAttribute("href")).toContain("first");
    expect(link.querySelector(".truncate")).toHaveTextContent("First");
  });

  it("pins a session out of Recent into Pinned, and Undo puts it back", async () => {
    showNav([first, second]);
    expect(recent()).toEqual(["First", "Second"]);
    expect(pinned()).toEqual([]);

    const { u, menu } = await openActions("Second");
    await u.click(within(menu).getByRole("menuitem", { name: "Pin" }));
    expect(pinned()).toEqual(["Second"]);
    expect(recent()).toEqual(["First"]);
    expect(toast).toHaveBeenLastCalledWith("Pinned", {
      action: expect.objectContaining({ label: "Undo" }),
    });

    /* a pinned row carries the menu too */
    const again = await openActions("Second");
    expect(itemsOf(again.menu)).toContain("Unpin");
    await again.u.keyboard("{Escape}");

    act(() => toast.mock.lastCall![1].action.onClick());
    expect(pinned()).toEqual([]);
    expect(recent()).toEqual(["First", "Second"]);
  });

  it("archives at the revision shown; the row leaves Recent, and Undo unarchives", async () => {
    const setSessionArchived = vi.fn(async ({ archived }: { archived: boolean }) => ({
      nodeDid: NODE,
      sessionId: "first",
      archivedAt: archived ? "2026-10-26T12:00:00Z" : null,
      revision: archived ? "8" : "9",
      outcome: "applied",
    }));
    const app = showNav([first, second], { setSessionArchived });
    const { u, menu } = await openActions("First");
    await u.click(within(menu).getByRole("menuitem", { name: "Archive" }));
    expect(setSessionArchived).toHaveBeenCalledWith({
      nodeDid: NODE,
      sessionId: "first",
      expectedRevision: "7",
      archived: true,
    });
    await waitFor(() =>
      expect(toast).toHaveBeenLastCalledWith("Archived", {
        action: expect.objectContaining({ label: "Undo" }),
      }),
    );
    /* the node's next snapshot carries the archive */
    act(() =>
      publish(app, [
        node({
          sessions: [
            { ...first, archivedAt: "2026-10-26T12:00:00Z", archiveRevision: "8" },
            second,
          ],
        }),
      ]),
    );
    expect(recent()).toEqual(["Second"]);

    act(() => toast.mock.lastCall![1].action.onClick());
    await waitFor(() =>
      expect(setSessionArchived).toHaveBeenLastCalledWith({
        nodeDid: NODE,
        sessionId: "first",
        expectedRevision: "8",
        archived: false,
      }),
    );
  });

  it("renames in the row, asking the session's own node", async () => {
    const renameSession = vi.fn().mockResolvedValue(undefined);
    showNav([first], { renameSession });
    const { u, menu } = await openActions("First");
    await u.click(within(menu).getByRole("menuitem", { name: "Rename" }));
    const field = screen.getByRole("textbox", { name: "Rename First" });
    await waitFor(() => expect(field).toHaveFocus());
    await u.clear(field);
    await u.type(field, "Renamed{Enter}");
    await waitFor(() =>
      expect(renameSession).toHaveBeenCalledWith({
        nodeDid: NODE,
        sessionId: "first",
        title: "Renamed",
      }),
    );
    expect(screen.queryByRole("textbox", { name: "Rename First" })).toBeNull();
  });

  it("leaves the title as it was on Escape", async () => {
    const renameSession = vi.fn();
    showNav([first], { renameSession });
    const { u, menu } = await openActions("First");
    await u.click(within(menu).getByRole("menuitem", { name: "Rename" }));
    await u.type(screen.getByRole("textbox", { name: "Rename First" }), "x{Escape}");
    expect(rowLink("First")).toHaveAttribute("href");
    expect(renameSession).not.toHaveBeenCalled();
  });

  it("carries the menu in the rail's panel", async () => {
    const app = testApp({ deployments: [node({ sessions: [first, second] })] });
    renderRouted(app, { name: "sessions" }, (route) => (
      <TooltipProvider>
        <RailFlyout route={route} mode="expanded" settings={null}>
          {null}
        </RailFlyout>
      </TooltipProvider>
    ));
    const u = userEvent.setup();
    await u.pointer({
      keys: "[MouseRight]",
      target: rowLink("First"),
    });
    expect(itemsOf(await screen.findByRole("menu"))).toEqual([
      "Rename",
      "Pin",
      "Copy",
      "Archive",
    ]);
    expect(screen.getAllByRole("menu")).toHaveLength(1);
    await u.keyboard("{Escape}");
    await menuClosed();
    const { menu } = await openActions("Second");
    expect(itemsOf(menu)).toContain("Archive");
  });

  it("drops an open rename draft when switching between nodes that share a sessionId", async () => {
    const otherNodeDid = "did:key:z6MkOther";
    const renameSession = vi.fn().mockResolvedValue(undefined);
    const onFirst = summary({ sessionId: "shared", nodeDid: NODE, title: "Alpha" });
    const onOther = summary({
      sessionId: "shared",
      nodeDid: otherNodeDid,
      title: "Beta",
    });
    const app = testApp({
      api: {
        fetchDesktopSnapshot: vi
          .fn()
          .mockResolvedValue({ bootstrap: {}, client: null }),
        renameSession,
      },
      deployments: [
        node({ sessions: [onFirst] }),
        node({ nodeDid: otherNodeDid, label: "Other", sessions: [onOther] }),
      ],
      selection: { nodeDid: NODE },
    });
    /* cover both Pinned and Recent by pinning the shared session on both nodes */
    preferences.setPinned(sessionKeyOf(onFirst), true);
    preferences.setPinned(sessionKeyOf(onOther), true);
    renderIn(
      app,
      <TooltipProvider>
        <NavPanel route={{ name: "sessions" }} settings={null} syncRow={false} />
      </TooltipProvider>,
    );

    const { u, menu } = await openActions("Alpha");
    await u.click(within(menu).getByRole("menuitem", { name: "Rename" }));
    const field = screen.getByRole("textbox", { name: "Rename Alpha" });
    await u.type(field, " Draft");

    act(() => app.actions.selectNode(otherNodeDid));
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(rowLink("Beta")).toHaveAttribute("href", expect.stringContaining("shared"));
    expect(renameSession).not.toHaveBeenCalled();

    /* repeat in Recent (unpinned on both nodes) */
    act(() => {
      preferences.setPinned(sessionKeyOf(onFirst), false);
      preferences.setPinned(sessionKeyOf(onOther), false);
      app.actions.selectNode(NODE);
    });
    const recentActions = await openActions("Alpha");
    await recentActions.u.click(
      within(recentActions.menu).getByRole("menuitem", { name: "Rename" }),
    );
    await recentActions.u.type(
      screen.getByRole("textbox", { name: "Rename Alpha" }),
      " Draft",
    );

    act(() => app.actions.selectNode(otherNodeDid));
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(rowLink("Beta")).toHaveAttribute("href", expect.stringContaining("shared"));
    expect(renameSession).not.toHaveBeenCalled();
  });

  it("hides actions and keeps native context menu while renaming inside the rail", async () => {
    const renameSession = vi.fn().mockResolvedValue(undefined);
    const app = testApp({
      api: { renameSession },
      deployments: [node({ sessions: [first, second] })],
    });
    renderRouted(app, { name: "sessions" }, (route) => (
      <TooltipProvider>
        <RailFlyout route={route} mode="expanded" settings={null}>
          {null}
        </RailFlyout>
      </TooltipProvider>
    ));
    const { u, menu } = await openActions("First");
    await u.click(within(menu).getByRole("menuitem", { name: "Rename" }));
    const field = screen.getByRole("textbox", { name: "Rename First" });
    await waitFor(() => expect(field).toHaveFocus());
    expect(screen.queryByRole("button", { name: "First actions" })).toBeNull();

    await u.type(field, " Draft");
    const event = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
    const notPrevented = field.dispatchEvent(event);
    expect(notPrevented).toBe(true);
    expect(screen.queryByRole("menu")).toBeNull();
    expect(field).toHaveFocus();
    expect(renameSession).not.toHaveBeenCalled();
  });

  it("omits the context menu trigger where nothing hovers so touchstart bubbles", () => {
    vi.spyOn(window, "matchMedia").mockImplementation(
      (query) =>
        ({
          matches: query === "(hover: none)",
          media: query,
          addEventListener: () => {},
          removeEventListener: () => {},
        }) as unknown as MediaQueryList,
    );
    const onTouchStart = vi.fn();
    const app = testApp({ deployments: [node({ sessions: [first] })] });
    renderIn(
      app,
      <div onTouchStart={onTouchStart}>
        <TooltipProvider>
          <NavPanel route={{ name: "sessions" }} settings={null} syncRow={false} />
        </TooltipProvider>
      </div>,
    );
    const link = rowLink("First");
    expect(link.closest("li")).not.toHaveAttribute("data-slot", "context-menu-trigger");
    fireEvent.touchStart(link, { touches: [{ clientX: 200, clientY: 300 }] });
    expect(onTouchStart).toHaveBeenCalledOnce();
  });
});

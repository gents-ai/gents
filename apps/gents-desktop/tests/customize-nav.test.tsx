import { act, fireEvent, renderHook, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { SessionSummary } from "@source-inc/gents-desktop-client";
import { isListed, SECTIONS } from "../src/ui/screens/agent/sections";
import { TooltipProvider } from "@gents/ui/components/tooltip";
import { useExclusivePopover } from "../src/ui/hooks/useExclusivePopover";
import { afterEach, describe, expect, it } from "vitest";

import {
  CustomizeNavDialog,
  NavMenu,
  openCustomizeNav,
} from "../src/ui/app/CustomizeNav";
import {
  APP_FOOTER_ROWS,
  APP_NAV_ROWS,
  arrange,
  configRow,
  NAV_SECTIONS,
  drawNavRows,
  NAV_STATUS,
  useNavFooter,
} from "../src/ui/app/navLayout";
import { NavPanel } from "../src/ui/app/RailFlyout";
import {
  DEFAULT_NAV_LAYOUT,
  preferences,
  useNavLayout,
  useNavHidden,
  useNavMode,
  restorePreferences,
  resetPreferences,
} from "../src/ui/preferences";
import { sessionKeyOf } from "../src/hooks/fleetStore";
import { deployment } from "./config-panel-wiring/fixtures";
import { node, renderIn, testApp } from "./app-fixture";

afterEach(() => resetPreferences());

/* the app's own items and its configuration pages, as the nav offers them */
/* the rows a sidebar lists with every experimental feature off */
const ROWS = [
  ...APP_NAV_ROWS.filter((row) => !row.flag),
  ...SECTIONS.filter(isListed).map((section) => configRow(section, true)),
];

const ids = (layout: Parameters<typeof arrange>[1]) =>
  arrange(ROWS, layout)
    .filter(({ shown }) => shown)
    .map(({ row }) => row.id);

describe("arranging the nav", () => {
  it("gives every entry its own id, since an entry is shown or hidden by id", () => {
    const ids = [...ROWS, ...NAV_SECTIONS, ...APP_FOOTER_ROWS, NAV_STATUS].map(
      (entry) => entry.id,
    );
    expect(new Set(ids).size).toBe(ids.length);
  });

  it("shows the app's own items in their order, and the optional ones only once chosen", () => {
    expect(ids({ order: [], shown: {} })).toEqual(["new-session", "packs", "sessions"]);
    expect(ids({ order: [], shown: { "config:tasks": true, packs: false } })).toEqual([
      "new-session",
      "sessions",
      "config:tasks",
    ]);
  });

  it("follows the saved order, keeping an item it doesn't name after the named ones", () => {
    expect(ids({ order: ["sessions", "gone", "new-session"], shown: {} })).toEqual([
      "sessions",
      "new-session",
      "packs",
    ]);
  });

  it("restores only well-formed layouts", () => {
    const defaults = {
      ...restorePreferences({}, {} as never),
      navLayout: DEFAULT_NAV_LAYOUT,
    };
    expect(
      restorePreferences(
        { navLayout: { order: ["packs", 3], shown: { tasks: true, packs: "no" } } },
        defaults,
      ).navLayout,
    ).toEqual({ order: ["packs"], shown: { tasks: true } });
    expect(restorePreferences({ navLayout: "x" }, defaults).navLayout).toEqual(
      defaults.navLayout,
    );
  });
});

const session = (n: number): SessionSummary => ({
  sessionId: `s${n}`,
  nodeDid: deployment.nodeDid,
  requesterDid: null,
  startedBy: null,
  latestRequestDocId: null,
  latestRequestId: null,
  closedAt: null,
  archivedAt: null,
  archiveRevision: "1",
  tags: [],
  provenance: null,
  title: `Session ${n}`,
  previewText: null,
  status: null,
  agentDid: null,
  taskId: null,
  taskName: null,
  triggerId: null,
  triggerKind: null,
  createdAt: null,
  updatedAt: `2026-10-26T${String(10 + n).padStart(2, "0")}:00:00Z`,
  turnState: "completed",
  messageCount: null,
  toolCallCount: null,
});

function panel(sessions: SessionSummary[] = []) {
  return renderIn(
    testApp({ deployments: [node({ sessions })] }),
    <TooltipProvider>
      <NavPanel route={{ name: "sessions" }} settings={null} syncRow={false} />
      <CustomizeNavDialog />
    </TooltipProvider>,
  );
}

/* the nav's top items, in the order drawn */
const TOP = ["New session", "Packs", "Sessions", "Tasks"];
const labels = () =>
  screen
    .getAllByRole("link", { hidden: true })
    /* a row also holds its key hint and count, after its label */
    .map((link) => TOP.find((name) => link.textContent?.startsWith(name)))
    .filter((name) => name !== undefined);

describe("customizing the nav", () => {
  it("exposes the sidebar customization sheet as a modal dialog", () => {
    panel();
    act(() => openCustomizeNav());
    expect(screen.getByRole("dialog", { name: "Customize sidebar" })).toHaveAttribute(
      "aria-modal",
      "true",
    );
  });

  it("waits for a closing popover to go before it opens, so dialogs never stack", () => {
    /* Bombadil desktop_shell_does_not_stack_dialogs: the startup-node picker,
       still mounted for its exit animation, and the sheet were both dialogs */
    const picker = renderHook(() => useExclusivePopover());
    act(() => picker.result.current.onOpenChange(true));
    act(() => picker.result.current.popupRef(document.createElement("div")));
    panel();
    act(() => openCustomizeNav());
    expect(screen.queryByRole("dialog", { name: "Customize sidebar" })).toBeNull();
    expect(picker.result.current.open).toBe(false);
    act(() => picker.result.current.onOpenChangeComplete(false));
    act(() => picker.result.current.popupRef(null));
    expect(
      screen.getByRole("dialog", { name: "Customize sidebar" }),
    ).toBeInTheDocument();
    picker.unmount();
  });

  it("draws the default items until the person customizes them", () => {
    panel();
    expect(labels()).toEqual(["New session", "Packs", "Sessions"]);
  });

  it("reorders, removes and adds items from the sheet, and restores the defaults", async () => {
    panel();
    act(() => openCustomizeNav());
    const sheet = within(screen.getByTestId("customize-nav"));
    /* the sheet lists what the nav shows; the rest waits under Add */
    expect(sheet.queryByRole("button", { name: "Move Tasks" })).toBeNull();

    fireEvent.click(sheet.getByRole("button", { name: "Remove Packs" }));
    fireEvent.click(sheet.getByRole("button", { name: "Add to Items" }));
    /* the node's configuration pages are offered together, a level down */
    expect(screen.queryByRole("menuitem", { name: "Tasks" })).toBeNull();
    (await screen.findByRole("menuitem", { name: "Configuration" })).focus();
    await userEvent.setup({ pointerEventsCheck: 0 }).keyboard("{ArrowRight}");
    fireEvent.click(await screen.findByRole("menuitem", { name: "Tasks" }));
    /* past New session */
    fireEvent.keyDown(sheet.getByRole("button", { name: "Move Sessions" }), {
      key: "ArrowUp",
    });
    expect(labels()).toEqual(["Sessions", "New session", "Tasks"]);
    expect(sheet.queryByRole("button", { name: "Move Packs" })).toBeNull();

    fireEvent.click(sheet.getByRole("button", { name: "Restore defaults" }));
    expect(labels()).toEqual(["New session", "Packs", "Sessions"]);
    expect(sheet.getByRole("button", { name: "Restore defaults" })).toBeDisabled();
  });

  it("removes and adds back the foot's rows and the sync status, keeping Settings", async () => {
    const footer = renderHook(() => useNavFooter());
    renderIn(
      testApp({ deployments: [node()] }),
      <TooltipProvider>
        <NavPanel
          route={{ name: "sessions" }}
          settings={<a href="/settings">Settings</a>}
          syncRow
        />
        <CustomizeNavDialog />
      </TooltipProvider>,
    );
    act(() => openCustomizeNav());
    const sheet = within(screen.getByTestId("customize-nav"));
    const nodes = () => screen.queryByRole("link", { name: /^Nodes/, hidden: true });

    fireEvent.click(sheet.getByRole("button", { name: "Remove Nodes" }));
    fireEvent.click(sheet.getByRole("button", { name: "Remove Sync status" }));
    expect(nodes()).toBeNull();
    expect(footer.result.current.status).toBe(false);
    expect(
      screen.getByRole("link", { name: "Settings", hidden: true }),
    ).toBeInTheDocument();

    fireEvent.click(sheet.getByRole("button", { name: "Add to Bottom" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Sync status" }));
    fireEvent.click(sheet.getByRole("button", { name: "Add to Bottom" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Nodes" }));
    expect(nodes()).not.toBeNull();
    expect(footer.result.current.status).toBe(true);
  });
});

const headings = () =>
  screen
    .queryAllByText(/^(Pinned|Recent)$/, { selector: "p" })
    .map((p) => p.textContent);
const sessionLinks = () =>
  screen
    .getAllByRole("link", { hidden: true })
    .filter((a) => /Session \d+$/.test(a.textContent ?? ""));

describe("the expanded nav's sections", () => {
  const sessions = Array.from({ length: 10 }, (_, i) => session(i));

  it("reorders and hides Pinned and Recent, and lists as many recent sessions as chosen", async () => {
    preferences.setPinned(sessionKeyOf(sessions[0]!), true);
    panel(sessions);
    expect(headings()).toEqual(["Pinned", "Recent"]);
    /* one pinned, and the eight most recent */
    expect(sessionLinks()).toHaveLength(9);

    act(() => openCustomizeNav());
    const sheet = within(screen.getByTestId("customize-nav"));
    fireEvent.keyDown(sheet.getByRole("button", { name: "Move Recent" }), {
      key: "ArrowUp",
    });
    expect(headings()).toEqual(["Recent", "Pinned"]);

    fireEvent.click(sheet.getByRole("button", { name: "Recent sessions shown: 8" }));
    fireEvent.click(await screen.findByRole("menuitemradio", { name: "5 sessions" }));
    expect(sessionLinks()).toHaveLength(6);

    fireEvent.click(sheet.getByRole("button", { name: "Remove Pinned" }));
    expect(headings()).toEqual(["Recent"]);
    fireEvent.click(sheet.getByRole("button", { name: /^Add to Sections/ }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Pinned" }));
    expect(headings()).toEqual(["Recent", "Pinned"]);
  });

  it("draws the default sections until the person customizes them", () => {
    preferences.setPinned(sessionKeyOf(sessions[0]!), true);
    panel(sessions);
    expect(headings()).toEqual(["Pinned", "Recent"]);
    expect(sessionLinks()).toHaveLength(9);
  });
});

describe("the sidebar's context menu", () => {
  it("sets how the sidebar shows from its submenu, and opens the sheet", async () => {
    const mode = renderHook(() => useNavMode());
    const hidden = renderHook(() => useNavHidden());
    renderIn(
      testApp({ deployments: [node()] }),
      <>
        <NavMenu render={<nav data-testid="nav" />}>nav</NavMenu>
        <CustomizeNavDialog />
      </>,
    );
    fireEvent.contextMenu(screen.getByTestId("nav"));
    /* the modes sit a level down; the keyboard opens it once, where a
       pointer both hovers it open and clicks it, which can close it again */
    screen.getByRole("menuitem", { name: "Sidebar" }).focus();
    await userEvent.setup({ pointerEventsCheck: 0 }).keyboard("{ArrowRight}");
    expect(
      await screen.findByRole("menuitemradio", { name: "Open on hover" }),
    ).toHaveAttribute("aria-checked", "true");
    fireEvent.click(screen.getByRole("menuitemradio", { name: "Always open" }));
    expect(mode.result.current).toBe("expanded");

    /* Hidden is one of its choices too */
    fireEvent.contextMenu(screen.getByTestId("nav"));
    screen.getByRole("menuitem", { name: "Sidebar" }).focus();
    await userEvent.setup({ pointerEventsCheck: 0 }).keyboard("{ArrowRight}");
    fireEvent.click(await screen.findByRole("menuitemradio", { name: "Hidden" }));
    expect(hidden.result.current).toBe(true);

    fireEvent.contextMenu(screen.getByTestId("nav"));
    fireEvent.click(screen.getByRole("menuitem", { name: "Customize…" }));
    expect(screen.getByTestId("customize-nav")).toBeInTheDocument();
  });
});

describe("dividers", () => {
  const line = (id: string) => `|${id}`;
  const rowsOf = (ids: string[], drawn: Record<string, boolean> = {}) =>
    drawNavRows(
      ids.map((id) =>
        id.startsWith("divider:")
          ? { id, label: "Divider" as const, divider: true as const }
          : ROWS.find((row) => row.id === id)!,
      ),
      (row) => (drawn[row.id] === false ? null : row.id),
      line,
    );

  it("draws a line only between two drawn rows", () => {
    expect(
      rowsOf(
        [
          "divider:1",
          "new-session",
          "divider:2",
          "divider:3",
          "packs",
          "divider:4",
          "config:tasks",
          "divider:5",
        ],
        { "config:tasks": false },
      ),
    ).toEqual(["new-session", "|divider:2", "packs"]);
  });

  it("adds any number from the sheet, and removing one deletes it", async () => {
    panel();
    act(() => openCustomizeNav());
    const sheet = within(screen.getByTestId("customize-nav"));
    const addDivider = async () => {
      fireEvent.click(sheet.getByRole("button", { name: "Add to Items" }));
      fireEvent.click(await screen.findByRole("menuitem", { name: "Divider" }));
    };
    await addDivider();
    /* at the end of the list, with nothing after it, it isn't drawn */
    expect(screen.queryAllByTestId("nav-divider")).toHaveLength(0);
    fireEvent.keyDown(sheet.getAllByRole("button", { name: "Move Divider" })[0]!, {
      key: "ArrowUp",
    });
    expect(screen.getAllByTestId("nav-divider")).toHaveLength(1);
    await addDivider();
    expect(sheet.getAllByRole("button", { name: "Move Divider" })).toHaveLength(2);

    fireEvent.click(sheet.getAllByRole("button", { name: "Remove Divider" })[0]!);
    fireEvent.click(sheet.getAllByRole("button", { name: "Remove Divider" })[0]!);
    expect(sheet.queryAllByRole("button", { name: "Move Divider" })).toHaveLength(0);
    expect(screen.queryAllByTestId("nav-divider")).toHaveLength(0);
    const layout = renderHook(() => useNavLayout()).result.current;
    expect(layout.order.some((id) => id.startsWith("divider:"))).toBe(false);
    expect(Object.keys(layout.shown).some((id) => id.startsWith("divider:"))).toBe(
      false,
    );
  });
});

describe("dividers between sections", () => {
  const sessions = Array.from({ length: 3 }, (_, i) => session(i));

  it("draws one between two drawn sections, and none beside an empty one", async () => {
    panel(sessions);
    act(() => openCustomizeNav());
    const sheet = within(screen.getByTestId("customize-nav"));
    fireEvent.click(sheet.getByRole("button", { name: /^Add to Sections/ }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Divider" }));
    fireEvent.keyDown(sheet.getByRole("button", { name: "Move Divider" }), {
      key: "ArrowUp",
    });
    /* between Pinned and Recent, with nothing pinned: no line */
    expect(screen.queryAllByTestId("nav-divider")).toHaveLength(0);

    act(() => preferences.setPinned(sessionKeyOf(sessions[0]!), true));
    expect(screen.getAllByTestId("nav-divider")).toHaveLength(1);
    expect(renderHook(() => useNavLayout()).result.current.order).toContain(
      "divider:sections:1",
    );
  });
});

describe("the expanded nav's Nodes section", () => {
  const amy = () =>
    node({
      nodeDid: "did:key:amy",
      local: false,
      node: { ...deployment.node, nodeDid: "did:key:amy", displayName: "Amy" },
    });
  const show = (deployments: ReturnType<typeof node>[]) =>
    renderIn(
      testApp({ deployments, selection: { nodeDid: deployment.nodeDid } }),
      <TooltipProvider>
        <NavPanel route={{ name: "sessions" }} settings={null} syncRow={false} />
      </TooltipProvider>,
    );
  const list = () => screen.queryByRole("list", { name: "Nodes", hidden: true });

  it("lists every node once added, marks the current one, and switches on a click", () => {
    act(() => preferences.setNavLayout({ order: [], shown: { "node-list": true } }));
    show([node(), amy()]);
    const rows = within(list()!).getAllByRole("button", { hidden: true });
    expect(rows).toHaveLength(2);
    expect(rows[0]).toHaveAttribute("aria-current", "true");
    fireEvent.click(within(list()!).getByRole("button", { name: /Amy/, hidden: true }));
    expect(
      within(list()!).getByRole("button", { name: /Amy/, hidden: true }),
    ).toHaveAttribute("aria-current", "true");
  });

  it("isn't drawn while the only node is this machine's, nor until added", () => {
    act(() => preferences.setNavLayout({ order: [], shown: { "node-list": true } }));
    const { unmount } = show([node()]);
    expect(list()).toBeNull();
    unmount();
    act(() => preferences.resetNavLayout());
    show([node(), amy()]);
    expect(list()).toBeNull();
  });
});

import {
  act,
  fireEvent,
  renderHook,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { MailboxItemView, SessionSummary } from "@source-inc/gents-desktop-client";
import {
  openSearch,
  SearchButton,
  SearchPalette,
} from "../src/ui/screens/SearchPalette";
import { node, publish, renderIn, renderRouted, testApp } from "./app-fixture";
import { useExclusivePopover } from "../src/ui/hooks/useExclusivePopover";
import { MailboxStack } from "../src/ui/screens/MailboxStack";
import { avatarSrc } from "@/lib/avatar";
import type { Route } from "@/lib/router";

const NODE = "did:key:z6MkAgent";

const session = (
  sessionId: string,
  over: Partial<SessionSummary> = {},
): SessionSummary => ({
  sessionId,
  nodeDid: NODE,
  requesterDid: null,
  startedBy: null,
  latestRequestDocId: null,
  latestRequestId: null,
  closedAt: null,
  archivedAt: null,
  archiveRevision: "",
  tags: [],
  provenance: null,
  title: sessionId,
  previewText: null,
  status: null,
  agentDid: "default",
  taskId: null,
  taskName: null,
  triggerId: null,
  triggerKind: null,
  createdAt: null,
  updatedAt: null,
  turnState: "completed",
  messageCount: null,
  toolCallCount: null,
  ...over,
});

const question = {
  itemId: "q1",
  itemKey: "q1",
  requesterDid: "did:key:me",
  nodeDid: NODE,
  status: "open",
  kind: "ask",
  action: "answer",
  title: "Which branch should I use?",
  summary: null,
  payload: null,
  sourceKind: "request",
  sourceId: "r1",
  sessionId: "release",
  requestId: null,
  causeDocId: null,
  targetNodeDid: NODE,
  targetAgentDid: "default",
  expectedCollection: null,
  parentItemId: null,
  deadlineAt: null,
  createdAt: "2026-10-26T10:00:00Z",
} satisfies MailboxItemView;

function open(from: Route = { name: "sessions" }) {
  const app = testApp({
    deployments: [
      node({
        sessions: [
          session("release", {
            title: "Release check",
            updatedAt: "2026-10-26T09:00:00Z",
          }),
          session("notes", {
            title: "Unreleased notes",
            updatedAt: "2026-10-26T11:00:00Z",
          }),
          session("worker", {
            title: "Worker run",
            updatedAt: "2026-10-26T12:00:00Z",
            startedBy: {
              sessionId: "release",
              nodeDid: NODE,
              requesterDid: null,
              causeRequestDocId: "d",
            },
          }),
        ],
        mailboxItems: [question],
      }),
    ],
    selection: { nodeDid: NODE },
  });
  const view = renderRouted(app, from, () => <SearchPalette />);
  act(() => openSearch());
  return view;
}

const groupNames = () =>
  screen.getAllByRole("group").map((g) => g.getAttribute("aria-label"));
const options = (group: string) =>
  within(screen.getByRole("group", { name: group }))
    .getAllByRole("option")
    .map((o) => o.textContent);

describe("the search palette", () => {
  it("previews the chosen session or node beside the list, and nothing for other kinds", () => {
    const view = open({ name: "session", sessionId: "release", nodeDid: NODE });
    expect(screen.queryByTestId("search-preview")).toBeNull();
    act(() => openSearch({ kind: "session" }));
    const preview = () => within(screen.getByTestId("search-preview"));
    expect(preview().getByRole("link", { name: "Worker run" })).toBeInTheDocument();
    fireEvent.keyDown(screen.getByRole("combobox"), { key: "ArrowDown" });
    expect(
      preview().getByRole("link", { name: "Unreleased notes" }),
    ).toBeInTheDocument();
    act(() => openSearch({ kind: "node" }));
    expect(preview().getByRole("link", { name: /Release check/ })).toBeInTheDocument();
    /* Enter would switch to the node; with the command key it leads to its
       sessions, and the palette closes behind it */
    fireEvent.keyDown(screen.getByRole("combobox"), { key: "Enter", metaKey: true });
    expect(view.nav().route).toMatchObject({ name: "sessions" });
  });

  it("reaches the preview and the scope's button from the keyboard", () => {
    const view = open();
    act(() =>
      openSearch({ kind: "session", scope: { label: "Default", holds: () => true } }),
    );
    const box = screen.getByRole<HTMLInputElement>("combobox", { name: "Search" });
    const key = (name: string, init = {}) =>
      fireEvent.keyDown(document.activeElement!, { key: name, ...init });
    const links = () =>
      within(screen.getByRole("group", { name: "Preview" })).getAllByRole("link");
    act(() => box.focus());

    /* → acts on the text until its end is reached */
    fireEvent.change(box, { target: { value: "r" } });
    box.setSelectionRange(0, 0);
    key("ArrowRight");
    expect(box).toHaveFocus();
    fireEvent.change(box, { target: { value: "" } });

    act(() => openSearch({ kind: "node", scope: null }));
    key("ArrowRight");
    expect(links().length).toBeGreaterThan(1);
    expect(links()[0]).toHaveFocus();
    key("Tab");
    expect(links()[1]).toHaveFocus();
    key("ArrowUp");
    expect(links()[0]).toHaveFocus();
    key("ArrowLeft");
    expect(box).toHaveFocus();
    act(() =>
      openSearch({ kind: "session", scope: { label: "Default", holds: () => true } }),
    );
    key("ArrowRight");
    key("Tab", { shiftKey: true });
    expect(box).toHaveFocus();

    key("ArrowLeft");
    const off = screen.getByRole("button", { name: /^Search every session/ });
    expect(off).toHaveFocus();
    key("ArrowRight");
    expect(box).toHaveFocus();

    /* with words typed too, from their start; an input method keeps the
       arrows it composes with */
    fireEvent.change(box, { target: { value: "e" } });
    box.setSelectionRange(1, 1);
    key("ArrowLeft");
    expect(box).toHaveFocus();
    key("ArrowRight", { isComposing: true });
    expect(box).toHaveFocus();
    box.setSelectionRange(0, 0);
    key("ArrowLeft");
    expect(off).toHaveFocus();
    key("Backspace");
    expect(box).toHaveFocus();
    expect(screen.queryByRole("button", { name: /^Search every session/ })).toBeNull();

    /* Enter on a link is the link's, not the chosen result's */
    fireEvent.change(box, { target: { value: "" } });
    key("ArrowRight");
    const before = view.nav().route;
    expect(links()[0]).toHaveFocus();
    key("Enter");
    expect(view.nav().route).toEqual(before);
  });

  it("gives focus back to the field when a button in the preview is pressed or gone", async () => {
    const start = vi.fn().mockResolvedValue({ state: "running" });
    const app = testApp({
      api: {
        managedServerStatus: vi.fn().mockResolvedValue({ state: "stopped" }),
        startManagedServer: start,
      },
      snapshot: {
        bootstrap: { initNodeDid: "did:key:home" },
        client: { deployments: [node({ nodeDid: "did:key:home" })] },
      },
    });
    act(() =>
      app.stores.localServer.setState({ status: { state: "stopped" } } as never),
    );
    renderIn(app, <SearchPalette />);
    act(() => openSearch({ kind: "node" }));
    const box = screen.getByRole("combobox", { name: "Search" });
    const button = screen.getByRole("button", { name: /Start node/ });
    act(() => button.focus());
    fireEvent.click(button);
    expect(box).toHaveFocus();
    await waitFor(() => expect(start).toHaveBeenCalled());

    /* focus left on the dialog: the next key goes to the field */
    const dialog = screen.getByTestId("search-palette");
    act(() => dialog.focus());
    fireEvent.keyDown(dialog, { key: "c", metaKey: true });
    expect(dialog).toHaveFocus();
    fireEvent.keyDown(dialog, { key: "ArrowDown" });
    expect(box).toHaveFocus();
    act(() => box.blur());
    expect(document.body).toHaveFocus();
    fireEvent.keyDown(document.body, { key: "r" });
    expect(box).toHaveFocus();
  });

  it("asks the system not to autocorrect the query, so ↓ reaches the results", () => {
    open();
    const field = screen.getByRole("combobox");
    expect(field).toHaveAttribute("autocorrect", "off");
    expect(field).toHaveAttribute("autocapitalize", "off");
    expect(field).toHaveAttribute("writingsuggestions", "false");
    expect(field).toHaveAttribute("spellcheck", "false");
  });

  it("opens an item on the active node in the mailbox's dialog, over the page", () => {
    const app = testApp({
      deployments: [
        node({
          sessions: [session("release", { title: "Release check" })],
          mailboxItems: [question],
        }),
      ],
      selection: { nodeDid: NODE },
    });
    renderRouted(app, { name: "sessions" }, (route) => (
      <>
        <SearchPalette />
        <MailboxStack route={route} />
      </>
    ));
    act(() => openSearch());
    fireEvent.click(
      within(screen.getByRole("group", { name: "Needs attention" })).getByRole(
        "option",
      ),
    );
    const dialog = screen.getByTestId("mailbox-dialog");
    expect(
      within(dialog).getByRole("heading", { name: "Which branch should I use?" }),
    ).toBeVisible();
    expect(screen.queryByRole("combobox", { name: "Search" })).toBeNull();
  });

  it("waits for the current overlay to acknowledge its exit before opening", async () => {
    const previous = renderHook(() => useExclusivePopover());
    act(() => previous.result.current.onOpenChange(true));
    act(() => previous.result.current.popupRef(document.createElement("div")));
    renderIn(testApp({ deployments: [node()] }), <SearchPalette />);
    act(() => openSearch());
    expect(previous.result.current.open).toBe(false);
    expect(screen.queryByRole("combobox", { name: "Search" })).toBeNull();
    act(() => previous.result.current.onOpenChangeComplete(false));
    expect(screen.queryByRole("combobox", { name: "Search" })).toBeNull();
    act(() => previous.result.current.popupRef(null));
    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: "Search" })).toHaveFocus(),
    );
  });

  it("clears the external open request when another popup replaces Search", async () => {
    const next = renderHook(() => useExclusivePopover());
    renderIn(testApp({ deployments: [node()] }), <SearchPalette />);
    act(() => openSearch());
    expect(screen.getByRole("combobox", { name: "Search" })).toBeVisible();
    act(() => next.result.current.onOpenChange(true));
    await waitFor(() => expect(next.result.current.open).toBe(true));
    expect(screen.queryByRole("combobox", { name: "Search" })).toBeNull();
  });

  it("opens on what needs attention, recent sessions and actions", () => {
    open();
    expect(groupNames()).toEqual(["Needs attention", "Recent sessions", "Actions"]);
    expect(options("Needs attention")[0]).toContain("Which branch should I use?");
    expect(options("Recent sessions").map((t) => t!.split("Default")[0])).toEqual([
      "Unreleased notes",
      "Release check",
    ]);
  });

  it("opens short, and lists a group's rest from its Show more row", () => {
    open();
    /* seven actions: three, then a row for the other four */
    expect(options("Actions")).toEqual([
      "New session",
      "Go to sessions",
      "Go to mailbox",
      "Show 4 more",
    ]);
    const input = screen.getByRole("combobox", { name: "Search" });
    const rows = screen.getAllByRole("option");
    for (let i = 0; i < rows.length - 1; i++)
      fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(screen.getByRole("option", { name: "Show 4 more" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    fireEvent.keyDown(input, { key: "Enter" });
    expect(options("Actions")).toEqual([
      "New session",
      "Go to sessions",
      "Go to mailbox",
      "Go to packs",
      "Go to nodes",
      "Open settings",
      "Switch node…",
    ]);
    /* the palette stays open, on the first row it revealed */
    expect(screen.getByRole("option", { name: "Go to packs" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
  });

  it.each(["keyboard", "hover"])(
    "keeps the %s choice when a running session moves above it",
    (input) => {
      const first = session("first", { updatedAt: "2026-10-26T11:00:00Z" });
      const chosen = session("chosen", { updatedAt: "2026-10-26T10:00:00Z" });
      const live = session("live", {
        turnState: "running",
        updatedAt: "2026-10-26T09:00:00Z",
      });
      const app = testApp({
        deployments: [node({ sessions: [first, chosen, live] })],
        selection: { nodeDid: NODE, sessionId: "live" },
      });
      const view = renderRouted(
        app,
        { name: "session", nodeDid: NODE, sessionId: "live" },
        () => <SearchPalette />,
      );
      act(() => openSearch({ kind: "session" }));
      const box = screen.getByRole("combobox", { name: "Search" });
      if (input === "keyboard") fireEvent.keyDown(box, { key: "ArrowDown" });
      else fireEvent.mouseMove(screen.getByText("chosen"));
      const row = screen.getByRole("option", { selected: true });
      expect(row).toHaveTextContent("chosen");

      const updated = { ...live, updatedAt: "2026-10-26T12:00:00Z" };
      act(() => publish(app, [node({ sessions: [first, chosen, updated] })]));
      expect(screen.getAllByRole("option")[0]).toHaveTextContent("live");
      expect(box).toHaveAttribute("aria-activedescendant", row.id);
      expect(screen.getByRole("option", { selected: true })).toHaveTextContent(
        "chosen",
      );
      fireEvent.keyDown(box, { key: "Enter" });
      expect(view.nav().route).toEqual({
        name: "session",
        sessionId: "chosen",
        nodeDid: NODE,
      });
    },
  );

  it("follows Show more when a group appears above it, then selects the first revealed row", () => {
    const app = testApp({ deployments: [node()] });
    renderIn(app, <SearchPalette />);
    act(() => openSearch());
    const box = screen.getByRole("combobox", { name: "Search" });
    fireEvent.keyDown(box, { key: "ArrowUp" });
    expect(screen.getByRole("option", { selected: true })).toHaveTextContent(
      "Show 4 more",
    );
    act(() => publish(app, [node({ mailboxItems: [question] })]));
    fireEvent.keyDown(box, { key: "Enter" });
    expect(screen.getByRole("option", { selected: true })).toHaveTextContent(
      "Go to packs",
    );
    act(() => publish(app, [node()]));
    expect(screen.getByRole("option", { selected: true })).toHaveTextContent(
      "Go to packs",
    );
  });

  it("ranks matches, narrows by kind and opens the chosen session", async () => {
    const view = open();
    const box = screen.getByRole("combobox", { name: "Search" });
    fireEvent.change(box, { target: { value: "rel" } });
    expect((await screen.findAllByRole("option"))[0]).toHaveTextContent(
      "Release check",
    );
    expect(options("Sessions").map((t) => t!.split("Default")[0])).toEqual([
      "Release check",
      "Unreleased notes",
    ]);
    fireEvent.keyDown(box, { key: "Tab" });
    expect(screen.getByRole("radio", { name: "Sessions" })).toHaveAttribute(
      "aria-checked",
      "true",
    );
    /* an input method's Enter only confirms its text */
    fireEvent.keyDown(box, { key: "Enter", keyCode: 229 });
    expect(screen.getByRole("combobox", { name: "Search" })).toBe(box);
    fireEvent.keyDown(box, { key: "Enter" });
    expect(view.nav().route).toEqual({
      name: "session",
      sessionId: "release",
      nodeDid: NODE,
    });
    expect(screen.queryByRole("combobox", { name: "Search" })).toBeNull();
  });

  it("narrows sessions by typed filters, naming them, and completes one from the list", async () => {
    open();
    const box = screen.getByRole<HTMLInputElement>("combobox", { name: "Search" });
    const titles = () =>
      screen.queryAllByRole("option").map((o) => o.textContent!.split("Default")[0]);
    fireEvent.click(screen.getByRole("button", { name: "Filter sessions by from" }));
    expect(box.value).toBe("from:");
    expect(screen.queryByRole("button", { name: /^Filter sessions by/ })).toBeNull();
    await waitFor(() =>
      expect(options("Filters")).toEqual(["from:me", "from:task", "from:session"]),
    );
    fireEvent.change(box, { target: { value: "from:session" } });
    await waitFor(() => expect(titles()).toEqual(["Worker run"]));
    expect(groupNames()).toContain("Sessions");
    fireEvent.change(box, { target: { value: "from:me agent:def rel" } });
    await waitFor(() =>
      expect(titles()).toEqual(["Release check", "Unreleased notes"]),
    );
    fireEvent.change(box, { target: { value: "rel is:f" } });
    await waitFor(() =>
      expect(options("Filters")).toEqual(["is:failed", "is:finished"]),
    );
    /* the arrows and Enter complete it, without opening anything */
    fireEvent.keyDown(box, { key: "ArrowDown" });
    fireEvent.keyDown(box, { key: "Enter" });
    expect(box).toHaveFocus();
    expect(box.value).toBe("rel is:finished ");
    await waitFor(() =>
      expect(titles()).toEqual(["Release check", "Unreleased notes"]),
    );
    fireEvent.change(box, { target: { value: "is:running" } });
    expect(await screen.findByText("Nothing matches “is:running”")).toBeTruthy();
  });

  it("goes to the experimental features settings", async () => {
    const view = open();
    const box = screen.getByRole("combobox", { name: "Search" });
    fireEvent.change(box, { target: { value: "experimental" } });
    expect((await screen.findAllByRole("option"))[0]).toHaveTextContent(
      "Experimental features",
    );
    fireEvent.keyDown(box, { key: "Enter" });
    expect(view.nav().route).toEqual({ name: "settings", section: "experimental" });
  });

  it("goes to the appearance settings", async () => {
    const view = open();
    const box = screen.getByRole("combobox", { name: "Search" });
    fireEvent.change(box, { target: { value: "appearance" } });
    expect((await screen.findAllByRole("option"))[0]).toHaveTextContent("Appearance");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(view.nav().route).toEqual({ name: "settings", section: "appearance" });
  });

  it("finds a node by its name and switches to it", async () => {
    const app = testApp({
      deployments: [
        node(),
        node({
          nodeDid: "did:key:juno",
          label: "Juno",
          local: false,
          node: { ...node().node, nodeDid: "did:key:juno", displayName: null },
        }),
      ],
      selection: { nodeDid: NODE },
    });
    renderIn(app, <SearchPalette />);
    act(() => openSearch());
    fireEvent.change(screen.getByRole("combobox", { name: "Search" }), {
      target: { value: "juno" },
    });
    expect(groupNames()[0]).toBe("Nodes");
    const juno = options("Nodes")[0];
    expect(juno).toContain("Juno");
    expect(juno).toContain("Remote");
    fireEvent.keyDown(screen.getByRole("combobox", { name: "Search" }), {
      key: "Enter",
    });
    await waitFor(() =>
      expect(app.stores.selection.getState().nodeDid).toBe("did:key:juno"),
    );
  });

  it("draws a node result with the node's saved portrait", () => {
    const app = testApp({
      deployments: [
        node(),
        node({
          nodeDid: "did:key:juno",
          label: "Juno",
          local: false,
          nodeConfig: { node_did: "did:key:juno", avatar: "12" },
          node: { ...node().node, nodeDid: "did:key:juno", displayName: null },
        }),
      ],
      selection: { nodeDid: NODE },
    });
    renderIn(app, <SearchPalette />);
    act(() => openSearch());
    fireEvent.change(screen.getByRole("combobox", { name: "Search" }), {
      target: { value: "juno" },
    });
    const juno = screen
      .getAllByRole("option")
      .find((o) => o.textContent?.includes("Juno"));
    expect(juno?.querySelector(`img[src="${avatarSrc("12")}"]`)).not.toBeNull();
    fireEvent.keyDown(screen.getByRole("combobox", { name: "Search" }), {
      key: "Escape",
    });
  });

  it("names the pack an agent came from, and finds its agents by the pack", () => {
    const base = node();
    renderIn(
      testApp({
        deployments: [
          node({
            agents: [
              ...base.agents,
              {
                ...base.agents[0]!,
                agentDid: "lister",
                displayName: "Lister",
                isDefault: false,
                tags: ["gents:pack:demo-research"],
              },
            ],
          }),
        ],
        selection: { nodeDid: NODE },
      }),
      <SearchPalette />,
    );
    act(() => openSearch());
    fireEvent.change(screen.getByRole("combobox", { name: "Search" }), {
      target: { value: "demo-research" },
    });
    const agents = options("Agents");
    expect(agents).toHaveLength(1);
    expect(agents[0]).toContain("Lister");
    expect(agents[0]).toContain("demo-research");
    /* the person's own agents name only their node */
    fireEvent.change(screen.getByRole("combobox", { name: "Search" }), {
      target: { value: "ops" },
    });
    expect(options("Agents")[0]).not.toContain("·");
    fireEvent.keyDown(screen.getByRole("combobox", { name: "Search" }), {
      key: "Escape",
    });
  });

  it("opens from the title bar's Search button", async () => {
    renderIn(
      testApp({ deployments: [node()] }),
      <>
        <SearchButton />
        <SearchPalette />
      </>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Search" }));
    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: "Search" })).toHaveFocus(),
    );
  });
});

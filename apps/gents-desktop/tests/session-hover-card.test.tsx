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
import { resetPreferences } from "@/ui/preferences";
import { deployment } from "./config-panel-wiring/fixtures";
import { node, publish, renderIn, renderRouted, testApp } from "./app-fixture";

vi.mock("sonner", () => ({ toast: Object.assign(vi.fn(), { error: vi.fn() }) }));

const NODE = deployment.nodeDid;
const NOW = Date.parse("2026-10-26T12:00:00Z");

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
  agentDid: "ops",
  taskId: null,
  taskName: null,
  triggerId: null,
  triggerKind: null,
  createdAt: "2026-10-26T09:00:00Z",
  updatedAt: "2026-10-26T11:00:00Z",
  turnState: "completed",
  messageCount: null,
  toolCallCount: null,
  ...overrides,
});
const LONG = "Work out why the nightly import skips rows that carry two currencies";
const first = summary({ title: LONG });
const second = summary({
  sessionId: "second",
  title: "Second",
  agentDid: "default",
  turnState: "failed",
  taskId: "digest",
  taskName: "Morning digest",
  triggerKind: "schedule",
  updatedAt: "2026-10-26T10:00:00Z",
});

function showNav(sessions: SessionSummary[], nodes: unknown[] = []) {
  const app = testApp({ deployments: [node({ sessions }), ...nodes] });
  renderIn(
    app,
    <TooltipProvider>
      <NavPanel route={{ name: "sessions" }} settings={null} syncRow={false} />
    </TooltipProvider>,
  );
  return app;
}

const rowLink = (title: string) => screen.getByText(title).closest("a")!;
const card = () => screen.queryByTestId("session-hover-card");
/* a card's facts, each its label run into its value */
const facts = () =>
  [...card()!.querySelectorAll(".grid-cols-subgrid")].map((line) => line.textContent);
const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
const user = () => userEvent.setup({ advanceTimers: vi.advanceTimersByTime });

/* where nothing hovers, as on a touch layout */
function noHover() {
  vi.spyOn(window, "matchMedia").mockImplementation(
    (query) =>
      ({
        matches: query === "(hover: none)",
        media: query,
        addEventListener: () => {},
        removeEventListener: () => {},
      }) as unknown as MediaQueryList,
  );
}

beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true, now: NOW });
  resetListViews();
  resetPreferences();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  resetPreferences();
});

describe("a session's hover card in the side nav", () => {
  it("opens after the wait with the session's title, agent, state and times", async () => {
    showNav([first, second]);
    const u = user();
    const link = rowLink(LONG);
    await u.hover(link);
    await pass(400);
    expect(card()).toBeNull();
    await pass(200);
    await waitFor(() => expect(card()).toBeVisible());
    expect(within(card()!).getByRole("link", { name: LONG })).toHaveAttribute(
      "href",
      expect.stringContaining("first"),
    );
    /* one node, the active one: no line for it */
    expect(facts()).toEqual([
      "AgentOps",
      "StateFinished",
      "Started3h · last active 1h",
    ]);
    /* the row keeps the focus it had, and still leads to its session */
    expect(card()).not.toContainElement(document.activeElement as HTMLElement);
    expect(link).toHaveAttribute("href", expect.stringContaining("first"));
  });

  it("says a failed session failed, and leaves out what started it", async () => {
    showNav([first, second]);
    await user().hover(rowLink("Second"));
    await pass(600);
    await waitFor(() => expect(card()).toBeVisible());
    expect(facts()).toEqual([
      "AgentDefault",
      "StateFailed",
      "Started3h · last active 2h",
    ]);
    expect(card()).not.toHaveTextContent(/Started by|Morning digest/);
  });

  it("names the node once there is more than one, and a running session's state", async () => {
    showNav(
      [first, summary({ sessionId: "busy", title: "Busy", turnState: "running" })],
      [node({ nodeDid: "did:key:other", label: "Other" })],
    );
    await user().hover(rowLink("Busy"));
    await pass(600);
    await waitFor(() => expect(card()).toBeVisible());
    expect(facts()).toEqual([
      "AgentOps",
      `Node${deployment.label}`,
      /* its spinner is drawn as a character */
      expect.stringMatching(/^State.?Working$/),
      "Started3h · last active 1h",
    ]);
  });

  it("moves to the next row's card without the full wait", async () => {
    showNav([first, second]);
    const u = user();
    await u.hover(rowLink(LONG));
    await pass(600);
    await waitFor(() => expect(card()).toHaveTextContent(LONG));
    await u.hover(rowLink("Second"));
    await pass(150);
    /* well short of the wait, and the first card has gone */
    expect(screen.getAllByTestId("session-hover-card")).toHaveLength(1);
    expect(card()).toHaveTextContent("Second");
  });

  it("opens for the keyboard's focus after the same wait", async () => {
    showNav([first]);
    const link = rowLink(LONG);
    const u = user();
    while (document.activeElement !== link) await u.tab();
    await pass(400);
    expect(card()).toBeNull();
    await pass(200);
    await waitFor(() => expect(card()).toBeVisible());
    expect(link).toHaveFocus();
  });

  it("closes for the row's menu, and stays closed while it is open", async () => {
    showNav([first, second]);
    const u = user();
    const link = rowLink(LONG);
    await u.hover(link);
    await pass(600);
    await waitFor(() => expect(card()).toBeVisible());
    await u.pointer({ keys: "[MouseRight]", target: link });
    await screen.findByRole("menu");
    await waitFor(() => expect(card()).toBeNull());
    /* the pointer still rests on the row */
    fireEvent.mouseLeave(link);
    fireEvent.pointerEnter(link, { pointerType: "mouse" });
    fireEvent.mouseEnter(link);
    await pass(1000);
    expect(card()).toBeNull();
    expect(screen.getByRole("menu")).toBeVisible();
  });

  it("does not open over a row whose actions menu is open", async () => {
    showNav([first, second]);
    const u = userEvent.setup({
      advanceTimers: vi.advanceTimersByTime,
      pointerEventsCheck: 0,
    });
    await u.click(screen.getByRole("button", { name: "Second actions" }));
    await screen.findByRole("menu");
    const link = rowLink("Second");
    fireEvent.pointerEnter(link, { pointerType: "mouse" });
    fireEvent.mouseEnter(link);
    await pass(1000);
    expect(card()).toBeNull();
  });

  it("does not open over the session its row was clicked to open", async () => {
    showNav([first]);
    const u = user();
    const link = rowLink(LONG);
    link.addEventListener("click", (event) => event.preventDefault());
    await u.click(link);
    await pass(1000);
    expect(card()).toBeNull();
    await u.unhover(link);
    await u.hover(link);
    await pass(600);
    await waitFor(() => expect(card()).toBeVisible());
  });

  it("is not there while the row is renamed", async () => {
    showNav([first]);
    const u = userEvent.setup({
      advanceTimers: vi.advanceTimersByTime,
      pointerEventsCheck: 0,
    });
    await u.click(screen.getByRole("button", { name: `${LONG} actions` }));
    await u.click(await screen.findByRole("menuitem", { name: "Rename" }));
    const field = screen.getByRole("textbox", { name: `Rename ${LONG}` });
    await u.hover(field);
    await pass(1000);
    expect(card()).toBeNull();
  });

  it("is absent where nothing hovers", async () => {
    noHover();
    showNav([first, second]);
    const link = rowLink(LONG);
    expect(link).not.toHaveAttribute("data-slot", "hover-card-trigger");
    await user().hover(link);
    fireEvent.focus(link);
    await pass(1000);
    expect(card()).toBeNull();
  });

  it("draws inside the rail's hover panel, so the pointer on it keeps the panel", async () => {
    const app = testApp({ deployments: [node({ sessions: [first, second] })] });
    const view = renderRouted(app, { name: "sessions" }, (route) => (
      <TooltipProvider>
        <RailFlyout route={route} mode="hover" settings={null}>
          <nav>rail</nav>
        </RailFlyout>
      </TooltipProvider>
    ));
    const flyout = view.container.firstElementChild as HTMLElement;
    const panel = flyout.querySelector("[data-ground=raised]")!;
    fireEvent.pointerEnter(flyout, { pointerType: "mouse" });
    await pass(100);
    expect(panel).toHaveAttribute("aria-hidden", "false");
    await user().hover(rowLink(LONG));
    await pass(600);
    await waitFor(() => expect(card()).toBeVisible());
    expect(flyout).toContainElement(card());
    fireEvent.pointerMove(card()!, { pointerType: "mouse" });
    await pass(500);
    expect(panel).toHaveAttribute("aria-hidden", "false");
  });

  it("cancels a pending card when the hover rail closes on Escape during the delay", async () => {
    const app = testApp({ deployments: [node({ sessions: [first, second] })] });
    const view = renderRouted(app, { name: "sessions" }, (route) => (
      <TooltipProvider>
        <RailFlyout route={route} mode="hover" settings={null}>
          <nav>rail</nav>
        </RailFlyout>
      </TooltipProvider>
    ));
    const flyout = view.container.firstElementChild as HTMLElement;
    const panel = flyout.querySelector("[data-ground=raised]")!;
    fireEvent.pointerEnter(flyout, { pointerType: "mouse" });
    await pass(100);
    expect(panel).toHaveAttribute("aria-hidden", "false");

    const link = rowLink(LONG);
    await user().hover(link);
    await pass(200);
    expect(card()).toBeNull();

    fireEvent.keyDown(link, { key: "Escape" });
    expect(panel).toHaveAttribute("aria-hidden", "true");
    await pass(500);
    expect(card()).toBeNull();

    /* reopening before the old delay would have fired does not resurrect it */
    fireEvent.pointerEnter(flyout, { pointerType: "mouse" });
    await pass(100);
    expect(panel).toHaveAttribute("aria-hidden", "false");
    const nextLink = rowLink(LONG);
    await user().hover(nextLink);
    await pass(200);
    fireEvent.keyDown(nextLink, { key: "Escape" });
    expect(panel).toHaveAttribute("aria-hidden", "true");
    fireEvent.pointerEnter(flyout, { pointerType: "mouse" });
    await pass(100);
    expect(panel).toHaveAttribute("aria-hidden", "false");
    await pass(400);
    expect(card()).toBeNull();
  });

  it("resets group-open state when the row with an open card unmounts", async () => {
    const app = showNav([first, second]);
    const u = user();
    await u.hover(rowLink(LONG));
    await pass(600);
    await waitFor(() => expect(card()).toBeVisible());

    act(() => publish(app, [node({ sessions: [second] })]));
    expect(card()).toBeNull();

    await u.hover(rowLink("Second"));
    await pass(200);
    expect(card()).toBeNull();
    await pass(400);
    await waitFor(() => expect(card()).toBeVisible());
  });

  it("clears Waiting on your answer once this client has answered the question", async () => {
    const question = {
      itemId: "ask-1",
      targetNodeDid: NODE,
      sessionId: first.sessionId,
      kind: "ask",
      action: "start_request",
      status: "open",
      summary: "Choose an approach",
      createdAt: "2026-10-26T11:30:00Z",
      payload: JSON.stringify({
        version: 1,
        prompt: "Choose an approach",
        options: [
          { id: "small", label: "Small change" },
          { id: "broad", label: "Broader change" },
        ],
        allow_free_text: true,
      }),
    };
    const app = testApp({
      deployments: [node({ sessions: [first], mailboxItems: [question] })],
    });
    renderIn(
      app,
      <TooltipProvider>
        <NavPanel route={{ name: "sessions" }} settings={null} syncRow={false} />
      </TooltipProvider>,
    );
    const u = user();
    const link = rowLink(LONG);
    await u.hover(link);
    await pass(600);
    await waitFor(() => expect(card()).toBeVisible());
    expect(facts()).toContain("StateWaiting on your answer");

    act(() => {
      app.stores.chat.setState({
        chatDrafts: [
          {
            clientDid: "test-client",
            nodeDid: NODE,
            requestId: "req-1",
            sessionId: first.sessionId,
            selectedSessionId: first.sessionId,
            queued: false,
            mailbox: {
              nodeDid: NODE,
              itemId: question.itemId,
              summary: question.summary,
            },
            requestJson: "{}",
          },
        ],
      });
    });
    expect(facts()).toContain("StateFinished");
    expect(facts()).not.toContain("StateWaiting on your answer");
  });
});

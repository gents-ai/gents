import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  within,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

const app = vi.hoisted(() => ({ api: {} as Record<string, unknown> }));
vi.mock("@/app/AppContext", () => ({ useApp: () => app }));
const openAt = vi.hoisted(() => vi.fn());
const written = vi.hoisted(() => vi.fn());
vi.mock("@source-inc/gents-desktop-ui", async (original) => ({
  ...(await original<object>()),
  formatMessageTime: (at: string) => (written(at), `at ${at}`),
}));
vi.mock("@/app/messagePlaces", () => ({ openAt }));

import type { OutlineMessage } from "../src/ui/lib/sessionOutline";
import { SessionTimeline } from "../src/ui/screens/session/SessionTimeline";
import { useSessionOutline } from "../src/ui/screens/session/useSessionOutline";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  openAt.mockClear();
  written.mockClear();
  app.api = {};
});

const messages = (count: number): OutlineMessage[] =>
  Array.from({ length: count }, (_, i) => ({
    sequence: i * 10,
    text: `Message ${i}`,
    sentAt: `time ${i}`,
  }));

function draw(count: number, reading: () => number | null = () => Infinity) {
  const scroller = document.createElement("div");
  render(
    <SessionTimeline
      sessionId="s"
      nodeDid="did:node"
      messages={messages(count)}
      scroller={scroller}
      reading={reading}
    />,
  );
  return scroller;
}
const ticks = () =>
  within(
    within(screen.getByRole("navigation", { name: "Your messages" })).getAllByRole(
      "list",
    )[0]!,
  ).getAllByRole("button");

describe("the session timeline", () => {
  it("stays away until there are three messages", () => {
    draw(2);
    expect(screen.queryByRole("navigation")).toBeNull();
    cleanup();
    draw(3);
    expect(ticks()).toHaveLength(3);
  });

  it("marks the message being read, soon after a scroll", () => {
    vi.useFakeTimers();
    let at = Infinity;
    const scroller = draw(5, () => at);
    expect(ticks()[4]).toHaveAttribute("aria-current", "location");
    at = 25;
    fireEvent.scroll(scroller);
    act(() => void vi.runAllTimers());
    expect(ticks()[2]).toHaveAttribute("aria-current", "location");
    expect(ticks()[4]).not.toHaveAttribute("aria-current");
  });

  it("keeps the mark while the view is on its way", () => {
    vi.useFakeTimers();
    let at: number | null = 25;
    const scroller = draw(5, () => at);
    at = null;
    fireEvent.scroll(scroller);
    act(() => void vi.runAllTimers());
    expect(ticks()[2]).toHaveAttribute("aria-current", "location");
  });

  it("is one stop for Tab, and the arrows move along it", () => {
    draw(5);
    const stops = () => ticks().filter((tick) => tick.tabIndex === 0);
    expect(stops()).toEqual([ticks()[4]]);
    act(() => ticks()[4]!.focus());
    fireEvent.keyDown(ticks()[4]!, { key: "ArrowUp" });
    expect(ticks()[3]).toHaveFocus();
    expect(stops()).toEqual([ticks()[3]]);
    expect(screen.getByTestId("session-timeline-preview")).toHaveTextContent(
      "Message 3",
    );
    fireEvent.keyDown(ticks()[3]!, { key: "Home" });
    fireEvent.keyDown(ticks()[0]!, { key: "ArrowUp" });
    expect(ticks()[0]).toHaveFocus();
    act(() => ticks()[0]!.blur());
    expect(screen.queryByTestId("session-timeline-preview")).toBeNull();
  });

  it("writes out only the time of the message shown, and describes its tick with it", () => {
    draw(60);
    expect(written).not.toHaveBeenCalled();
    act(() => ticks()[7]!.focus());
    expect(ticks()[7]).toHaveAccessibleDescription("at time 7");
    expect(ticks()[8]).not.toHaveAccessibleDescription();
    expect(new Set(written.mock.calls.flat())).toEqual(new Set(["time 7"]));
  });

  it("opens the message a tick stands for", () => {
    draw(5);
    fireEvent.click(screen.getByRole("button", { name: "Message 1" }));
    expect(openAt).toHaveBeenCalledWith({
      sessionId: "s",
      nodeDid: "did:node",
      sequence: 10,
    });
  });

  it("has a tick for each message up to sixty, then one for a few in a row", () => {
    draw(60);
    expect(ticks()).toHaveLength(60);
    cleanup();
    draw(300);
    expect(ticks()).toHaveLength(60);
    expect(ticks()[1]).toHaveAccessibleName("Messages 6 to 10");
    expect(ticks()[59]).toHaveAttribute("aria-current", "location");
  });

  it("lists the messages a tick stands for, and opens the one pressed", () => {
    draw(300);
    fireEvent.pointerEnter(ticks()[1]!);
    const card = screen.getByTestId("session-timeline-preview");
    const rows = within(card).getAllByRole("button");
    expect(rows.map((row) => row.textContent)).toEqual(
      [5, 6, 7, 8, 9].map((n) => `Message ${n}`),
    );
    fireEvent.click(rows[2]!);
    expect(openAt).toHaveBeenCalledWith(expect.objectContaining({ sequence: 70 }));
    expect(screen.queryByTestId("session-timeline-preview")).toBeNull();
  });

  it("keeps a card while the pointer crosses other ticks on its way there", () => {
    vi.useFakeTimers();
    draw(300);
    const card = () => screen.getByTestId("session-timeline-preview");
    fireEvent.pointerEnter(ticks()[1]!, { clientX: 8 });
    fireEvent.pointerMove(ticks()[1]!, { clientX: 8 });
    fireEvent.pointerEnter(ticks()[2]!, { clientX: 16 });
    fireEvent.pointerEnter(card());
    act(() => void vi.runAllTimers());
    expect(card()).toHaveTextContent("Message 5");
    /* one it stops on is meant, and so is one straight below */
    fireEvent.pointerEnter(ticks()[2]!, { clientX: 16 });
    act(() => void vi.runAllTimers());
    expect(card()).toHaveTextContent("Message 10");
    fireEvent.pointerMove(ticks()[2]!, { clientX: 16 });
    fireEvent.pointerEnter(ticks()[3]!, { clientX: 16 });
    expect(card()).toHaveTextContent("Message 15");
  });

  it("moves by one message with the arrows, from one card to the next", () => {
    draw(300, () => 50);
    act(() => ticks()[1]!.focus());
    fireEvent.keyDown(document.activeElement!, { key: "ArrowUp" });
    expect(document.activeElement).toHaveTextContent("Message 4");
    fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
    fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
    expect(document.activeElement).toHaveTextContent("Message 6");
    fireEvent.keyDown(document.activeElement!, { key: "End" });
    expect(document.activeElement).toHaveTextContent("Message 299");
  });

  it("closes a card with Escape, back on its tick", () => {
    draw(300);
    act(() => ticks()[59]!.focus());
    fireEvent.keyDown(document.activeElement!, { key: "ArrowUp" });
    expect(document.activeElement).toHaveTextContent("Message 298");
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    expect(screen.queryByTestId("session-timeline-preview")).toBeNull();
    expect(ticks()[59]).toHaveFocus();
  });

  it("shows a last message left on its own as a tick of one", () => {
    draw(61);
    expect(ticks()).toHaveLength(31);
    expect(ticks()[30]).toHaveAccessibleName("Message 60");
    act(() => ticks()[30]!.focus());
    fireEvent.keyDown(ticks()[30]!, { key: "ArrowUp" });
    expect(document.activeElement).toHaveTextContent("Message 59");
    fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
    expect(ticks()[30]).toHaveFocus();
  });
});

describe("the messages it is drawn from", () => {
  type Hook = ReturnType<typeof useSessionOutline>;
  let latest: Hook;
  function Probe({
    session = "s",
    wanted = true,
  }: {
    session?: string;
    wanted?: boolean;
  }) {
    latest = useSessionOutline("did:node", session, wanted);
    return null;
  }
  const numbers = () => latest[0].map(({ sequence }) => sequence);

  it("uses the rows read when the node can't list them", () => {
    render(<Probe />);
    act(() => latest[1]("s", messages(3)));
    expect(numbers()).toEqual([0, 10, 20]);
  });

  it("keeps the rows read when the list fails", async () => {
    app.api = { fetchSessionOutline: vi.fn().mockRejectedValue(new Error("no")) };
    render(<Probe />);
    act(() => latest[1]("s", messages(3)));
    await act(async () => {});
    expect(numbers()).toEqual([0, 10, 20]);
  });

  it("joins the node's list with the rows read, and drops another session's", async () => {
    app.api = {
      fetchSessionOutline: vi.fn(async ({ sessionId }: { sessionId: string }) => ({
        sessionId,
        nodeDid: "did:node",
        unreadable: null,
        messages: [
          { sequence: 1, text: "Old", selectedSkillIds: ["check"], timestamp: null },
        ],
      })),
    };
    const view = render(<Probe />);
    act(() => latest[1]("s", messages(3).slice(1)));
    await act(async () => {});
    expect(numbers()).toEqual([1, 10, 20]);
    expect(latest[0][0]!.text).toBe("/check Old");
    view.rerender(<Probe session="other" />);
    expect(numbers()).toEqual([]);
    act(() => latest[1]("s", messages(3)));
    await act(async () => {});
    expect(numbers()).toEqual([1]);
  });

  it("asks for nothing where the ticks have no room", () => {
    app.api = { fetchSessionOutline: vi.fn() };
    render(<Probe wanted={false} />);
    expect(app.api.fetchSessionOutline).not.toHaveBeenCalled();
  });
});

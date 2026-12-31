import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const readSentMessages = vi.hoisted(() => vi.fn());
vi.mock("@/ui/app/AppContext", () => ({
  useApp: () => ({ actions: { readSentMessages } }),
}));
const openAt = vi.hoisted(() => vi.fn());
const written = vi.hoisted(() => vi.fn());
vi.mock("@/ui/lib/times", async (original) => ({
  ...(await original<object>()),
  messageTime: (at: string) => (written(at), `at ${at}`),
}));
vi.mock("@/ui/app/messagePlaces", () => ({ openAt }));

import type { OutlineMessage } from "@/ui/lib/sessionOutline";
import { setTimeFormat } from "@/ui/lib/times";
import { SessionTimeline } from "@/ui/screens/session/SessionTimeline";
import { useReplies, type LoadRows } from "@/ui/screens/session/useReplies";
import { useSessionOutline } from "@/ui/screens/session/useSessionOutline";

beforeEach(() => void readSentMessages.mockResolvedValue(null));
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  openAt.mockClear();
  written.mockClear();
  readSentMessages.mockReset();
});

const messages = (count: number): OutlineMessage[] =>
  Array.from({ length: count }, (_, i) => ({
    sequence: i * 10,
    text: `Message ${i}`,
    sentAt: `time ${i}`,
  }));

const HEIGHT = 300;
type Rows = { kind: string; sequence: number; content: string }[];
const said = (sequence: number, content: string) => ({
  kind: "assistantMessage",
  sequence,
  content,
});
/* each message's turn ends with one reply, five numbers after it */
const replies = (count: number): Rows =>
  messages(count).map(({ sequence }, i) => said(sequence + 5, `**Reply** ${i}`));
const reads = (rows: Rows) =>
  vi.fn(async (window: { kind: string; sequence?: number }, limit = 40) => ({
    unreadable: null,
    rows: rows
      .filter(({ sequence }) => window.kind === "tip" || sequence < window.sequence!)
      .slice(-limit),
  }));

function draw(
  count: number,
  {
    reading = () => Infinity,
    load = vi.fn(async () => null),
  }: { reading?: () => number | null; load?: (...args: never[]) => unknown } = {},
) {
  const scroller = document.createElement("div");
  render(
    <SessionTimeline
      sessionId="s"
      nodeDid="did:node"
      messages={messages(count)}
      scroller={scroller}
      reading={reading}
      loadRows={load as never}
    />,
  );
  const strip = screen.queryByRole("slider", { name: "Your messages" });
  if (strip)
    strip.getBoundingClientRect = () =>
      ({ top: 0, height: HEIGHT, left: 0, width: 28 }) as DOMRect;
  return scroller;
}
const strip = () => screen.getByRole("slider", { name: "Your messages" });
const card = () => screen.queryByTestId("session-timeline-preview");
const dashes = () => [...strip().children];
const current = () => dashes().findIndex((dash) => dash.hasAttribute("data-current"));
const key = (name: string) => fireEvent.keyDown(strip(), { key: name });
/* `down` is how far along the strip, from 0 to 1 */
const point = (down: number, init = {}) =>
  fireEvent.pointerMove(strip(), { clientY: down * HEIGHT, ...init });
const leave = (pointerType = "mouse") =>
  fireEvent.pointerLeave(strip(), { pointerType });
const rest = () => act(async () => void (await vi.advanceTimersByTimeAsync(100)));

describe("the session timeline", () => {
  beforeEach(() => void vi.useFakeTimers());

  it("stays away until there are three messages", () => {
    draw(2);
    expect(screen.queryByRole("slider")).toBeNull();
    cleanup();
    draw(3);
    expect(dashes()).toHaveLength(3);
  });

  it("marks the message being read, soon after a scroll", () => {
    let at: number | null = Infinity;
    const scroller = draw(5, { reading: () => at });
    expect(current()).toBe(4);
    at = 25;
    fireEvent.scroll(scroller);
    act(() => void vi.runAllTimers());
    expect(current()).toBe(2);
    expect(strip()).toHaveAttribute("aria-valuetext", "Message 2");
    /* and keeps the mark while the view is on its way */
    at = null;
    fireEvent.scroll(scroller);
    act(() => void vi.runAllTimers());
    expect(current()).toBe(2);
  });

  it("has a dash for each message up to thirty, and reaches every one past that", async () => {
    draw(30);
    expect(dashes()).toHaveLength(30);
    cleanup();
    draw(300);
    expect(dashes()).toHaveLength(30);
    expect(current()).toBe(29);
    point(0);
    await rest();
    for (const [down, message] of [
      [0, 0],
      [0.5, 150],
      [0.5034, 151],
      [0.999, 299],
    ] as const) {
      point(down);
      expect(card()).toHaveTextContent(`Message ${message}`);
    }
  });

  it("shows the message pointed at with its reply's words, once the pointer stays", async () => {
    draw(5, { load: reads(replies(5)) });
    point(0.5);
    expect(card()).toBeNull();
    await rest();
    expect(card()).toHaveTextContent("Message 2Reply 2at time 2");
    leave();
    expect(card()).toBeNull();
  });

  it("opens nothing for a pointer crossing it, or selecting text past it", async () => {
    draw(5);
    point(0.5);
    leave();
    await rest();
    expect(card()).toBeNull();
    point(0.5, { buttons: 1 });
    await rest();
    expect(card()).toBeNull();
    /* a press that began on it is meant */
    fireEvent.pointerDown(strip());
    point(0.5, { buttons: 1 });
    await rest();
    expect(card()).toBeInTheDocument();
  });

  it("goes to the message shown, though a click's own place is rounded", async () => {
    draw(300);
    point(0.5034);
    await rest();
    expect(card()).toHaveTextContent("Message 151");
    fireEvent.pointerDown(strip(), { clientY: 0.5034 * HEIGHT, buttons: 1 });
    fireEvent.click(strip(), { clientY: 150 });
    expect(openAt).toHaveBeenCalledWith({
      sessionId: "s",
      nodeDid: "did:node",
      sequence: 1510,
    });
  });

  it("goes to where a press ends that left the strip and came back", () => {
    draw(5);
    fireEvent.pointerDown(strip(), { clientY: 0, buttons: 1 });
    leave();
    point(0.7, { buttons: 1 });
    fireEvent.pointerUp(strip(), { clientY: 0.7 * HEIGHT });
    fireEvent.click(strip());
    expect(openAt).toHaveBeenCalledWith(expect.objectContaining({ sequence: 30 }));
  });

  it("shows the same message again to a pen that left and came back", async () => {
    draw(5);
    for (let visit = 0; visit < 2; visit++) {
      fireEvent.pointerEnter(strip(), { pointerType: "pen" });
      point(0.5, { pointerType: "pen" });
      await rest();
      expect(card()).toHaveTextContent("Message 2");
      leave("pen");
      expect(card()).toBeNull();
    }
  });

  it("stays closed after Escape while the pointer is on the same message", async () => {
    draw(5);
    point(0.5);
    await rest();
    fireEvent.keyDown(strip(), { key: "Escape" });
    point(0.51);
    await rest();
    expect(card()).toBeNull();
    point(0.9);
    await rest();
    expect(card()).toHaveTextContent("Message 4");
  });

  it("goes to the message tapped, and to the one reached with the arrows when no pointer is there", () => {
    draw(5);
    const at = { clientY: 0.3 * HEIGHT, pointerType: "touch" };
    fireEvent.pointerDown(strip(), { ...at, buttons: 1 });
    fireEvent.pointerUp(strip(), at);
    fireEvent.pointerLeave(strip(), at);
    fireEvent.click(strip());
    expect(openAt).toHaveBeenLastCalledWith(expect.objectContaining({ sequence: 10 }));
    key("End");
    key("ArrowUp");
    fireEvent.click(strip());
    expect(openAt).toHaveBeenLastCalledWith(expect.objectContaining({ sequence: 30 }));
  });

  it("moves by one message with the arrows, goes with Enter, and closes with Escape", async () => {
    draw(300, { reading: () => 50, load: reads(replies(300)) });
    key("ArrowUp");
    expect(strip()).toHaveAttribute("aria-valuetext", "Message 4");
    key("ArrowDown");
    key("ArrowDown");
    await rest();
    expect(strip()).toHaveAttribute("aria-valuetext", "Message 6");
    expect(strip()).toHaveAccessibleDescription("Reply 6 at time 6");
    key("Enter");
    expect(openAt).toHaveBeenCalledWith(expect.objectContaining({ sequence: 60 }));
    key("End");
    key("ArrowDown");
    expect(strip()).toHaveAttribute("aria-valuetext", "Message 299");
    expect(strip()).toHaveAttribute("aria-valuenow", "1");
    key("PageUp");
    expect(strip()).toHaveAttribute("aria-valuetext", "Message 289");
    key("Home");
    key("ArrowUp");
    expect(strip()).toHaveAttribute("aria-valuetext", "Message 0");
    expect(strip()).toHaveAttribute("aria-valuenow", "300");
    key("Escape");
    expect(card()).toBeNull();
  });

  it("writes out only the time of the message shown", async () => {
    draw(60);
    expect(written).not.toHaveBeenCalled();
    key("Home");
    expect(new Set(written.mock.calls.flat())).toEqual(new Set(["time 0"]));
  });

  it("writes the time again once it is written another way", () => {
    draw(60);
    key("Home");
    written.mockClear();
    act(() => setTimeFormat("24"));
    expect(written).toHaveBeenCalledWith("time 0");
    act(() => setTimeFormat("system"));
  });

  it("reads one page for messages close together, and none twice", async () => {
    const load = reads(replies(300));
    draw(300, { load });
    for (const down of [0.5, 0.497, 0.494, 0.5]) {
      point(down);
      await rest();
    }
    expect(card()).toHaveTextContent("Message 150Reply 150");
    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith({ kind: "before", sequence: 1510 }, 40);
  });

  it("reads for where the pointer is, not for all it passed", async () => {
    const load = reads(replies(300));
    draw(300, { load });
    for (let step = 1; step < 10; step += 1) point(step / 10);
    await rest();
    expect(load.mock.calls.map(([window]) => window.sequence)).toEqual([310, 2710]);
    expect(card()).toHaveTextContent("Message 270Reply 270");
  });

  it("asks for the last turn's reply each time, as it may still be going", async () => {
    const rows = [said(45, "Working on it")];
    const load = reads(rows);
    draw(5, { load });
    point(0.99);
    await rest();
    expect(load).toHaveBeenCalledWith({ kind: "tip" }, 40);
    expect(card()).toHaveTextContent("Working on it");
    /* but not again for every move over it */
    for (const down of [0.98, 0.97, 0.99]) point(down);
    await rest();
    expect(load).toHaveBeenCalledTimes(1);
    rows.push(said(47, "Done"));
    leave();
    point(0.99);
    await rest();
    expect(card()).toHaveTextContent("Message 4Done");
  });

  it("reads a turn again once a message is found inside it", async () => {
    const all = messages(5);
    const load = reads(replies(5)) as unknown as LoadRows;
    const hook = renderHook(({ list }) => useReplies(list, load), {
      initialProps: { list: all.filter(({ sequence }) => sequence !== 20) },
    });
    /* with message 2 unknown, its reply passes for the one before's */
    await act(() => hook.result.current[1](10));
    expect(hook.result.current[0].get(10)).toBe("**Reply** 2");
    hook.rerender({ list: all });
    await act(() => hook.result.current[1](10));
    expect(hook.result.current[0].get(10)).toBe("**Reply** 1");
    await act(() => hook.result.current[1](10));
    expect(load).toHaveBeenCalledTimes(2);
  });

  it("gives a reply to the turn it is in, though its message came mid-read", async () => {
    let arrive: (view: unknown) => void = () => {};
    const load = vi.fn(() => new Promise((done) => (arrive = done)));
    const hook = renderHook(({ list }) => useReplies(list, load as never), {
      initialProps: { list: messages(3) },
    });
    let asked: Promise<void>;
    act(() => void (asked = hook.result.current[1](20)));
    hook.rerender({ list: messages(4) });
    await act(async () => {
      arrive({ rows: [said(25, "Two"), said(35, "Three")] });
      await asked;
    });
    expect([...hook.result.current[0]]).toEqual([
      [20, "Two"],
      [30, "Three"],
    ]);
  });

  it("goes without a reply it can't read, and asks again next time", async () => {
    const load = vi.fn().mockRejectedValueOnce(new Error("no"));
    load.mockImplementation(reads(replies(5)));
    draw(5, { load });
    point(0.1);
    await rest();
    expect(card()).toHaveTextContent("Message 0at time 0");
    leave();
    point(0.1);
    await rest();
    expect(card()).toHaveTextContent("Message 0Reply 0");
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

  it("uses the rows read when the node can't list them", async () => {
    render(<Probe />);
    act(() => latest[1]("s", messages(3)));
    await act(async () => {});
    expect(numbers()).toEqual([0, 10, 20]);
  });

  it("keeps the rows read when the list fails", async () => {
    readSentMessages.mockRejectedValue(new Error("no"));
    render(<Probe />);
    act(() => latest[1]("s", messages(3)));
    await act(async () => {});
    expect(numbers()).toEqual([0, 10, 20]);
  });

  it("joins the node's list with the rows read, and drops another session's", async () => {
    readSentMessages.mockResolvedValue([
      { sequence: 1, text: "Old", selectedSkillIds: ["check"], timestamp: null },
    ]);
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
    render(<Probe wanted={false} />);
    expect(readSentMessages).not.toHaveBeenCalled();
  });
});

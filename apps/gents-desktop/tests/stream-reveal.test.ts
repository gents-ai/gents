import type { RenderedTimelineItem } from "@source-inc/gents-desktop-client";
import { describe, expect, it } from "vitest";
import {
  arrivedReplies,
  noSeenReplies,
  SETTLE_MS,
  settledRows,
  keepKnownInputs,
  keepLiveReplies,
  closeOpenFence,
  drawKey,
  drawKeys,
  holdLive,
  initialReveal,
  noDrawKeys,
  revealedLength,
  revealedText,
  sentTurnKey,
  lingerSentTurn,
  withSentTurns,
  type LocalTurn,
  stepReveal,
} from "@/ui/screens/stream-reveal";
import {
  assistantMessage,
  liveAssistant,
  pendingUserTurn,
  userMessage,
} from "./timeline-fixture";

const FRAME = 16;

function play(arrivals: [number, number][], until: number) {
  let state = initialReveal();
  let target = 0;
  let next = 0;
  const frames: { t: number; shown: number; target: number }[] = [];
  for (let t = 0; t <= until; t += FRAME) {
    while (next < arrivals.length && arrivals[next]![0] <= t)
      target = arrivals[next++]![1];
    state = stepReveal(state, target, FRAME);
    frames.push({ t, shown: state.shown, target });
  }
  return frames;
}

const bursts: [number, number][] = [
  [0, 40],
  [900, 260],
  [2_200, 300],
  [3_100, 620],
  [4_500, 700],
  [5_400, 1_050],
];

describe("revealing a batched stream", () => {
  const frames = play(bursts, 8_000);

  it("never goes backwards", () => {
    for (let i = 1; i < frames.length; i++)
      expect(frames[i]!.shown).toBeGreaterThanOrEqual(frames[i - 1]!.shown);
  });

  it("smooths large batches but finishes each delivery within a few frames", () => {
    for (const [arrival, length] of bursts) {
      const first = frames.find((f) => f.t >= arrival)!;
      expect(first.shown).toBeLessThan(length);
      expect(frames.find((f) => f.t >= arrival + 100)!.shown).toBe(length);
    }
  });

  it("shows a small delta in one frame even after a long provider pause", () => {
    const frames = play(
      [
        [0, 12],
        [3_200, 28],
      ],
      3_200,
    );
    expect(frames[0]!.shown).toBe(12);
    expect(frames.at(-1)!.shown).toBe(28);
  });

  it("bounds a reply already buffered when the row mounts", () => {
    let state = initialReveal(0, 900);
    for (let frame = 0; frame < 7; frame++) state = stepReveal(state, 900, FRAME);
    expect(state.shown).toBe(900);
  });
});

describe("revealing a stream that arrives word by word", () => {
  const arrivals: [number, number][] = Array.from({ length: 80 }, (_, i) => [
    i * 45,
    (i + 1) * 6,
  ]);
  const frames = play(arrivals, 5_000);

  it("keeps up closely", () => {
    for (const f of frames) expect(f.target - f.shown).toBeLessThanOrEqual(24);
  });
});

describe("edges of the reveal", () => {
  it("shows replaced text rather than animating backwards", () => {
    let s = stepReveal(initialReveal(100, 100), 100, FRAME);
    s = stepReveal(s, 30, FRAME);
    expect(s.shown).toBe(30);
  });

  it("shows most of a huge burst at once rather than typing for seconds", () => {
    const s = stepReveal(initialReveal(), 5_000, FRAME);
    expect(5_000 - s.shown).toBeLessThanOrEqual(1_200);
  });

  it("starts from what the live tail already showed", () => {
    const s = initialReveal(120, 400);
    expect(s.shown).toBe(120);
  });
});

describe("what is drawn", () => {
  it("ends on a word while more is coming", () => {
    expect(revealedText("make it **bold** now", 11)).toBe("make it");
    expect(revealedText("make it", 7)).toBe("make it");
  });

  it("does not split a surrogate pair", () => {
    const text = "ab😀";
    expect(revealedText(text, 3)).not.toMatch(/[\ud800-\udbff]$/);
  });

  it("closes a code block that has opened but not closed", () => {
    expect(closeOpenFence("see:\n```ts\nconst a = 1")).toBe(
      "see:\n```ts\nconst a = 1\n```",
    );
    expect(closeOpenFence("```ts\nx\n```")).toBe("```ts\nx\n```");
  });
});

/* a reply's deliveries through the reveal: the drawn length of each frame,
   chosen by `length` from the text, the reveal's shown count and the floor
   (the length drawn in the frame before) */
function drawnThrough(
  deliveries: [number, string][],
  until: number,
  length: (text: string, shown: number, floor: number) => number,
): number[] {
  let state = initialReveal();
  let text = "";
  let next = 0;
  let drawn = 0;
  const lengths: number[] = [];
  for (let t = 0; t <= until; t += FRAME) {
    while (next < deliveries.length && deliveries[next]![0] <= t)
      text = deliveries[next++]![1];
    state = stepReveal(state, text.length, FRAME);
    drawn = length(text, state.shown, drawn);
    lengths.push(drawn);
  }
  return lengths;
}

const PIECED_REPLY =
  "First paragraph here.\n\nTheory of it goes on, see https://example.com/a/long/path/to/the/page and then more.\n\nNext paragraph";
const PIECED_DELIVERIES: [number, string][] = [
  26,
  30,
  41,
  60,
  75,
  PIECED_REPLY.length,
].map((n, i) => [i * 700, PIECED_REPLY.slice(0, n)]);

describe("the drawn length never goes back while the text grows", () => {
  it("keeps a half-typed word that the next delivery continues (frame 325)", () => {
    const prefix = "First paragraph here.\n\nThe";
    const later = `${prefix}ory of it goes on and on`;
    /* today's rule, unchanged: the cut falls back to the newline before "The" */
    expect(revealedText(later, prefix.length).length).toBe(22);
    expect(revealedLength(later, prefix.length, prefix.length)).toBe(prefix.length);
  });

  it("holds through a reply that arrives in pieces, ending on the whole reply", () => {
    const lengths = drawnThrough(PIECED_DELIVERIES, 5_000, revealedLength);
    for (let i = 1; i < lengths.length; i++)
      expect(lengths[i]).toBeGreaterThanOrEqual(lengths[i - 1]!);
    expect(lengths.at(-1)).toBe(PIECED_REPLY.length);
  });

  it("control: the same pieces through bare revealedText do take text back", () => {
    const bare = drawnThrough(
      PIECED_DELIVERIES,
      5_000,
      (text, shown) => revealedText(text, shown).length,
    );
    expect(bare.some((n, i) => i > 0 && n < bare[i - 1]!)).toBe(true);
  });

  it("is today's length when there is no floor", () => {
    for (const [text, shown] of [
      ["make it **bold** now", 11],
      ["make it", 7],
      ["ab\u{1F600}", 3],
      ["see:\n```ts\nconst a = 1", 9],
      ["a b c", 4],
      ["", 0],
    ] as const)
      expect(revealedLength(text, shown)).toBe(revealedText(text, shown).length);
  });

  it("is capped at the length of the text (a shorter reply shows its new text)", () => {
    expect(revealedLength("abc", 1, 10)).toBe(3);
    expect(revealedLength("abc", 3, 3)).toBe(3);
  });

  it("steps past a surrogate pair that the floor would split", () => {
    const text = "ab\u{1F600}cd";
    expect(text.charCodeAt(2)).toBeGreaterThanOrEqual(0xd800);
    expect(text.charCodeAt(2)).toBeLessThanOrEqual(0xdbff);
    expect(revealedLength(text, 0, 3)).toBe(4);
  });

  it("does not go past the end when the text ends in a surrogate pair", () => {
    const text = "ab\u{1F600}";
    expect(revealedLength(text, 3, 4)).toBe(4);
    expect(revealedLength(text, 4, 4)).toBe(4);
  });

  it("keeps a long word with no space once it is drawn", () => {
    const before = `see ${"x".repeat(20)}`;
    const after = `${before}${"y".repeat(10)}`;
    expect(revealedText(after, before.length).length).toBe(3);
    expect(revealedLength(after, before.length, before.length)).toBe(before.length);
  });

  it("starts a stored reply at its stored length on mount (path D)", () => {
    const text = "Saved reply, part of the reply goes on";
    expect(revealedText(text, 23).length).toBe(20);
    expect(revealedLength(text, 23, 23)).toBeGreaterThanOrEqual(23);
  });
});

const live = (content: string | null): RenderedTimelineItem =>
  liveAssistant({
    kind: "liveAssistant",
    itemKey: "live-r1",
    content,
    reasoning: null,
  });
const liveWith = (
  content: string | null,
  reasoning: string | null,
): RenderedTimelineItem =>
  liveAssistant({ kind: "liveAssistant", itemKey: "live-r1", content, reasoning });
const message = (content: string): RenderedTimelineItem =>
  assistantMessage({
    kind: "assistantMessage",
    itemKey: "a-r1",
    sequence: 2,
    content,
    reasoning: null,
    timestamp: null,
  });
const person: RenderedTimelineItem = userMessage({
  kind: "userMessage",
  itemKey: "u1",
  sequence: 1,
  content: "Explain the export route.",
  timestamp: null,
});

describe("holding the live text through the gap", () => {
  it("records the live text while it streams", () => {
    const out = holdLive([person, live("The export route")], null);
    expect(out.held?.content).toBe("The export route");
  });

  it("puts it back under the same key when the tail is dropped first", () => {
    const held = holdLive([person, live("The export route")], null).held;
    const out = holdLive([person], held);
    expect(out.items.at(-1)).toMatchObject(
      liveAssistant({
        kind: "liveAssistant",
        itemKey: "live-r1",
        content: "The export route",
      }),
    );
  });

  it("refills a tail whose text was cleared, keeping its key", () => {
    const held = holdLive([person, live("The export route")], null).held;
    const out = holdLive([person, live(null)], held);
    expect(out.items).toHaveLength(2);
    expect(out.items[1]).toMatchObject({
      itemKey: "live-r1",
      content: "The export route",
    });
  });

  it("is never shown in another session", () => {
    const held = holdLive([person, live("The export route")], null, "session-a").held;
    const out = holdLive([person], held, "session-b");
    expect(out.held).toBeNull();
    expect(out.items).toHaveLength(1);
  });

  it("is not let go by an earlier message that begins the same way", () => {
    const earlier = {
      ...message("The export route was slow yesterday."),
      itemKey: "a-earlier",
    };
    const held = holdLive([earlier, person, live("The export route")], null).held;
    const out = holdLive([earlier, person], held);
    expect(out.held).not.toBeNull();
    expect(out.items.at(-1)).toMatchObject({
      kind: "liveAssistant",
      content: "The export route",
    });
  });

  it("lets go once the message that continues it arrives", () => {
    const held = holdLive([person, live("The export route")], null).held;
    const out = holdLive(
      [person, message("The export route reads from the cache.")],
      held,
    );
    expect(out.held).toBeNull();
    expect(out.replacedBy).toBe("a-r1");
    expect(out.items).toHaveLength(2);
  });
});

describe("holding the reasoning through the gap", () => {
  it("keeps the Thinking text when the live tail is dropped", () => {
    const { held } = holdLive(
      [person, liveWith("The export route", "Weighing the options.")],
      null,
    );
    expect(held?.reasoning).toBe("Weighing the options.");
    const out = holdLive([person], held);
    expect(out.items.at(-1)).toMatchObject({
      kind: "liveAssistant",
      itemKey: "live-r1",
      content: "The export route",
      reasoning: "Weighing the options.",
    });
  });

  it("invents no reasoning when the held text had none", () => {
    const { held } = holdLive([person, liveWith("The export route", null)], null);
    const out = holdLive([person], held);
    expect(out.items.at(-1)).toMatchObject({ reasoning: null });
  });

  it("does not copy the held reasoning onto the saved message", () => {
    const { held } = holdLive(
      [person, liveWith("The export route", "Weighing the options.")],
      null,
    );
    const out = holdLive([person, message("The export route and more")], held);
    expect(out.replacedBy).toBe("a-r1");
    expect(out.items.some((i) => i.kind === "liveAssistant")).toBe(false);
    expect(out.items.find((i) => i.itemKey === "a-r1")).toMatchObject({
      reasoning: null,
    });
  });

  it("keepLiveReplies stand-in keeps only the live text (characterisation)", () => {
    const map = new Map<string, string>();
    keepLiveReplies(
      [
        person,
        {
          ...liveWith("The export route", "Weighing the options."),
          itemKey: "live-assistant-r1",
        },
      ],
      map,
    );
    const loading = assistantMessage({
      kind: "assistantMessage",
      itemKey: "a-r1",
      requestId: "r1",
      sequence: 2,
      content: "",
      reasoning: null,
      timestamp: null,
      reconstruction: { state: "loading" },
    });
    const out = keepLiveReplies([person, loading], map);
    expect(out.at(-1)).toMatchObject({
      content: "The export route",
      reasoning: null,
    });
  });
});

describe("carrying a reply's reasoning into its loading stand-in", () => {
  const liveRow = (requestId: string, content: string, reasoning: string | null) => ({
    ...liveWith(content, reasoning),
    itemKey: `live-assistant-${requestId}`,
  });
  const loadingReply = (reasoning: string | null = null) =>
    assistantMessage({
      kind: "assistantMessage",
      itemKey: "a-r1",
      requestId: "r1",
      sequence: 2,
      content: "",
      reasoning,
      timestamp: null,
      reconstruction: { state: "loading" },
    });
  const readyReply = assistantMessage({
    kind: "assistantMessage",
    itemKey: "a-r1",
    requestId: "r1",
    sequence: 2,
    content: "The export route and more",
    reasoning: null,
    timestamp: null,
    reconstruction: { state: "ready" },
  });

  it("draws a loading reply with the live reasoning when it has none of its own", () => {
    const map = new Map<string, string>();
    const reasonings = new Map<string, string>();
    keepLiveReplies(
      [person, liveRow("r1", "The export route", "Weighing the options.")],
      map,
      undefined,
      undefined,
      reasonings,
    );
    const out = keepLiveReplies(
      [person, loadingReply()],
      map,
      undefined,
      undefined,
      reasonings,
    );
    expect(out.at(-1)).toMatchObject({
      content: "The export route",
      reasoning: "Weighing the options.",
      reconstruction: { state: "ready" },
    });
  });

  it("keeps a loading reply's own reasoning rather than the live one (no inheritance)", () => {
    const map = new Map<string, string>();
    const reasonings = new Map<string, string>();
    keepLiveReplies(
      [person, liveRow("r1", "The export route", "Weighing the options.")],
      map,
      undefined,
      undefined,
      reasonings,
    );
    const out = keepLiveReplies(
      [person, loadingReply("Saved reasoning.")],
      map,
      undefined,
      undefined,
      reasonings,
    );
    expect(out.at(-1)).toMatchObject({
      content: "The export route",
      reasoning: "Saved reasoning.",
    });
  });

  it("gives the stand-in no reasoning when the reasonings map is not passed", () => {
    const map = new Map<string, string>();
    keepLiveReplies(
      [person, liveRow("r1", "The export route", "Weighing the options.")],
      map,
    );
    const out = keepLiveReplies([person, loadingReply()], map);
    expect(out.at(-1)).toMatchObject({ content: "The export route", reasoning: null });
  });

  it("does not draw the Thinking line twice while the live row and its loading reply are both shown", () => {
    const map = new Map<string, string>();
    const reasonings = new Map<string, string>();
    const out = keepLiveReplies(
      [
        person,
        liveRow("r1", "The export route", "Weighing the options."),
        loadingReply(),
      ],
      map,
      undefined,
      undefined,
      reasonings,
    );
    expect(out[1]).toMatchObject({
      kind: "liveAssistant",
      reasoning: "Weighing the options.",
    });
    expect(out[2]).toMatchObject({
      kind: "assistantMessage",
      content: "The export route",
      reasoning: null,
    });
  });

  it("draws a loading reply with the carried reasoning while a live row without reasoning is shown", () => {
    const map = new Map<string, string>();
    const reasonings = new Map<string, string>();
    keepLiveReplies(
      [person, liveRow("r1", "The export route", "Weighing the options.")],
      map,
      undefined,
      undefined,
      reasonings,
    );
    const out = keepLiveReplies(
      [person, liveRow("r1", "The export route and more", null), loadingReply()],
      map,
      undefined,
      undefined,
      reasonings,
    );
    expect(out[1]).toMatchObject({ kind: "liveAssistant", reasoning: null });
    expect(out[2]).toMatchObject({
      kind: "assistantMessage",
      content: "The export route and more",
      reasoning: "Weighing the options.",
    });
  });

  it("shows the carried reasoning exactly once on the stand-in after the live row is gone", () => {
    const map = new Map<string, string>();
    const reasonings = new Map<string, string>();
    keepLiveReplies(
      [person, liveRow("r1", "The export route", "Weighing the options.")],
      map,
      undefined,
      undefined,
      reasonings,
    );
    const out = keepLiveReplies(
      [person, loadingReply()],
      map,
      undefined,
      undefined,
      reasonings,
    );
    expect(out.at(-1)).toMatchObject({
      content: "The export route",
      reasoning: "Weighing the options.",
      reconstruction: { state: "ready" },
    });
    expect(
      out.filter(
        (item) => "reasoning" in item && item.reasoning === "Weighing the options.",
      ),
    ).toHaveLength(1);
  });

  it("forgets the carried reasoning once the saved reply is ready", () => {
    const map = new Map<string, string>();
    const reasonings = new Map<string, string>();
    keepLiveReplies(
      [person, liveRow("r1", "The export route", "Weighing the options.")],
      map,
      undefined,
      undefined,
      reasonings,
    );
    keepLiveReplies([person, readyReply], map, undefined, undefined, reasonings);
    expect(map.has("r1")).toBe(false);
    expect(reasonings.has("r1")).toBe(false);
  });

  it("forgets the reasoning of a reply trimmed from the live map with its text", () => {
    const map = new Map<string, string>();
    const reasonings = new Map<string, string>();
    keepLiveReplies(
      [liveRow("r1", "First", "Thought one."), liveRow("r2", "Second", "Thought two.")],
      map,
      1,
      undefined,
      reasonings,
    );
    expect(reasonings.has("r1")).toBe(false);
    expect(reasonings.get("r2")).toBe("Thought two.");
    const second = assistantMessage({
      kind: "assistantMessage",
      itemKey: "a-r2",
      requestId: "r2",
      sequence: 3,
      content: "",
      reasoning: null,
      timestamp: null,
      reconstruction: { state: "loading" },
    });
    const out = keepLiveReplies([person, second], map, 1, undefined, reasonings);
    expect(out.at(-1)).toMatchObject({ content: "Second", reasoning: "Thought two." });
  });
});

describe("the keys replies are drawn under", () => {
  it("draws the message that replaces a live tail under the tail's key", () => {
    const streaming = drawKeys(
      noDrawKeys("s"),
      [person, live("The export")],
      undefined,
      "s",
    );
    const tailKey = drawKey(streaming, live("The export"));
    const saved = message("The export route reads from the cache.");
    const replaced = drawKeys(streaming, [person, saved], "a-r1", "s");
    expect(drawKey(replaced, saved)).toBe(tailKey);
  });

  it("gives the next turn's tail a key of its own", () => {
    const first = drawKeys(noDrawKeys("s"), [live("One")], undefined, "s");
    const saved = drawKeys(first, [message("One")], "a-r1", "s");
    const next = drawKeys(saved, [message("One"), live("Two")], undefined, "s");
    expect(drawKey(next, live("Two"))).not.toBe(drawKey(next, message("One")));
  });

  it("gives the same keys to a render that runs twice", () => {
    const streaming = drawKeys(noDrawKeys("s"), [live("One")], undefined, "s");
    const once = drawKeys(streaming, [message("One")], "a-r1", "s");
    const twice = drawKeys(once, [message("One")], "a-r1", "s");
    expect(drawKey(twice, message("One"))).toBe(drawKey(once, message("One")));
  });

  it("draws the app's copy and the pending turn under the request they share", () => {
    const local = pendingUserTurn({
      itemKey: "local:r2",
      requestId: "r2",
      content: "again",
    });
    const pending = pendingUserTurn({
      itemKey: "pending-r2",
      requestId: "r2",
      content: "again",
    });
    const keys = noDrawKeys("s");
    expect(drawKey(keys, local)).toBe("turn:r2");
    expect(drawKey(keys, pending)).toBe("turn:r2");
  });

  it("draws a saved message under the request it shares with the app's copy", () => {
    const keys = noDrawKeys("s");
    const local = pendingUserTurn({
      itemKey: "local:r2",
      requestId: "r2",
      content: "again",
    });
    const saved = userMessage({
      kind: "userMessage",
      itemKey: "u2",
      requestId: "r2",
      sequence: 3,
      content: "again",
      timestamp: null,
    });
    expect(drawKey(keys, saved)).toBe("turn:r2");
    expect(drawKey(keys, saved)).toBe(drawKey(keys, local));
  });

  it("draws a row the request authors beside its prompt under the row's own key", () => {
    const context = userMessage({
      kind: "userMessage",
      itemKey: "authored:doc-r2:context",
      requestId: "r2",
      ownsTurn: false,
      sequence: 2,
      content: "<context>\nworkspace instructions\n</context>",
      timestamp: null,
    });
    expect(drawKey(noDrawKeys("s"), context)).toBe("authored:doc-r2:context");
  });

  it("starts again for another session", () => {
    const streaming = drawKeys(noDrawKeys("a"), [live("One")], undefined, "a");
    const saved = drawKeys(streaming, [message("One")], "a-r1", "a");
    const other = drawKeys(saved, [message("One")], undefined, "b");
    expect(drawKey(other, message("One"))).toBe("a-r1");
  });
});

describe("the rows drawn for sent messages", () => {
  const local: LocalTurn = {
    sessionId: "s",
    requestId: "r2",
    content: "again",
    selectedSkillIds: [],
    lifecycleState: "pending",
    createdAt: null,
  };
  const pending = pendingUserTurn({
    itemKey: "pending-r2",
    requestId: "r2",
    content: "again",
  });

  it("draws the app's own copy of a message the moment it is sent", () => {
    const rows = withSentTurns([person], local, "s");
    expect(rows.map((row) => row.itemKey)).toEqual(["u1", "local:r2"]);
  });

  it("puts the copy before the live reply that follows it", () => {
    const rows = withSentTurns([person, live("On it")], local, "s");
    expect(rows.map((row) => row.kind)).toEqual([
      "userMessage",
      "pendingUserTurn",
      "liveAssistant",
    ]);
  });

  /* a message that queued behind a running turn is not drawn as a row: the
     tray shows it until the queue lists it */
  it("keeps the copy after the session takes the request, until its row is drawn", () => {
    expect(lingerSentTurn([person], null, local)).toBe(local);
    expect(lingerSentTurn([person, pending], null, local)).toBeNull();
    expect(lingerSentTurn([person], null, null)).toBeNull();
    const next = { ...local, requestId: "r3" };
    expect(lingerSentTurn([person], next, local)).toBe(next);
  });

  it("leaves a queued send to the tray", () => {
    expect(withSentTurns([person, live("On it")], local, "s", true)).toEqual([
      person,
      live("On it"),
    ]);
  });

  it("shows the bridge's pending turn in place of the copy", () => {
    expect(
      withSentTurns([person, pending], local, "s").map((row) => row.itemKey),
    ).toEqual(["u1", "pending-r2"]);
  });

  it("shows the saved message alone once it names the request it shares", () => {
    const saved = userMessage({
      kind: "userMessage",
      itemKey: "u2",
      requestId: "r2",
      sequence: 3,
      content: "again",
      timestamp: null,
    });
    expect(
      withSentTurns([person, saved], local, "s").map((row) => row.itemKey),
    ).toEqual(["u1", "u2"]);
  });

  it("keeps the pending turn while only the request's context row is saved", () => {
    const context = userMessage({
      kind: "userMessage",
      itemKey: "authored:doc-r2:context",
      requestId: "r2",
      ownsTurn: false,
      sequence: 2,
      content: "<context>\nworkspace instructions\n</context>",
      timestamp: null,
    });
    expect(
      withSentTurns([person, context, pending], local, "s").map((row) => row.itemKey),
    ).toEqual(["u1", "authored:doc-r2:context", "pending-r2"]);
  });

  it("collapses the turn once the request's prompt row is saved", () => {
    const context = userMessage({
      kind: "userMessage",
      itemKey: "authored:doc-r2:context",
      requestId: "r2",
      ownsTurn: false,
      sequence: 2,
      content: "<context>\nworkspace instructions\n</context>",
      timestamp: null,
    });
    const prompt = userMessage({
      kind: "userMessage",
      itemKey: "authored:doc-r2:prompt",
      requestId: "r2",
      sequence: 3,
      content: "again",
      timestamp: null,
    });
    expect(
      withSentTurns([person, context, prompt], local, "s").map((row) => row.itemKey),
    ).toEqual(["u1", "authored:doc-r2:context", "authored:doc-r2:prompt"]);
  });

  it("never shows one session's message in another", () => {
    expect(withSentTurns([person], local, "other")).toEqual([person]);
  });

  it("draws the copy with the attachments it was sent with", () => {
    const notes = { name: "notes.txt", mediaType: "text/plain", digest: "d", size: 5 };
    const [, copy] = withSentTurns([person], { ...local, attachments: [notes] }, "s");
    expect(copy).toMatchObject({ itemKey: "local:r2", attachments: [notes] });
  });

  const kept = (requestId: string, createdAt: string | null) =>
    pendingUserTurn({
      itemKey: `local:${requestId}`,
      requestId,
      content: requestId,
      lifecycleState: "pending",
      createdAt,
    });

  it("draws kept sends after the copy, in the order they were sent, before the live reply", () => {
    const sent = { ...local, createdAt: "2026-11-11T10:00:01Z" };
    const rows = withSentTurns([person, live("On it")], sent, "s", false, [
      kept("r4", "2026-11-11T10:00:03Z"),
      kept("r3", "2026-11-11T10:00:02Z"),
    ]);
    expect(rows.map((row) => row.itemKey)).toEqual([
      "u1",
      "local:r2",
      "local:r3",
      "local:r4",
      expect.any(String),
    ]);
    expect(rows.at(-1)?.kind).toBe("liveAssistant");
  });

  it("draws a kept send once, as the session's row once it has one", () => {
    expect(
      withSentTurns([person, pending], null, "s", false, [kept("r2", null)]).map(
        (row) => row.itemKey,
      ),
    ).toEqual(["u1", "pending-r2"]);
    expect(
      withSentTurns([person], local, "s", false, [kept("r2", null)]).map(
        (row) => row.itemKey,
      ),
    ).toEqual(["u1", "local:r2"]);
  });
});

describe("withSentTurns with folded messages", () => {
  const entry = (itemKey: string, input: string, content: string) =>
    ({
      kind: "userMessage",
      itemKey,
      requestId: "doc-head",
      inputRequestId: input,
      ownsTurn: input === "head",
      sequence: null,
      content,
      timestamp: null,
      reconstruction: { state: "ready" },
    }) as RenderedTimelineItem;

  it("draws each folded entry of a turn and the sent copy once", () => {
    const items = [
      entry("authored:doc-head:prompt", "head", "head text"),
      entry("authored:doc-head:folded:doc-first", "first", "first text"),
      entry("authored:doc-head:folded:doc-second", "second", "second text"),
    ];
    const local = {
      sessionId: "s",
      requestId: "second",
      content: "second text",
      selectedSkillIds: [],
      lifecycleState: "pending" as const,
      createdAt: null,
    };
    expect(withSentTurns(items, local, "s").map((item) => item.itemKey)).toEqual([
      "authored:doc-head:prompt",
      "authored:doc-head:folded:doc-first",
      "authored:doc-head:folded:doc-second",
    ]);
  });
});

describe("the turn the view goes to after a send", () => {
  const sent = { sessionId: "s1", requestId: "r1", queued: false };

  it("is the sent message as soon as it is drawn, with nothing running", () => {
    expect(sentTurnKey([sent], "s1", "r0", [])).toBe("turn:r1");
    expect(sentTurnKey([sent], "s1", "r1", [])).toBe("turn:r1");
  });

  it("is nothing for another session, or with nothing sent", () => {
    expect(sentTurnKey([sent], "s2", "r1", [])).toBeNull();
    expect(sentTurnKey([], "s1", "r1", [])).toBeNull();
  });

  /* a message that waits behind a running turn is not the latest request
     until its turn */
  it("waits for a queued send until the session makes it the latest, or folds it", () => {
    const queued = { ...sent, queued: true };
    expect(sentTurnKey([queued], "s1", "r0", [])).toBeNull();
    expect(sentTurnKey([queued], "s1", "r1", [])).toBe("turn:r1");
    expect(
      sentTurnKey([queued], "s1", "r0", [
        { requestId: "r1", foldedIntoRequestId: "x" },
      ]),
    ).toBe("turn:r1");
  });

  /* queued sends folded into one request begin together: the first of
     them is where their turn starts */
  it("goes to the first of the sends folded into the same turn", () => {
    const a = { sessionId: "s1", requestId: "a", queued: true };
    const b = { sessionId: "s1", requestId: "b", queued: true };
    const c = { sessionId: "s1", requestId: "c", queued: true };
    const folds = [
      { requestId: "a", foldedIntoRequestId: "x" },
      { requestId: "b", foldedIntoRequestId: "x" },
    ];
    expect(sentTurnKey([sent, a, b, c], "s1", "x", folds)).toBe("turn:a");
    expect(
      sentTurnKey([sent, a, b, c], "s1", "y", [
        ...folds,
        { requestId: "c", foldedIntoRequestId: "y" },
      ]),
    ).toBe("turn:c");
    /* a send that started its own turn after them wins */
    expect(sentTurnKey([a, b, sent], "s1", "r1", folds)).toBe("turn:r1");
  });

  /* a transcript drawn again for the session opens where it was left */
  it("is nothing once the view has gone to it, until the next send", () => {
    const taken = { ...sent, taken: true };
    expect(sentTurnKey([taken], "s1", "r1", [])).toBeNull();
    const next = { sessionId: "s1", requestId: "r2", queued: false };
    expect(sentTurnKey([taken, next], "s1", "r2", [])).toBe("turn:r2");
    /* nor an older send while the newest waits behind a running turn */
    expect(sentTurnKey([taken, { ...next, queued: true }], "s1", "r1", [])).toBeNull();
    /* sends folded into one turn are gone to once, at the first of them */
    const a = { sessionId: "s1", requestId: "a", queued: true, taken: true };
    const b = { sessionId: "s1", requestId: "b", queued: true };
    const folds = [
      { requestId: "a", foldedIntoRequestId: "x" },
      { requestId: "b", foldedIntoRequestId: "x" },
    ];
    expect(sentTurnKey([a, b], "s1", "x", folds)).toBeNull();
  });
});

describe("holding back messages still loading", () => {
  const loading = (itemKey: string, requestId: string | null = null) =>
    ({
      kind: "userMessage",
      itemKey,
      inputRequestId: requestId,
      ownsTurn: false,
      reconstruction: { state: "loading", error: null, deniedDependencyDocId: null },
    }) as unknown as RenderedTimelineItem;

  it("draws a loading row only after the grace period", () => {
    const seen = new Map<string, number>();
    const first = settledRows([loading("a")], seen, 0, new Set());
    expect(first.items).toHaveLength(0);
    expect(first.nextAt).toBe(SETTLE_MS);
    expect(settledRows([loading("a")], seen, SETTLE_MS, new Set()).items).toHaveLength(
      1,
    );
  });

  it("never holds back an input sent from this device", () => {
    const shown = settledRows(
      [loading("a", "req-1")],
      new Map(),
      0,
      new Set(["req-1"]),
    );
    expect(shown.items).toHaveLength(1);
  });

  it("keeps an input's text once shown, when a later read lacks its message", () => {
    const known = new Map<string, string>();
    const ready = {
      kind: "userMessage",
      itemKey: "a",
      inputRequestId: "req-1",
      ownsTurn: false,
      content: "Also end with a moral.",
      reconstruction: { state: "ready" },
    } as unknown as RenderedTimelineItem;
    keepKnownInputs([ready], known);
    const [kept] = keepKnownInputs([loading("a", "req-1")], known);
    expect(kept).toMatchObject({
      content: "Also end with a moral.",
      reconstruction: { state: "ready" },
    });
    const [other] = keepKnownInputs([loading("b", "req-2")], known);
    expect(other).toMatchObject({ reconstruction: { state: "loading" } });
  });

  it("keeps a reply's live text until its saved message can be drawn", () => {
    const live = new Map<string, string>();
    const streaming = {
      kind: "liveAssistant",
      itemKey: "live-assistant-req-9",
      content: "The ferry left at dawn.",
      reasoning: null,
    } as unknown as RenderedTimelineItem;
    keepLiveReplies([streaming], live);
    const saved = (state: string, itemKey = "m-2") =>
      ({
        kind: "assistantMessage",
        itemKey,
        requestId: "req-9",
        sequence: 2,
        content: null,
        reasoning: null,
        timestamp: null,
        reconstruction: { state },
      }) as unknown as RenderedTimelineItem;
    /* the live row is gone and the saved reply still loads: its live text shows */
    const [earlier, newest] = keepLiveReplies(
      [saved("loading", "m-1"), saved("loading")],
      live,
    );
    expect(earlier).toMatchObject({ reconstruction: { state: "loading" } });
    expect(newest).toMatchObject({
      content: "The ferry left at dawn.",
      reconstruction: { state: "ready" },
    });
    /* the kept text may lack the reply's end: it is a stand-in, not the message */
    const standIns = new Set<string>();
    keepLiveReplies(
      [saved("loading", "m-1"), saved("loading")],
      live,
      undefined,
      standIns,
    );
    expect([...standIns]).toEqual(["m-2"]);
    /* once the saved reply is ready it is drawn as saved, and forgotten */
    keepLiveReplies([saved("ready")], live);
    expect(live.has("req-9")).toBe(false);
  });

  it("keeps the newest reply's live stand-in when an earlier reply on the same turn is already ready", () => {
    const live = new Map<string, string>();
    const streaming = {
      kind: "liveAssistant",
      itemKey: "live-assistant-req-tool",
      content: "Final answer after tool calls.",
      reasoning: null,
    } as unknown as RenderedTimelineItem;
    keepLiveReplies([streaming], live);
    const earlierReady = {
      kind: "assistantMessage",
      itemKey: "m-1",
      requestId: "req-tool",
      sequence: 1,
      content: "Checking the file first.",
      reasoning: null,
      timestamp: null,
      reconstruction: { state: "ready" },
    } as unknown as RenderedTimelineItem;
    const newestLoading = {
      kind: "assistantMessage",
      itemKey: "m-2",
      requestId: "req-tool",
      sequence: 3,
      content: null,
      reasoning: null,
      timestamp: null,
      reconstruction: { state: "loading" },
    } as unknown as RenderedTimelineItem;
    const standIns = new Set<string>();
    const [first, second] = keepLiveReplies(
      [earlierReady, newestLoading],
      live,
      undefined,
      standIns,
    );
    expect(first).toBe(earlierReady);
    expect(second).toMatchObject({
      itemKey: "m-2",
      content: "Final answer after tool calls.",
      reconstruction: { state: "ready" },
    });
    expect([...standIns]).toEqual(["m-2"]);
    expect(live.has("req-tool")).toBe(true);
  });
});

describe("which saved replies arrived while the transcript was drawn", () => {
  const reply = (itemKey: string, state = "ready") =>
    ({
      kind: "assistantMessage",
      itemKey,
      content: "text",
      reconstruction: { state },
    }) as unknown as RenderedTimelineItem;
  const input = (itemKey: string) =>
    ({ kind: "userMessage", itemKey }) as unknown as RenderedTimelineItem;

  it("is none of the rows a session is first drawn with", () => {
    const first = arrivedReplies([input("u-1"), reply("a-1")], noSeenReplies("s"), "s");
    expect(first.arrived).toEqual([]);
    expect(arrivedReplies([], noSeenReplies("s"), "s").seen.primed).toBe(false);
  });

  it("is a ready reply placed after every row seen so far, once", () => {
    const opened = arrivedReplies(
      [input("u-1"), reply("a-1")],
      noSeenReplies("s"),
      "s",
    );
    const grown = [input("u-1"), reply("a-1"), input("u-2"), reply("a-2")];
    const next = arrivedReplies(grown, opened.seen, "s");
    expect(next.arrived).toEqual(["a-2"]);
    expect(arrivedReplies(grown, next.seen, "s").arrived).toEqual([]);
  });

  it("is not a reply of an older page, nor one still loading", () => {
    const opened = arrivedReplies(
      [input("u-5"), reply("a-5")],
      noSeenReplies("s"),
      "s",
    );
    const older = arrivedReplies(
      [input("u-1"), reply("a-1"), input("u-5"), reply("a-5")],
      opened.seen,
      "s",
    );
    expect(older.arrived).toEqual([]);
    const loading = arrivedReplies(
      [input("u-1"), reply("a-1"), input("u-5"), reply("a-5"), reply("a-6", "loading")],
      older.seen,
      "s",
    );
    expect(loading.arrived).toEqual([]);
  });

  it("is none of the rows a jump to an older page draws", () => {
    const opened = arrivedReplies(
      [input("u-9"), reply("a-9")],
      noSeenReplies("s"),
      "s",
    );
    const jumped = arrivedReplies(
      [input("u-1"), reply("a-1"), input("u-2"), reply("a-2")],
      opened.seen,
      "s",
      false,
    );
    expect(jumped.arrived).toEqual([]);
    /* nor any row of the pages read from there towards the newest page */
    const reached = arrivedReplies(
      [
        input("u-1"),
        reply("a-1"),
        input("u-2"),
        reply("a-2"),
        input("u-9"),
        reply("a-9"),
      ],
      jumped.seen,
      "s",
      true,
    );
    expect(reached.arrived).toEqual([]);
    /* once the newest page is drawn again, a reply that lands after it is new */
    const landed = arrivedReplies(
      [
        input("u-1"),
        reply("a-1"),
        input("u-2"),
        reply("a-2"),
        input("u-9"),
        reply("a-9"),
        input("u-10"),
        reply("a-10"),
      ],
      reached.seen,
      "s",
      true,
    );
    expect(landed.arrived).toEqual(["a-10"]);
  });

  it("starts over for another session", () => {
    const opened = arrivedReplies([reply("a-1")], noSeenReplies("s"), "s");
    expect(
      arrivedReplies([reply("b-1"), reply("b-2")], opened.seen, "t").arrived,
    ).toEqual([]);
  });
});

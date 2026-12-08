/* The jitter harness: the scripted reply, its seeded tokeniser and timing generator.
   Pure functions, so the same seed always gives the same cuts and gaps. */

import {
  BURST_TOKENS,
  CHUNK_ARMS,
  GAP_MS,
  HOLD_MS,
  PAUSE_CHANCE,
  PAUSE_MS,
} from "./thresholds";

/** a chunk arm: the characters per token of the stream (set with JITTER_CHUNK) */
export type ChunkArm = keyof typeof CHUNK_ARMS;
export const CHUNK_ARM_IDS = Object.keys(CHUNK_ARMS) as ChunkArm[];

/** JITTER_CHUNK: one arm name; unset means `base` (the original stream). Anything else is refused, never guessed. */
export function parseChunkArm(raw: string | undefined): ChunkArm {
  if (raw === undefined || raw === "") return "base";
  if ((CHUNK_ARM_IDS as string[]).includes(raw)) return raw as ChunkArm;
  throw new Error(
    `JITTER_CHUNK must be one of ${CHUNK_ARM_IDS.join(", ")}; got "${raw}"`,
  );
}

export const MIXED_SCRIPT_ID = "mixed-v1";
export const PROSE_SCRIPT_ID = "prose-v1";
export const HOLD_SCRIPT_ID = "seeded-hold-v1";

/** mulberry32: a small seeded generator, the same sequence for the same seed */
export function mulberry32(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const between = (rand: () => number, min: number, max: number) =>
  min + Math.floor(rand() * (max - min + 1));

/**
 * The mixed script (the matrix). Sections in a fixed order, each
 * separated by plain prose: setext trap, raw link, table, fence, partial
 * forms, directive (not exercised here: plain prose), long prose baseline.
 */
export function mixedScript(): string {
  const longLink =
    "https://example.com/a/very/long/path/that/keeps/going/through/many/segments/of/the/reply/and/wraps/while/still/raw";
  return [
    "Here is the plan for the change, written in plain prose before anything else happens in this reply so the reader has context to hold.",
    "The first point is a setext trap, the kind of line a model writes when it starts a list under a sentence:",
    "Things to check before merging",
    "- item one: confirm the list renders as a list",
    "- item two: confirm nothing above it moved",
    "Next, a raw link that is long enough to wrap while it is still plain text, see [the design notes](" +
      longLink +
      ") for the background on the approach.",
    "Then a small table, with a header row, a delimiter row and two data rows:",
    "| Name | Result |",
    "|---|---|",
    "| first case | passes |",
    "| second case | passes after a retry |",
    "A code fence follows, opened with its language and closed at the end:",
    "```ts",
    "const streamed = true;",
    "export function reveal(text: string) {",
    "  return text.slice(0, 120);",
    "}",
    "```",
    "Some partial forms, each on its own line so the parser sees them half-built:",
    "#",
    "1.",
    "> a quoted line that is still being written",
    "and an unclosed **bold span that runs on into the next sentence of prose.",
    "A directive-shaped line is not exercised by this harness, so it is written as plain prose here: ::note{kind=info} is only text.",
    "Finally, a long plain paragraph as a calm baseline. It has no markup of any kind, only sentences of ordinary words that wrap across the column and keep going for several hundred characters so the reveal has something steady to type out before the reply ends and the transcript settles.",
  ].join("\n\n");
}

/** The prose-only control (6.1b): the same kind of length and cadence, no markup. */
export function proseScript(): string {
  return [
    "This reply is ordinary prose from start to finish, with no lists, links, tables, fences, headings or directives anywhere in it.",
    "Each paragraph is a few sentences of plain words that wrap across the reading column the way a calm answer does when the model simply explains something in order.",
    "The second paragraph keeps the same plainness: nothing special to parse, only sentences that end with full stops and commas where a writer would put them.",
    "A third paragraph adds more of the same length so the total reply is close to the mixed script in size, and the cadence of bursts and pauses is unchanged.",
    "The last paragraph finishes the thought in plain words and stops, which is all this control needs in order to show whether streaming alone moves the view.",
  ].join("\n\n");
}

export type Send = {
  /** the text appended to the live tail by one `streamText` call */
  text: string;
  /** wait after this send, in ms, before the next one */
  waitMs: number;
  /** a token from the seeded cutter, or a deliberate half-built cut */
  kind: "token" | "cut";
  /** a held cut: its name, for the marks `cut:<name>` and `drawn:<name>` */
  cut?: string;
  /** a held cut: hold `waitMs` only after the live row's text includes this (visible-word proxy) */
  drawnWhen?: string;
};

/**
 * Cuts `text` into tokens (1 to 12 characters, cut anywhere) and releases them
 * in bursts (1 to 8 tokens). Within a burst tokens go 2 ms apart; between bursts
 * the gap is mostly 20-80 ms, with a 300-800 ms pause one time in five.
 */
export function plan(text: string, seed: number, chunk: ChunkArm = "base"): Send[] {
  const rand = mulberry32(seed);
  const sizes = CHUNK_ARMS[chunk];
  const sends: Send[] = [];
  let at = 0;
  while (at < text.length) {
    const burst = between(rand, BURST_TOKENS.min, BURST_TOKENS.max);
    for (let k = 0; k < burst && at < text.length; k += 1) {
      const size = between(rand, sizes.min, sizes.max);
      const token = text.slice(at, at + size);
      at += token.length;
      const last = k === burst - 1 || at >= text.length;
      const pause = rand() < PAUSE_CHANCE;
      const waitMs = !last
        ? 2
        : pause
          ? between(rand, PAUSE_MS.min, PAUSE_MS.max)
          : between(rand, GAP_MS.min, GAP_MS.max);
      sends.push({ text: token, waitMs, kind: "token" });
    }
  }
  return sends;
}

/**
 * The seeded-hold script (self-check 2): the same shapes, but each cut that
 * matters is held for HOLD_MS so the half-built state is read by the app and
 * drawn. Prose, then a text line and `\n-` (held), then ` item one`; a raw
 * link held before its `)`; a table header held before its delimiter row.
 */
export function holdPlan(): Send[] {
  /* a cut is held HOLD_MS only once `drawnWhen` (a visible word of the held state)
     is in the live row; the reveal types the last one or two characters within
     about 40 ms, so the hold still covers them */
  const cut = (text: string, name: string, drawnWhen: string): Send => ({
    text,
    waitMs: HOLD_MS,
    kind: "cut",
    cut: name,
    drawnWhen,
  });
  const say = (text: string): Send => ({ text, waitMs: 40, kind: "token" });
  const link = "[notes](https://example.com/a/very/long/path/for/the/hold/check";
  return [
    say("Prose first, so the transcript has a settled row above the cut states.\n\n"),
    say("A text line that a list will sit under\n"),
    cut("-", "setext", "under"),
    say(" item one\n"),
    say("\nA raw link follows, held before its closing parenthesis: "),
    cut(link, "link", "notes"),
    say(")\n\n"),
    say("And a table, held after its header row and before the delimiter row:\n\n"),
    cut("| Name | Result |\n", "table", "Result"),
    say("|---|---|\n| held | yes |\n"),
    say("\nThat is the end of the seeded hold script.\n"),
  ];
}

/** the scripted text's total length, for the in-page `targetLen` cross-check */
export function totalChars(sends: Send[]): number {
  return sends.reduce((sum, send) => sum + send.text.length, 0);
}

export function scriptFor(id: string): {
  text: string;
  sends: (seed: number, chunk?: ChunkArm) => Send[];
} {
  if (id === PROSE_SCRIPT_ID) {
    const text = proseScript();
    return { text, sends: (seed, chunk) => plan(text, seed, chunk) };
  }
  if (id === HOLD_SCRIPT_ID) {
    return {
      text: holdPlan()
        .map((s) => s.text)
        .join(""),
      sends: () => holdPlan(),
    };
  }
  const text = mixedScript();
  return { text, sends: (seed, chunk) => plan(text, seed, chunk) };
}

import { describe, expect, it } from "vitest";
import {
  analyseRestHold,
  restLandings,
  type DrawnRow,
  type Frame,
  type RunEvent,
} from "./analyze";

/* The rest-hold gate (analyseRestHold): the Thinking line is shown before the end-of-reply
   swap and held on the reply row for REST_HOLD_MS after it, with no reply-row shrink and no
   upward owner write. Canned frames, no browser. */

function frame(t: number, over: Partial<Frame> = {}): Frame {
  return {
    i: Math.round(t / 16),
    t,
    dt: 16,
    liveH: 100,
    replyH: 100,
    liveTop: 0,
    liveInView: true,
    liveLen: 10,
    targetLen: 10,
    top: 0,
    height: 1000,
    clientHeight: 500,
    following: true,
    landing: false,
    hidden: 0,
    rows: [],
    rowCount: 0,
    dupHeads: 0,
    heldKey: null,
    heldY: null,
    mutLive: 0,
    mutOther: 0,
    streamed: 0,
    ...over,
  };
}

const END = 1000;
const mark: RunEvent = { type: "mark", i: 62, t: END, name: "endReply" };

/* frames before, during and after the swap: the line shown before and held after */
function run(overrides: { held?: boolean | null; before?: boolean | null } = {}) {
  const before = overrides.before === undefined ? true : overrides.before;
  const held = overrides.held === undefined ? true : overrides.held;
  const frames: Frame[] = [];
  for (let t = 0; t < END; t += 16) frames.push(frame(t, { replyThinking: before }));
  for (let t = END; t <= END + 2600; t += 16)
    frames.push(frame(t, { replyThinking: held }));
  return frames;
}

const write = (
  t: number,
  from: number,
  to: number,
  caller: "reconcile" | "browser" = "reconcile",
): RunEvent => ({
  type: "write",
  i: Math.round(t / 16),
  t,
  from,
  to,
  caller,
  stack: "",
});

describe("the rest-hold gate", () => {
  it("passes when the line is shown before and held, with no shrink and no upward write", () => {
    const out = analyseRestHold(run(), [mark]);
    expect(out).toMatchObject({
      endReplyT: END,
      thinkingBefore: true,
      thinkingHeld: true,
      liveShrinksAfter: 0,
      upwardWrites: 0,
      pass: true,
      reasons: [],
    });
  });

  it("fails when the Thinking line vanishes after the swap (the app before the fix)", () => {
    const out = analyseRestHold(run({ held: false }), [mark]);
    expect(out.thinkingHeld).toBe(false);
    expect(out.pass).toBe(false);
    expect(out.reasons.join(" ")).toMatch(/thinkingHeld is false/);
  });

  it("never passes a run whose fields were not recorded (run-2 logs)", () => {
    const frames = run({ before: null, held: null }).map((f) => {
      const { replyThinking: _drop, ...rest } = f;
      return rest as Frame;
    });
    const out = analyseRestHold(frames, [mark]);
    expect(out.thinkingBefore).toBeNull();
    expect(out.thinkingHeld).toBeNull();
    expect(out.pass).toBe(false);
  });

  it("treats a null thinkingHeld as no pass, even with no shrink", () => {
    const out = analyseRestHold(run({ held: null }), [mark]);
    expect(out.thinkingHeld).toBeNull();
    expect(out.pass).toBe(false);
  });

  /* the line is measured on the reply row whatever its type (live, saved or stand-in). After the
     swap the live row is gone (liveH null) and the saved or stand-in row is drawn. */
  const swapped = (frames: Frame[]) =>
    frames.map((f) => (f.t >= END ? { ...f, liveH: null } : f));

  it("reply row (i): the line on the live row and missing on the saved row after the swap is false", () => {
    const out = analyseRestHold(swapped(run({ held: false })), [mark]);
    expect(out.thinkingHeld).toBe(false);
    expect(out.pass).toBe(false);
  });

  it("reply row (ii): the line on the live row and on the saved row after the swap is true", () => {
    const out = analyseRestHold(swapped(run({ held: true })), [mark]);
    expect(out.thinkingHeld).toBe(true);
    expect(out.pass).toBe(true);
  });

  it("reply row (iii): no reply row after the swap is null, not true", () => {
    const out = analyseRestHold(swapped(run({ held: null })), [mark]);
    expect(out.thinkingHeld).toBeNull();
    expect(out.pass).toBe(false);
  });

  it("reply row (iii-b): the reply row is lost 150 ms after the swap, so the result is null, not true", () => {
    const frames = run({ held: true }).map((f) =>
      f.t >= END + 150 ? { ...f, liveH: null, replyH: null, replyThinking: null } : f,
    );
    const out = analyseRestHold(frames, [mark]);
    expect(out.thinkingHeld).toBeNull();
    expect(out.pass).toBe(false);
  });

  it("is invalid when the line was never shown before endReply", () => {
    const out = analyseRestHold(run({ before: false }), [mark]);
    expect(out.thinkingBefore).toBe(false);
    expect(out.pass).toBe(false);
    expect(out.reasons.join(" ")).toMatch(/invalid/);
  });

  it("is invalid with no endReply mark", () => {
    const out = analyseRestHold(run(), []);
    expect(out.endReplyT).toBeNull();
    expect(out.pass).toBe(false);
  });

  it("counts a live-row shrink of 2 px or more after endReply", () => {
    const frames = run();
    const k = frames.findIndex((f) => f.t >= END + 300);
    for (let j = k; j < frames.length; j += 1) {
      frames[j] = { ...frames[j], replyH: 64 };
    }
    const out = analyseRestHold(frames, [mark]);
    expect(out.liveShrinksAfter).toBe(1);
    expect(out.pass).toBe(false);
  });

  /* the shrink count reads the reply row, the same identity as replyThinking */
  it("reply-row shrinks: a shrink on the saved row after the swap counts (live row gone)", () => {
    const frames = swapped(run()).map((f) =>
      f.t >= END + 300 ? { ...f, replyH: 64 } : f,
    );
    const out = analyseRestHold(frames, [mark]);
    expect(out.liveShrinksAfter).toBe(1);
    expect(out.pass).toBe(false);
    expect(out.reasons.join(" ")).toMatch(/reply-row shrink/);
  });

  it("reply-row shrinks: no shrink on the reply row after the swap gives 0", () => {
    const out = analyseRestHold(swapped(run()), [mark]);
    expect(out.liveShrinksAfter).toBe(0);
  });

  it("reply-row shrinks: a frame with no reply row between two rows contributes nothing (no pair across the gap)", () => {
    const frames = run().map((f) => {
      if (f.t === END + 96) return { ...f, replyH: 100 };
      if (f.t === END + 112) return { ...f, replyH: null };
      if (f.t >= END + 128) return { ...f, replyH: 64 };
      return f;
    });
    const out = analyseRestHold(frames, [mark]);
    expect(out.liveShrinksAfter).toBe(0);
    expect(out.reasons.join(" ")).not.toMatch(/shrink/);
  });

  it("reply-row shrinks: a run that ends with no reply row gives null, not 0, and does not pass", () => {
    const frames = swapped(run()).map((f) =>
      f.t >= END + 300 ? { ...f, replyH: null } : f,
    );
    const out = analyseRestHold(frames, [mark]);
    expect(out.liveShrinksAfter).toBeNull();
    expect(out.pass).toBe(false);
    expect(out.reasons.join(" ")).toMatch(/liveShrinksAfter is null/);
  });

  it("does not count a shrink before endReply", () => {
    const frames = run();
    const k = frames.findIndex((f) => f.t >= 500);
    for (let j = k; j < frames.length; j += 1) {
      if (frames[j].t >= END) break;
      frames[j] = { ...frames[j], replyH: 64 };
    }
    expect(analyseRestHold(frames, [mark]).liveShrinksAfter).toBe(0);
  });

  it("counts an upward owner write of 2 px or more in the hold window", () => {
    const out = analyseRestHold(run(), [mark, write(END + 7, 7131, 7095)]);
    expect(out.upwardWrites).toBe(1);
    expect(out.pass).toBe(false);
  });

  it("allows a downward write (growth) in the hold window", () => {
    const out = analyseRestHold(run(), [mark, write(END + 7, 7095, 7131)]);
    expect(out.upwardWrites).toBe(0);
    expect(out.pass).toBe(true);
  });

  it("ignores a browser write and an upward write after the hold window", () => {
    const out = analyseRestHold(run(), [
      mark,
      write(END + 7, 7131, 7095, "browser"),
      write(END + 2600, 7131, 7095),
    ]);
    expect(out.upwardWrites).toBe(0);
    expect(out.pass).toBe(true);
  });

  it("ignores an upward write of 1 px (below N_PX)", () => {
    const out = analyseRestHold(run(), [mark, write(END + 7, 7131, 7130)]);
    expect(out.upwardWrites).toBe(0);
  });

  it("reads a held frame with no live row as no evidence (null, not a pass)", () => {
    /* no reply row after the swap: the probe records null for the line there */
    const frames = run().map((f) =>
      f.t >= END ? { ...f, liveH: null, replyH: null, replyThinking: null } : f,
    );
    const out = analyseRestHold(frames, [mark]);
    expect(out.thinkingHeld).toBeNull();
    expect(out.pass).toBe(false);
  });
});

/* The rest landing (restLandings): what a landing write (comeToRest or landCarried) that
   takes the hidden margin to 0 does to the drawn rows. Report only. Canned frames, no browser */

const LAND_T = 6159;
const ROWS: DrawnRow[] = [
  ["row-a", 10, 40, 0],
  ["row-held", 50, 30, 0],
];

/** the frame before a landing (margin 71 carried) and the landing frame (margin 0) */
function landing(over: { shift?: number; scrollDelta?: number; hidden?: number } = {}) {
  const shift = over.shift ?? 0;
  const prev = frame(LAND_T - 16, {
    i: 257,
    hidden: 71,
    height: 13729,
    rows: ROWS.map((row): DrawnRow => [...row]),
    heldKey: "row-held",
  });
  const cur = frame(LAND_T, {
    i: 258,
    hidden: over.hidden ?? 0,
    height: 13729 + (over.scrollDelta ?? -71),
    rows: ROWS.map(([k, o, h, ty]): DrawnRow => [k, o + shift, h, ty]),
    heldKey: "row-held",
  });
  return [prev, cur] as const;
}

const landWrite = (
  caller: "comeToRest" | "landCarried" | "reconcile" = "comeToRest",
): RunEvent => ({
  type: "write",
  i: 258,
  t: LAND_T,
  from: 6421,
  to: 6350,
  caller,
  stack: "",
});

/* the write's read-back (back1) and the frames after the landing */
const landWriteBack = (back1: number): RunEvent => ({
  type: "write",
  i: 258,
  t: LAND_T,
  from: 6421,
  to: 6350,
  caller: "comeToRest",
  stack: "",
  back1,
});

/** the landing pair, then n frames after it; the landing rests at 6350 unless `tops` says otherwise */
function landingWithAfter(n: number, tops: (k: number) => number = () => 6350) {
  const [prev, cur] = landing({ shift: 0 });
  const frames: Frame[] = [prev, { ...cur, top: 6350 }];
  for (let k = 1; k <= n; k += 1) {
    frames.push(frame(LAND_T + 16 * k, { i: 258 + k, top: tops(k) }));
  }
  return frames;
}

describe("the rest landing check", () => {
  it("a pure cancel moves no row: 0 px, within one device pixel", () => {
    const [prev, cur] = landing({ shift: 0 });
    const out = restLandings([prev, cur], [landWrite()], { dsf: 2 });
    expect(out).toHaveLength(1);
    expect(out[0]).toMatchObject({
      carriedPx: 71,
      maxRowPx: 0,
      heldPx: 0,
      scrollHeightPx: -71,
      withinOneDevicePx: true,
    });
  });

  it("a dropped write moves every row by about the carry: fails", () => {
    const [prev, cur] = landing({ shift: 71 });
    const out = restLandings([prev, cur], [landWrite()], { dsf: 2 });
    expect(out[0].maxRowPx).toBe(71);
    expect(out[0].heldPx).toBe(71);
    expect(out[0].withinOneDevicePx).toBe(false);
  });

  it("a 0.8 px nudge at DSF 1.25 is one device pixel", () => {
    const [prev, cur] = landing({ shift: 0.8 });
    const out = restLandings([prev, cur], [landWrite()], { dsf: 1.25 });
    expect(out[0].maxRowDevicePx).toBeCloseTo(1, 6);
    expect(out[0].withinOneDevicePx).toBe(true);
  });

  it("a 1.1 px nudge at DSF 1 is more than one device pixel", () => {
    const [prev, cur] = landing({ shift: 1.1 });
    const out = restLandings([prev, cur], [landWrite()], { dsf: 1 });
    expect(out[0].withinOneDevicePx).toBe(false);
  });

  it("a landing caller other than comeToRest or landCarried is not a landing", () => {
    const [prev, cur] = landing({ shift: 71 });
    expect(restLandings([prev, cur], [landWrite("reconcile")])).toHaveLength(0);
  });

  it("a frame whose margin does not go to 0 is not a landing", () => {
    const [prev, cur] = landing({ hidden: 40 });
    expect(restLandings([prev, cur], [landWrite()])).toHaveLength(0);
  });

  it("the held row's change is null when it is not drawn in both frames", () => {
    const [prev, cur] = landing({ shift: 0 });
    const gone = { ...cur, rows: cur.rows.filter(([k]) => k !== "row-held") };
    expect(restLandings([prev, gone], [landWrite()])[0].heldPx).toBeNull();
  });

  it("read-back and motion: reads the write's read-back and flags a write that did not take (back1 vs to, 1 px)", () => {
    const [prev, cur] = landing({ shift: 0 });
    const took = restLandings([prev, cur], [landWriteBack(6350)]);
    expect(took[0]).toMatchObject({ to: 6350, back1: 6350, notTook: false });
    const missed = restLandings([prev, cur], [landWriteBack(6421)]);
    expect(missed[0]).toMatchObject({ back1: 6421, notTook: true });
  });

  it("read-back and motion: reports a null read-back when the write event carries none", () => {
    const [prev, cur] = landing({ shift: 0 });
    expect(restLandings([prev, cur], [landWrite()])[0]).toMatchObject({
      back1: null,
      notTook: null,
    });
  });

  it("read-back and motion: zero motion over the 30 frames after the landing reads 0", () => {
    const out = restLandings(landingWithAfter(30), [landWriteBack(6350)]);
    expect(out[0].motion30Px).toBe(0);
  });

  it("read-back and motion: the largest move over the 30 frames after the landing is reported", () => {
    const frames = landingWithAfter(30, (k) => (k === 10 ? 6352 : 6350));
    expect(restLandings(frames, [landWriteBack(6350)])[0].motion30Px).toBe(2);
  });

  it("read-back and motion: motion is null when fewer than 30 frames follow the landing", () => {
    const out = restLandings(landingWithAfter(29), [landWriteBack(6350)]);
    expect(out[0].motion30Px).toBeNull();
  });
});

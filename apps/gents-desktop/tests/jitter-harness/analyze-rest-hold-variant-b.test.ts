import { describe, expect, it } from "vitest";
import { analyseRestHold, type Frame, type RunEvent } from "./analyze";

/* The rest-hold gate on the variant-b pattern, canned frames, no browser. Variant b is one of
   the end-of-reply variants (a to e) the jitter matrix runs: the saved reply is drawn as its
   own row rather than taking over the live row.

   The b pattern as recorded in a real run: the saved row is drawn under its own key
   (large-reply) beside the live row (reply-1). The live row is removed about 3.1 s after the
   endReply mark, so the latched key names nothing; the probe then switches to the saved row
   of the same reply by its text (probe.ts; reply-identity.ts). The frames here are the probe's
   output after that rule: replyKey and replyThinking/replyH on the identified row, or null when
   it identifies none.

   The hold window is 2.5 s (REST_HOLD_MS), so the real switch at +3.1 s falls OUTSIDE it. The
   thinkingHeld cases therefore put the switch inside the window, so the held result is
   decided on the saved row, and one case uses the real timeline to show the whole-run
   reading (liveShrinksAfter) no longer ends in null. */

const END = 1000;
const mark: RunEvent = { type: "mark", i: 62, t: END, name: "endReply" };

function frame(t: number, over: Partial<Frame> = {}): Frame {
  return {
    i: Math.round(t / 16),
    t,
    dt: 16,
    liveH: null,
    liveTop: null,
    liveInView: false,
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

/**
 * The b run's frames from the start to `endAt` (ms). Before `switchAt` the live row (reply-1)
 * is the reply row. From `switchAt` on, the saved row (large-reply) is the reply row with the
 * line `after` (true held, false lost), or no reply row at all when `after` is null.
 */
function bFrames(after: boolean | null, switchAt: number, endAt: number): Frame[] {
  const frames: Frame[] = [];
  for (let t = 0; t <= endAt; t += 16) {
    if (t < switchAt) {
      frames.push(frame(t, { replyKey: "reply-1", replyThinking: true, replyH: 100 }));
    } else if (after === null) {
      frames.push(frame(t, { replyKey: null, replyThinking: null, replyH: null }));
    } else {
      frames.push(
        frame(t, { replyKey: "large-reply", replyThinking: after, replyH: 100 }),
      );
    }
  }
  return frames;
}

describe("variant b: the line is read on the saved row after the switch", () => {
  /* the switch inside the hold window (+1.2 s), so the held result is decided after it */
  const SWITCH_IN_WINDOW = END + 1200;
  const ENDS_IN_WINDOW = END + 2600;

  it("held after the switch: thinkingHeld is true and the gate passes", () => {
    const out = analyseRestHold(bFrames(true, SWITCH_IN_WINDOW, ENDS_IN_WINDOW), [
      mark,
    ]);
    expect(out.thinkingBefore).toBe(true);
    expect(out.thinkingHeld).toBe(true);
    expect(out.liveShrinksAfter).toBe(0);
    expect(out.pass).toBe(true);
  });

  it("lost after the switch: thinkingHeld is false and the gate fails", () => {
    const out = analyseRestHold(bFrames(false, SWITCH_IN_WINDOW, ENDS_IN_WINDOW), [
      mark,
    ]);
    expect(out.thinkingBefore).toBe(true);
    expect(out.thinkingHeld).toBe(false);
    expect(out.pass).toBe(false);
    expect(out.reasons.join(" ")).toMatch(/thinkingHeld is false/);
  });

  it("no reply row after the switch: thinkingHeld is null, never true, and the gate does not pass", () => {
    const out = analyseRestHold(bFrames(null, SWITCH_IN_WINDOW, ENDS_IN_WINDOW), [
      mark,
    ]);
    expect(out.thinkingHeld).toBeNull();
    expect(out.pass).toBe(false);
  });

  it("real timeline (switch at +3.1 s, the run ends after it): the saved row is identified at the end, so liveShrinksAfter is a count, not null", () => {
    /* before the probe switched, the run ended with no identified row and liveShrinksAfter was null (seen in a real variant-b run) */
    const out = analyseRestHold(bFrames(true, END + 3104, END + 3600), [mark]);
    expect(out.liveShrinksAfter).toBe(0);
    expect(out.liveShrinksAfter).not.toBeNull();
  });

  it("real timeline with no row at the end: liveShrinksAfter stays null (the run ends with no reply row)", () => {
    const out = analyseRestHold(bFrames(null, END + 3104, END + 3600), [mark]);
    expect(out.liveShrinksAfter).toBeNull();
    expect(out.pass).toBe(false);
  });
});

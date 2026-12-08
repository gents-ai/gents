/* Self-check SC11: the reveal is off with reduced motion on, so the live row shows what
   was sent, no more and no later than a frame. Canned frames, Node-style, no
   browser. Each check has a must-fire case and a must-not-fire partner.

   Judged frames: in the window, after the first send (targetLen > 0), with a live row.
   The verdict applies only with reduced motion on and an exact script (plain prose). */

import { describe, expect, it } from "vitest";

import { sc11Check, type Frame } from "./analyze";

const range = { windowStartT: 0, windowEndT: 100_000 };

/** a frame with a live row of `chars` characters (null for no live row) and `sent` characters sent so far */
const f = (k: number, chars: number | null, sent: number): Frame => ({
  i: k,
  t: k * 16,
  dt: 16,
  liveH: null,
  liveTop: null,
  liveInView: false,
  liveLen: chars,
  liveChars: chars,
  targetLen: sent,
  top: 100,
  height: 1000,
  clientHeight: 400,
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
  maxTop: 500,
});

describe("SC11: with reduced motion on the row shows what was sent, no more and no later than a frame", () => {
  it("must fire (pass): a row that shows exactly what was sent, frame by frame, passes", () => {
    /* frame 0 has nothing sent, so only frames 1 to 3 are judged */
    const frames = [f(0, 0, 0), f(1, 10, 10), f(2, 25, 25), f(3, 40, 40)];
    const res = sc11Check(frames, true, range, true);
    expect(res).toMatchObject({ judged: 3, ahead: 0, maxTrailRun: 0, pass: true });
  });

  it("must fire (fail, ahead): a row showing more characters than were sent fails", () => {
    const frames = [f(0, 0, 0), f(1, 12, 10), f(2, 25, 25)];
    const res = sc11Check(frames, true, range, true);
    expect(res.ahead).toBe(1);
    expect(res.pass).toBe(false);
  });

  it("must fire (fail, typing): a row that types 1 character a frame behind a 40-character delivery fails", () => {
    /* the reveal shape: sends jump by 40 a frame, the row only grows by 1 a frame */
    const frames = [f(0, 0, 0), f(1, 1, 40), f(2, 2, 80), f(3, 3, 120), f(4, 4, 160)];
    const res = sc11Check(frames, true, range, true);
    expect(res.maxTrailRun).toBe(3);
    expect(res.pass).toBe(false);
  });

  it("must not fire: a single frame of batching trail is tolerated (one-frame React batching)", () => {
    /* sent 0, 10, 20, 30; shown 0, 0, 0, 20: the row trails at frame 2 only */
    const frames = [f(0, 0, 0), f(1, 0, 10), f(2, 0, 20), f(3, 20, 30)];
    const res = sc11Check(frames, true, range, true);
    expect(res.maxTrailRun).toBe(1);
    expect(res.pass).toBe(true);
  });

  it("must not fire: with reduced motion off the same lagging row is judged but gives no verdict (pass null)", () => {
    const frames = [f(0, 0, 0), f(1, 1, 40), f(2, 2, 80), f(3, 3, 120)];
    const res = sc11Check(frames, false, range, true);
    expect(res.judged).toBe(3);
    expect(res.pass).toBeNull();
  });

  it("must not fire: a markup script (exact false) gives no verdict, even on frames that would pass", () => {
    const frames = [f(0, 0, 0), f(1, 10, 10), f(2, 25, 25), f(3, 40, 40)];
    const res = sc11Check(frames, true, range, false);
    expect(res.ahead).toBe(0);
    expect(res.pass).toBeNull();
  });

  it("must fire (pass): with the fixture label subtracted, a row of 12 + reply characters passes", () => {
    /* the run-2 logs: the live row is the 12-character label plus the reply, so the raw length is 12 + sent */
    const frames = [
      f(0, 0, 0),
      f(1, 12 + 10, 10),
      f(2, 12 + 25, 25),
      f(3, 12 + 40, 40),
    ];
    const res = sc11Check(frames, true, range, true, 12);
    expect(res).toMatchObject({ markerChars: 12, ahead: 0, pass: true });
  });

  it("must not fire: without subtracting the label the same rows are ahead and fail", () => {
    const frames = [
      f(0, 0, 0),
      f(1, 12 + 10, 10),
      f(2, 12 + 25, 25),
      f(3, 12 + 40, 40),
    ];
    const res = sc11Check(frames, true, range, true, 0);
    expect(res.ahead).toBe(3);
    expect(res.pass).toBe(false);
  });

  it("must not fire: the label is never subtracted below zero (a row shorter than the label counts as 0)", () => {
    const frames = [f(0, 0, 0), f(1, 5, 10)];
    const res = sc11Check(frames, true, range, true, 12);
    expect(res.ahead).toBe(0);
    expect(res.maxTrailRun).toBe(0);
  });

  it("must not fire: the marker row before the first send is not judged (a fixed label, not reply text)", () => {
    /* the real logs show a 12-character marker before any send: it must not count as ahead */
    const frames = [f(0, 12, 0), f(1, 12, 0), f(2, 12, 0)];
    const res = sc11Check(frames, true, range, true);
    expect(res).toMatchObject({ judged: 0, ahead: 0, pass: null });
  });

  it("must not fire: with no live rows there is nothing to judge, so pass is null, not true", () => {
    const frames = [f(0, null, 10), f(1, null, 10)];
    const res = sc11Check(frames, true, range, true);
    expect(res.judged).toBe(0);
    expect(res.pass).toBeNull();
  });

  it("must not fire: frames outside the run's window are not judged", () => {
    const frames = [f(0, 10, 10), f(1, 10, 10)];
    const res = sc11Check(frames, true, { windowStartT: 1000, windowEndT: 2000 }, true);
    expect(res.judged).toBe(0);
  });

  it("the live row's length is liveChars, or liveLen on older logs without liveChars", () => {
    const old = [1, 2, 3].map((k) => ({ ...f(k, null, 10 * k), liveChars: undefined }));
    const withLen = old.map((frame, k) => ({ ...frame, liveLen: k * 10 }));
    const res = sc11Check(withLen, true, range, true);
    expect(res.judged).toBe(3);
    expect(res.ahead).toBe(0);
  });
});

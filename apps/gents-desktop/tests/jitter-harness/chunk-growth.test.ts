/* The chunk measurement (analyze.ts chunkGrowth): text the live row commits per frame,
   deliveries per frame and characters sent per frame. Canned frames, Node-style, no browser. Each check has a
   must-fire case and a must-not-fire partner. */

import { describe, expect, it } from "vitest";

import { analyseDevicePixels, chunkGrowth, type Frame, type Options } from "./analyze";

const opts = (over: Partial<Options> = {}): Options => ({
  mode: "follow",
  windowStartT: 0,
  windowEndT: 100_000,
  build: "dev",
  rects: true,
  ...over,
});

const hf = (i: number, t: number, over: Partial<Frame> = {}): Frame => ({
  i,
  t,
  dt: 16,
  liveH: null,
  liveTop: null,
  liveInView: false,
  liveLen: null,
  targetLen: 0,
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
  ...over,
});

/** frames whose live row grows by `step` characters and whose sends rise by `sendStep` per frame */
const growing = (n: number, step: number, sendStep = step): Frame[] =>
  Array.from({ length: n }, (_, k) =>
    hf(k, k * 16, {
      liveChars: k * step,
      targetLen: k * sendStep,
      streamed: k,
    }),
  );

describe("chunk growth: characters the live row commits per frame", () => {
  it("must fire: a live row that grows 40 characters a frame gives a median of 40 and every frame growing", () => {
    const res = chunkGrowth(growing(6, 40), opts());
    expect(res.pairs).toBe(5);
    expect(res.charsPerFrame).toMatchObject({ median: 40, max: 40 });
    expect(res.shareGrowing).toBe(1);
  });

  it("must not fire: a live row that never grows gives a median of 0 and no frame growing", () => {
    const res = chunkGrowth(growing(6, 0), opts());
    expect(res.charsPerFrame).toMatchObject({ median: 0, max: 0 });
    expect(res.shareGrowing).toBe(0);
  });

  it("a retraction is negative growth and does not count as a growing frame", () => {
    const frames = [hf(0, 0, { liveChars: 50 }), hf(1, 16, { liveChars: 30 })];
    const res = chunkGrowth(frames, opts());
    expect(res.charsPerFrame).toMatchObject({ median: -20, max: -20 });
    expect(res.shareGrowing).toBe(0);
  });

  it("must fire: on an older log (liveLen only, no liveChars) the same growth is read through liveLen", () => {
    const old = Array.from({ length: 4 }, (_, k) => hf(k, k * 16, { liveLen: k * 12 }));
    const res = chunkGrowth(old, opts());
    expect(res.charsPerFrame).toMatchObject({ median: 12, max: 12 });
    expect(res.shareGrowing).toBe(1);
  });

  it("must not fire: frames with no live row (null) are skipped, not counted as zero growth", () => {
    const none = Array.from({ length: 5 }, (_, k) => hf(k, k * 16));
    const res = chunkGrowth(none, opts());
    expect(res.pairs).toBe(0);
    expect(res.charsPerFrame).toBeNull();
    expect(res.shareGrowing).toBeNull();
    expect(res.deliveriesPerFrame).toBeNull();
  });

  it("must not fire: frames outside the run's window are left out", () => {
    const res = chunkGrowth(
      growing(6, 40),
      opts({ windowStartT: 1000, windowEndT: 2000 }),
    );
    expect(res.pairs).toBe(0);
  });

  it("the window keeps the frames inside it: only pairs whose later frame is inside are counted", () => {
    /* frames at 0, 16, 32, 48, 64, 80: pairs ending at 32, 48 and 64 are inside [32, 64] */
    const res = chunkGrowth(growing(6, 40), opts({ windowStartT: 32, windowEndT: 64 }));
    expect(res.pairs).toBe(3);
  });
});

describe("chunk growth: deliveries and characters sent per frame", () => {
  it("must fire: two deliveries a frame gives a mean of 2 (the change in streamed per frame)", () => {
    /* a live row must be present, or the pair is skipped (see the no-live-row case) */
    const frames = Array.from({ length: 5 }, (_, k) =>
      hf(k, k * 16, { streamed: 2 * k, liveChars: 0 }),
    );
    const res = chunkGrowth(frames, opts());
    expect(res.deliveriesPerFrame).toMatchObject({ mean: 2, max: 2 });
  });

  it("must not fire: no deliveries gives a mean and maximum of 0", () => {
    const frames = Array.from({ length: 5 }, (_, k) =>
      hf(k, k * 16, { streamed: 0, liveChars: 0 }),
    );
    expect(chunkGrowth(frames, opts()).deliveriesPerFrame).toMatchObject({
      mean: 0,
      max: 0,
    });
  });

  it("the sent-per-frame spread follows targetLen (the characters the bridge sent)", () => {
    const frames = [
      hf(0, 0, { targetLen: 0, liveChars: 0 }),
      hf(1, 16, { targetLen: 10, liveChars: 0 }),
      hf(2, 32, { targetLen: 30, liveChars: 0 }),
    ];
    /* two pairs, sent 10 and 20: the nearest-rank median is the lower of the two */
    expect(chunkGrowth(frames, opts()).sentPerFrame).toMatchObject({
      median: 10,
      max: 20,
    });
  });
});

describe("chunk growth: the nearest-rank spread", () => {
  it("the 90th percentile of 1 to 10 is 9 and the median is 5 (nearest rank)", () => {
    const frames = [hf(0, 0, { liveChars: 0 })];
    let total = 0;
    for (let k = 1; k <= 10; k += 1) {
      total += k;
      frames.push(hf(k, k * 16, { liveChars: total }));
    }
    const res = chunkGrowth(frames, opts());
    expect(res.charsPerFrame).toMatchObject({ median: 5, p90: 9, max: 10 });
  });

  it("must not fire: a single pair gives that one value for every quantile, not a spread", () => {
    const res = chunkGrowth(growing(2, 7), opts());
    expect(res.charsPerFrame).toMatchObject({ median: 7, p90: 7, max: 7 });
  });
});

describe("chunk growth: it rides on analyseDevicePixels and never moves the scroll checks", () => {
  it("the result carries the chunk block", () => {
    const res = analyseDevicePixels(growing(4, 10), [], opts());
    expect(res.chunk.pairs).toBe(3);
  });

  it("must not fire: a growing row is not scroll motion; with no rows drawn nothing is judged and no event is counted", () => {
    const res = analyseDevicePixels(growing(6, 40), [], opts());
    expect(res.wholeList.unexplained.total).toBe(0);
    expect(res.wholeList.explained.total).toBe(0);
  });
});

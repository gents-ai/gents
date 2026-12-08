/* Device-pixel check (h), the whole-image pixel shift (pixel.ts).
   Canned luminance profiles, Node-style, no browser and no capture. Each case has a
   must-fire case and a must-not-fire partner. */

import { describe, expect, it } from "vitest";

import { bestShift, pixelShiftCheck, rowError, type PixelFrame } from "./pixel";
import { PIXEL_MAX_SHIFT_DEVICE_PX } from "./thresholds";

/** a deterministic texture: one luminance (0-255) per device-pixel row */
function texture(n: number, seed: number): number[] {
  let x = seed;
  return Array.from({ length: n }, () => {
    x = (x * 1103515245 + 12345) % 2147483648;
    return Math.floor((x / 2147483648) * 256);
  });
}

/** the same rows moved down by s device pixels (negative: up); rows from outside repeat the edge */
function moved(rows: number[], s: number): number[] {
  return rows.map((_, y) => rows[Math.min(rows.length - 1, Math.max(0, y - s))]);
}

const frame = (i: number, rows: number[]): PixelFrame => ({ i, t: i * 16, rows });

const TEX = texture(60, 7);

describe("check (h): the whole-image pixel shift", () => {
  it("must fire: the scroller moved down by one device pixel is one whole-image shift of +1", () => {
    const res = pixelShiftCheck([frame(0, TEX), frame(1, moved(TEX, 1))], 1);
    expect(res.wholeImageShifts).toBe(1);
    expect(res.shiftsDevicePx).toEqual({ "1": 1 });
    expect(res.maxAbsShiftDevicePx).toBe(1);
    expect(res.decisive).toBe(true);
  });

  it("must fire: a shift up by two device pixels is a whole-image shift of -2", () => {
    const res = pixelShiftCheck([frame(0, TEX), frame(1, moved(TEX, -2))], 1);
    expect(res.shiftsDevicePx).toEqual({ "-2": 1 });
    expect(res.maxAbsShiftDevicePx).toBe(2);
  });

  it("must not fire: identical captures are unchanged, so no shift and no changed pair", () => {
    const res = pixelShiftCheck([frame(0, TEX), frame(1, [...TEX])], 1);
    expect(res.changed).toBe(0);
    expect(res.wholeImageShifts).toBe(0);
  });

  it("must not fire: a uniform one-level brightness change is below PIXEL_CHANGE_MIN, not a shift", () => {
    const res = pixelShiftCheck(
      [
        frame(0, TEX),
        frame(
          1,
          TEX.map((v) => v + 1),
        ),
      ],
      1,
    );
    expect(res.changed).toBe(0);
    expect(res.wholeImageShifts).toBe(0);
  });

  it("must not fire: a different texture changes, but no shift explains it, so it is not a shift", () => {
    const res = pixelShiftCheck([frame(0, TEX), frame(1, texture(60, 99))], 1);
    expect(res.changed).toBe(1);
    expect(res.wholeImageShifts).toBe(0);
  });

  it("must not fire: a move beyond PIXEL_MAX_SHIFT_DEVICE_PX is not searched for", () => {
    const beyond = PIXEL_MAX_SHIFT_DEVICE_PX + 2;
    const res = pixelShiftCheck([frame(0, TEX), frame(1, moved(TEX, beyond))], 1);
    expect(res.wholeImageShifts).toBe(0);
  });

  it("the verdict is not decisive on a Retina panel, even when a shift is found", () => {
    const res = pixelShiftCheck([frame(0, TEX), frame(1, moved(TEX, 1))], 2);
    expect(res.wholeImageShifts).toBe(1);
    expect(res.decisive).toBe(false);
    expect(res.verdict.startsWith("not decisive")).toBe(true);
  });

  it("must not fire: a single capture has no pair and is not decisive", () => {
    const res = pixelShiftCheck([frame(0, TEX)], 1);
    expect(res.pairs).toBe(0);
    expect(res.decisive).toBe(false);
    expect(res.verdict).toBe("no pairs: nothing to judge");
  });

  it("a panel scale of zero or less is refused, not judged", () => {
    expect(() => pixelShiftCheck([frame(0, TEX), frame(1, TEX)], 0)).toThrow();
  });
});

describe("check (h): the row error behind it", () => {
  it("must fire: a moved texture has zero error at its shift", () => {
    expect(rowError(TEX, moved(TEX, 3), 3)).toBe(0);
    expect(bestShift(TEX, moved(TEX, 3))).toMatchObject({ shift: 3, errBest: 0 });
  });

  it("must not fire: identical rows have no shift, since ties keep zero", () => {
    expect(bestShift(TEX, [...TEX]).shift).toBe(0);
  });

  it("must not fire: a shift with too few overlapping rows has no error (null), not a zero one", () => {
    const short = texture(10, 3);
    expect(rowError(short, short, 8)).toBeNull();
  });
});

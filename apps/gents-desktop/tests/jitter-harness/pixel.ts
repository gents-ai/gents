/* Device-pixel check (h): a whole-image vertical shift of
   the transcript scroller, found by comparing two captures of it.

   This file is the analysis only. Each capture is one luminance value per device-pixel
   row of the scroller (0 to 255, top to bottom). The capture itself (a screenshot or a
   video per frame) is not built: it needs a browser, and it is decisive only on a real
   1x panel. On a Retina panel the verdict is "not decisive" whatever the counts say.

   Shift convention: a row at y in the earlier capture is at y + s in the later one, so
   s > 0 is a shift down (in device pixels). */

import {
  PIXEL_CHANGE_MIN,
  PIXEL_IMPROVE_RATIO,
  PIXEL_MAX_SHIFT_DEVICE_PX,
} from "./thresholds";

/** one capture of the scroller: a luminance value per device-pixel row, top to bottom */
export type PixelFrame = { i: number; t: number; rows: number[] };

/** the mean absolute row difference between prev[y] and cur[y + s], over the rows both have; null when too few rows overlap */
export function rowError(prev: number[], cur: number[], s: number): number | null {
  let sum = 0;
  let n = 0;
  for (let y = 0; y < prev.length; y += 1) {
    const z = y + s;
    if (z < 0 || z >= cur.length) continue;
    sum += Math.abs(prev[y] - cur[z]);
    n += 1;
  }
  const overlapNeeded = Math.ceil(Math.min(prev.length, cur.length) / 2);
  return n > 0 && n >= overlapNeeded ? sum / n : null;
}

/** the vertical shift (device px) with the least row error; 0 unless another shift is strictly better */
export function bestShift(
  prev: number[],
  cur: number[],
): { shift: number; errZero: number; errBest: number } {
  const errZero = rowError(prev, cur, 0) ?? 0;
  let shift = 0;
  let errBest = errZero;
  for (let s = -PIXEL_MAX_SHIFT_DEVICE_PX; s <= PIXEL_MAX_SHIFT_DEVICE_PX; s += 1) {
    if (s === 0) continue;
    const e = rowError(prev, cur, s);
    if (e !== null && e < errBest) {
      errBest = e;
      shift = s;
    }
  }
  return { shift, errZero, errBest };
}

export type PixelCheck = {
  panelScale: number;
  decisive: boolean;
  verdict: string;
  /** consecutive pairs judged */
  pairs: number;
  /** pairs whose zero-shift error reached PIXEL_CHANGE_MIN */
  changed: number;
  /** changed pairs where a non-zero shift explained at least the PIXEL_IMPROVE_RATIO share of the error */
  wholeImageShifts: number;
  /** count of whole-image shifts by size, device px, keyed by the signed size */
  shiftsDevicePx: Record<string, number>;
  maxAbsShiftDevicePx: number;
};

/** check (h) over consecutive captures. `panelScale` is the real panel's device scale (1 for a non-Retina screen); only 1 is decisive. The caller passes frames already filtered by the same frame-pair exclusions as the other checks (framePairs in analyze.ts). */
export function pixelShiftCheck(frames: PixelFrame[], panelScale: number): PixelCheck {
  if (!(panelScale > 0)) throw new Error("pixelShiftCheck: panelScale must be above 0");
  let changed = 0;
  let shifts = 0;
  let maxAbs = 0;
  const bySize: Record<string, number> = {};
  for (let k = 1; k < frames.length; k += 1) {
    const { shift, errZero, errBest } = bestShift(frames[k - 1].rows, frames[k].rows);
    if (errZero < PIXEL_CHANGE_MIN) continue;
    changed += 1;
    if (shift !== 0 && errBest <= PIXEL_IMPROVE_RATIO * errZero) {
      shifts += 1;
      bySize[String(shift)] = (bySize[String(shift)] ?? 0) + 1;
      maxAbs = Math.max(maxAbs, Math.abs(shift));
    }
  }
  const pairs = Math.max(0, frames.length - 1);
  let verdict: string;
  if (pairs === 0) verdict = "no pairs: nothing to judge";
  else if (panelScale !== 1)
    verdict = `not decisive: panel scale ${panelScale}; only a 1x panel settles pixels`;
  else verdict = "decisive: 1x panel";
  return {
    panelScale,
    decisive: pairs > 0 && panelScale === 1,
    verdict,
    pairs,
    changed,
    wholeImageShifts: shifts,
    shiftsDevicePx: bySize,
    maxAbsShiftDevicePx: maxAbs,
  };
}

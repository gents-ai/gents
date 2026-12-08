/* Every constant the jitter analyser and its Playwright spec use. They are written
   into the `meta` line of every run, so a changed value is visible in the
   results. Times are milliseconds; the harness never counts frames for a
   window. */

/** smallest movement counted, in CSS px (sub-pixel rounding stays below it) */
export const N_PX = 2;

/** bounce windows, swept: a broken-looking state can last as long as the
    script's 300-800 ms pauses, so 200 ms alone under-counts */
export const BOUNCE_WINDOWS_MS = [200, 1000] as const;

/** the share of the first move that must come back for a bounce */
export const RETURN_FRACTION = 0.5;

/** no input from this long before the first move through the end of the return */
export const QUIET_MS = 300;

/** a move is "against the trend" when it opposes the net move of this span */
export const TREND_MS = 300;

/** the look-back before a window for structure signals */
export const SIGNAL_LOOKBACK_MS = 150;

/** an owner write is not blamed on a row when the row grew this recently */
export const OWNER_WRITE_LIVE_MS = 150;

/** long frame: dt above max(LONG_FRAME_MIN_MS, LONG_FRAME_MEDIAN_FACTOR x median) */
export const LONG_FRAME_MIN_MS = 40;
export const LONG_FRAME_MEDIAN_FACTOR = 2.5;

/** rest, as the spike and viewRest.ts use it */
export const REST_QUIET_FRAMES = 30;
export const REST_MS = 150;

/** a discrete wheel notch, and the frames between notches */
export const NOTCH_PX = 120;
export const NOTCH_FRAME_GAP = 3;

/** the app's coalescing window (projectionController.ts BURST_MS = 120) */
export const BURST_MS = 120;
/** a hold long enough that the app reads the half-built state (self-check 2, the seeded-hold script) */
export const HOLD_MS = BURST_MS + 80;

/** the window after the live-to-saved swap in which H5 (the swap bounces or draws extra rows) is judged */
export const SWAP_WINDOW_MS = 4000;

/** the reading line: the row under it is the held row (capture, transcriptList.ts) */
export const READ_LINE_PX = 72;

/** the live row's place in P2 (scrolled up, live row in view): its top about this far down the scroller */
export const P2_LIVE_TOP_RATIO = 0.3;

/** a cut is held only once its text is drawn; give up after this */
export const DRAWN_CAP_MS = 5000;

/** a self-check 1b run (the prose-only control) counts as NOT vacuous only with this many
    frames where the live row is in view (earlier P3 runs had the row in view in 18 frames) */
export const LIVE_VIEW_MIN_FRAMES = 100;

/** the wall-time window a matrix run records for (after the position is set) */
export const WINDOW_MS = 6000;

/** the stream's cadence: most gaps are 20-80 ms; some are a lump then quiet */
export const GAP_MS = { min: 20, max: 80 } as const;
export const PAUSE_MS = { min: 300, max: 800 } as const;
export const PAUSE_CHANCE = 0.2;

/** tokens per burst and characters per token */
export const BURST_TOKENS = { min: 1, max: 8 } as const;
export const TOKEN_CHARS = { min: 1, max: 12 } as const;

/* Chunk arms (JITTER_CHUNK): characters per token. Bursts (BURST_TOKENS) and the content
   are the same in every arm. `base` is TOKEN_CHARS, so seeds from the older run-2 recordings
   (made before the device-pixel fields existed) produce the same sends. Starting values, printed in meta. */
/* The fixture session's live-row label: the run-2 logs show the text "stream-start" (12
   characters) at the head of the live row's textContent before and during the reply. The
   probe's liveChars now counts only the reply's own text (probe.ts ownText: the fixture
   label and the reasoning disclosure, buttons, time and status lines are left out), so
   SC11 is called with markerChars 0. The run-2 label assumption is still unproven in a
   browser; SC11 stays informational until the browser proves it. */
export const FIXTURE_LIVE_MARKER = "stream-start";

export const CHUNK_ARMS = {
  base: { min: 1, max: 12 },
  big1: { min: 12, max: 48 },
  big2: { min: 48, max: 200 },
} as const;

/* ---------- device-pixel checks (a) to (h), see analyze.ts; new fields only ----------
   N_PX above stays 2 and drives the old bounce and reversal lists unchanged.
   The device unit u = 1 / DSF is a function of the run's DSF (deviceUnit in analyze.ts). */

/** below this a rect difference is layout rounding (WebKit 1/64 px; inferred) */
export const N_NOISE_RECT = 0.04;
/** below this a computed translateY difference (the transform's m42) is noise (not snapped) */
export const N_NOISE_M42 = 0.02;
/** the smallest move counted by the device-pixel checks, in CSS px */
export const N_SUB = 0.1;
/** rows whose moves fall within this of each other form one cluster, CSS px */
export const CLUSTER_SAME_PX = 0.05;
/** the smallest cluster that can be a whole-list move (checked: run-2 P1 streaming frames have 6 to 11 shared stable rows, median 7) */
export const MIN_CLUSTER_ROWS = 3;
/** the largest cluster must hold at least this share of the shared stable rows */
export const CLUSTER_SHARE = 0.7;
/** a cell is inconclusive below this share of eligible frames judged */
export const MIN_JUDGED_SHARE = 0.6;
/** a whole-list move undone (net below N_SUB) within this is a shimmer */
export const SHIMMER_MS = 300;
/** late-commit check (f): footGap leaves its running median by at least this, CSS px */
export const FOOT_EXCURSION_PX = 2;
/** late-commit check (f): the running median window */
export const FOOT_WINDOW_MS = 500;
/** the explained test in follow mode: tolerance on the follow residual, CSS px (plus the measured maxTop floor) */
export const FOLLOW_TOL = 0.05;
/** a write whose read-back differs from what was written by at least this is snapped, CSS px */
export const WRITE_SNAP = 0.02;
/** a read-back difference of at least this is big, CSS px */
export const WRITE_BIG = 0.5;

/* check (h), the whole-image pixel shift: pure analysis of
   captured scroller profiles; the capture needs a real 1x panel to be decisive. */
/** the largest whole-image shift searched, in device pixels either way */
export const PIXEL_MAX_SHIFT_DEVICE_PX = 4;
/** a frame pair is changed when its mean row difference at zero shift is at least this (0-255 levels) */
export const PIXEL_CHANGE_MIN = 2;
/** a shift counts when its error is at most this share of the zero-shift error */
export const PIXEL_IMPROVE_RATIO = 0.5;

export const THRESHOLDS = {
  N_PX,
  BOUNCE_WINDOWS_MS,
  RETURN_FRACTION,
  QUIET_MS,
  TREND_MS,
  SIGNAL_LOOKBACK_MS,
  OWNER_WRITE_LIVE_MS,
  LONG_FRAME_MIN_MS,
  LONG_FRAME_MEDIAN_FACTOR,
  REST_QUIET_FRAMES,
  REST_MS,
  NOTCH_PX,
  NOTCH_FRAME_GAP,
  BURST_MS,
  HOLD_MS,
  SWAP_WINDOW_MS,
  READ_LINE_PX,
  P2_LIVE_TOP_RATIO,
  DRAWN_CAP_MS,
  LIVE_VIEW_MIN_FRAMES,
  WINDOW_MS,
  GAP_MS,
  PAUSE_MS,
  PAUSE_CHANCE,
  BURST_TOKENS,
  TOKEN_CHARS,
  CHUNK_ARMS,
  N_NOISE_RECT,
  N_NOISE_M42,
  N_SUB,
  CLUSTER_SAME_PX,
  MIN_CLUSTER_ROWS,
  CLUSTER_SHARE,
  MIN_JUDGED_SHARE,
  SHIMMER_MS,
  FOOT_EXCURSION_PX,
  FOOT_WINDOW_MS,
  FOLLOW_TOL,
  WRITE_SNAP,
  WRITE_BIG,
  PIXEL_MAX_SHIFT_DEVICE_PX,
  PIXEL_CHANGE_MIN,
  PIXEL_IMPROVE_RATIO,
} as const;

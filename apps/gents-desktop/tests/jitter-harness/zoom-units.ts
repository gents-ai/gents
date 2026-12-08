/* One unit for row positions and scrollTop under CSS zoom.

   Under `documentElement.style.zoom` WebKit reports getBoundingClientRect in zoomed px, while
   scrollTop, scrollHeight, clientHeight and a computed transform stay in the element's own
   (layout) CSS px. Measured in headless WebKit: at zoom 1.25 a
   50 px row has a rect height of 62.5 and offsetHeight 50, a 600 px scroller has a rect height of
   750 and clientHeight 600, and a 200 px scrollTop change moves a row's rect by 250 px. The
   analyser's device unit, 1 / (screenScale x zoom) (analyze.ts deviceUnit), is in layout px. So the
   recorder divides every rect-derived length by the zoom, which puts rows and scrollTop in layout px.

   The zoom is measured, not configured: the scroller's `currentCSSZoom` (the effective zoom of the
   element whose rects are read, whatever set it), rounded to 1e-6 because WebKit returns it as a
   float32 (1.1 reads 1.100000023841858). Where `currentCSSZoom` is absent, the root's computed
   `zoom`; where that is absent or not a number, 1. The spec checks the measured value against the
   cell's configured cssZoom, so a zoom that did not apply stops the run.

   The recorder (probe.ts installRecorderInPage) runs in the page and cannot import: it keeps an
   inline twin of `effectiveZoom` and `layoutPx`. Keep the two in step. */

import type { DrawnRow } from "./analyze";

/** what the page reports about its zoom; both optional, as in a browser without currentCSSZoom */
export type ZoomReading = {
  currentCSSZoom?: number | null;
  rootComputedZoom?: string | null;
};

/** the effective CSS zoom of the scroller: currentCSSZoom (float32, rounded to 1e-6), else the root's computed zoom, else 1 */
export function effectiveZoom(reading: ZoomReading): number {
  const measured = reading.currentCSSZoom;
  if (typeof measured === "number" && Number.isFinite(measured) && measured > 0)
    return Math.round(measured * 1e6) / 1e6;
  const computed = Number.parseFloat(reading.rootComputedZoom ?? "");
  if (Number.isFinite(computed) && computed > 0) return computed;
  return 1;
}

/** a zoomed rect length in layout CSS px (the unit of scrollTop) */
export function layoutPx(zoomedPx: number, zoom: number): number {
  if (!(zoom > 0)) throw new Error(`zoom-units: zoom must be above 0, got ${zoom}`);
  return zoom === 1 ? zoomedPx : zoomedPx / zoom;
}

/** drawn rows as the recorder stores them: the top (from the scroller's top) and the height in layout px; the computed translateY (m42) is already in layout px and is kept */
export function rowsInLayoutPx(zoomedRows: DrawnRow[], zoom: number): DrawnRow[] {
  return zoomedRows.map(([key, top, height, m42]) => [
    key,
    layoutPx(top, zoom),
    layoutPx(height, zoom),
    m42,
  ]);
}

/* Whether an observed transcript scroll delta belongs to the reader and whether
   a carried offset at the top may land immediately. Mirrors Lean owner
   `ClientShell.ScrollAttribution`. */

export type ScrollAttributionInput = {
  landing: boolean;
  browserClamp: boolean;
  readerScrolling: boolean;
  touching: boolean;
  dragging: boolean;
  wheelMoved: boolean;
  recentInput: boolean;
  touchMomentum: boolean;
  fromReconcile: boolean;
};

export const isReaderScroll = (input: ScrollAttributionInput) =>
  !input.landing &&
  !input.browserClamp &&
  (input.readerScrolling ||
    input.touching ||
    input.dragging ||
    input.wheelMoved ||
    input.recentInput ||
    (!input.fromReconcile && input.touchMomentum));

export const shouldLandAtTop = (
  hasHidden: boolean,
  atTop: boolean,
  touching: boolean,
  dragging: boolean,
) => hasHidden && atTop && !touching && !dragging;

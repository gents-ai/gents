import { expect, it } from "vitest";
import { isReaderScroll, shouldLandAtTop } from "../../src/ui/lib/scrollAttribution";
import { loadLeanFamilyCases } from "./leanGenerator";

it("attributes transcript scrolls and top landings identically to the Lean owner", async () => {
  const attributionCases = await loadLeanFamilyCases<{
    input: {
      landing: boolean;
      browser_clamp: boolean;
      reader_scrolling: boolean;
      touching: boolean;
      dragging: boolean;
      wheel_moved: boolean;
      recent_input: boolean;
      touch_momentum: boolean;
      from_reconcile: boolean;
    };
    expected: boolean;
  }>("families::client_shell_scroll_attribution_is_reader_scroll::cases()");
  expect(attributionCases).toHaveLength(2 ** 9);
  for (const { input, expected } of attributionCases) {
    expect(
      isReaderScroll({
        landing: input.landing,
        browserClamp: input.browser_clamp,
        readerScrolling: input.reader_scrolling,
        touching: input.touching,
        dragging: input.dragging,
        wheelMoved: input.wheel_moved,
        recentInput: input.recent_input,
        touchMomentum: input.touch_momentum,
        fromReconcile: input.from_reconcile,
      }),
      JSON.stringify(input),
    ).toBe(expected);
  }

  const landCases = await loadLeanFamilyCases<{
    input: {
      has_hidden: boolean;
      at_top: boolean;
      touching: boolean;
      dragging: boolean;
    };
    expected: boolean;
  }>("families::client_shell_scroll_attribution_should_land_at_top::cases()");
  expect(landCases).toHaveLength(2 ** 4);
  for (const { input, expected } of landCases) {
    expect(
      shouldLandAtTop(input.has_hidden, input.at_top, input.touching, input.dragging),
      JSON.stringify(input),
    ).toBe(expected);
  }
}, 300_000);

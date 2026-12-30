import { afterEach, expect, it, vi } from "vitest";

import { followScrollbarStyle } from "@/ui/lib/scrollbar";

afterEach(() => vi.unstubAllGlobals());

it("marks whether the system's scrollbars take room, also when that changes", () => {
  let resized = () => {};
  const disconnect = vi.fn();
  vi.stubGlobal(
    "ResizeObserver",
    class {
      constructor(changed: () => void) {
        resized = changed;
      }
      observe() {}
      disconnect = disconnect;
    },
  );
  let bar = 17;
  vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockReturnValue(100);
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockImplementation(
    () => 100 - bar,
  );
  const marked = () => document.documentElement.dataset.scrollbars;
  const probes = () => document.querySelectorAll("[data-scrollbar-probe]");

  const stop = followScrollbarStyle();
  expect(marked()).toBe("classic");
  bar = 0;
  resized();
  expect(marked()).toBe("overlay");
  bar = 17;
  resized();
  expect(marked()).toBe("classic");

  /* WebKit passes over an empty box when the setting changes */
  expect(probes()[0]?.childElementCount).toBe(1);
  stop();
  expect(probes()).toHaveLength(0);
  expect(disconnect).toHaveBeenCalled();
});

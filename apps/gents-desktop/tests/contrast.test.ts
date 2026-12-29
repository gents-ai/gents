import { afterEach, describe, expect, it, vi } from "vitest";

const system = { more: false, changed: [] as (() => void)[] };
const shown = () => document.documentElement.dataset.contrast;

afterEach(() => {
  delete document.documentElement.dataset.contrast;
  vi.unstubAllGlobals();
});

describe("contrast", () => {
  it("is more when chosen, and otherwise follows the system as it changes", async () => {
    vi.stubGlobal("matchMedia", (query: string) => ({
      get matches() {
        return query === "(prefers-contrast: more)" && system.more;
      },
      media: query,
      addEventListener: (_: string, listener: () => void) => {
        if (query === "(prefers-contrast: more)") system.changed.push(listener);
      },
      removeEventListener: () => {},
    }));
    vi.resetModules();
    const { applyChosenAppearance, preferences } = await import("@/ui/preferences");
    const turn = (more: boolean) => {
      system.more = more;
      for (const listener of system.changed) listener();
    };
    applyChosenAppearance();
    expect(shown()).toBeUndefined();
    turn(true);
    expect(shown()).toBe("more");
    preferences.setContrast("more");
    turn(false);
    expect(shown()).toBe("more");
    preferences.setContrast("system");
    expect(shown()).toBeUndefined();
  });
});

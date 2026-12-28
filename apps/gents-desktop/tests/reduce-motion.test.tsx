import { render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { applyReducedMotion, reducedMotion, resolveReducedMotion } from "@/ui/motion";
import { StreamText } from "@/ui/screens/StreamText";

function systemReduces(reduce: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: reduce && query === "(prefers-reduced-motion: reduce)",
    media: query,
    addEventListener: () => {},
    removeEventListener: () => {},
  }));
}

afterEach(() => {
  delete document.documentElement.dataset.reduceMotion;
  vi.unstubAllGlobals();
});

describe("reduce motion", () => {
  it("is on when chosen always or when the system asks, whichever the other is", () => {
    expect(resolveReducedMotion("system", false)).toBe(false);
    expect(resolveReducedMotion("system", true)).toBe(true);
    expect(resolveReducedMotion("always", false)).toBe(true);
    expect(resolveReducedMotion("always", true)).toBe(true);
  });

  it("marks the document while motion is reduced, and clears it once not", () => {
    systemReduces(false);
    applyReducedMotion("always");
    expect(document.documentElement.dataset.reduceMotion).toBe("");
    expect(reducedMotion()).toBe(true);
    applyReducedMotion("system");
    expect(document.documentElement.dataset.reduceMotion).toBeUndefined();
    expect(reducedMotion()).toBe(false);
    systemReduces(true);
    applyReducedMotion("system");
    expect(document.documentElement.dataset.reduceMotion).toBe("");
  });

  it("follows the system as it changes while the setting matches it", async () => {
    const system = { reduce: false, changed: [] as (() => void)[] };
    vi.stubGlobal("matchMedia", (query: string) => ({
      get matches() {
        return query === "(prefers-reduced-motion: reduce)" && system.reduce;
      },
      media: query,
      addEventListener: (_: string, listener: () => void) => {
        if (query === "(prefers-reduced-motion: reduce)") system.changed.push(listener);
      },
      removeEventListener: () => {},
    }));
    vi.resetModules();
    const { applyChosenAppearance } = await import("@/ui/preferences");
    applyChosenAppearance();
    expect(document.documentElement.dataset.reduceMotion).toBeUndefined();
    system.reduce = true;
    for (const listener of system.changed) listener();
    expect(document.documentElement.dataset.reduceMotion).toBe("");
    system.reduce = false;
    for (const listener of system.changed) listener();
    expect(document.documentElement.dataset.reduceMotion).toBeUndefined();
  });

  it("shows a streamed reply whole at once when chosen while the system does not ask", () => {
    systemReduces(false);
    applyReducedMotion("always");
    const text = "The reply is shown whole, with no typing out.";
    const { container } = render(<StreamText text={text} revealKey="reply-reduced" />);
    expect(container.textContent).toBe(text);
  });
});

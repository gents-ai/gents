import { act, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { Reply } from "@/ui/screens/Transcript";
import { assistantMessage, liveAssistant } from "./timeline-fixture";

const start = "The reply streams";
const answer = `${start} ${"and keeps going for a good while ".repeat(12)}to its end.`;
const live = liveAssistant({ itemKey: "live", content: start, reasoning: null });
const saved = assistantMessage({
  itemKey: "message-7",
  content: answer,
  timestamp: "2026-11-27T12:00:00Z",
});
const copy = () => screen.queryByRole("button", { name: "Copy" });

function motion(reduced: boolean) {
  vi.stubGlobal(
    "matchMedia",
    vi.fn().mockImplementation((query: string) => ({
      matches: reduced,
      media: query,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    })),
  );
}

describe("a reply's copy button and time", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("wait for a streamed reply's text to finish revealing", () => {
    motion(false);
    /* the reveal runs on animation frames, stepped here by the test's clock */
    vi.useFakeTimers({
      toFake: ["requestAnimationFrame", "cancelAnimationFrame", "performance"],
    });
    const frames = (shown: () => boolean) => {
      for (let frame = 0; frame < 2_000 && !shown(); frame++)
        act(() => vi.advanceTimersToNextFrame());
      expect(shown()).toBe(true);
    };
    try {
      const { rerender } = render(<Reply item={live} />);
      frames(() => screen.queryByText(start) !== null);

      let drawn = 0;
      const seen = new MutationObserver((records) => {
        for (const record of records)
          for (const node of record.addedNodes)
            if (node instanceof HTMLElement && /Copy/.test(node.outerHTML)) drawn += 1;
      });
      seen.observe(document.body, { childList: true, subtree: true });
      /* the live text is all shown when the longer saved message lands */
      rerender(<Reply item={saved} />);
      expect(screen.queryByText(answer)).not.toBeInTheDocument();
      expect(copy()).not.toBeInTheDocument();

      frames(() => screen.queryByText(answer) !== null);
      expect(copy()).toBeInTheDocument();
      for (const record of seen.takeRecords())
        for (const node of record.addedNodes)
          if (node instanceof HTMLElement && /Copy/.test(node.outerHTML)) drawn += 1;
      seen.disconnect();
      /* drawn once, at the end: never shown and taken away on the way */
      expect(drawn).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("show at once for a reply that never streamed", () => {
    motion(false);
    render(<Reply item={saved} />);
    expect(screen.getByText(answer)).toBeInTheDocument();
    expect(copy()).toBeInTheDocument();
  });

  it("show at once when a streamed reply had no text until it was saved", () => {
    motion(false);
    const { rerender } = render(
      <Reply item={liveAssistant({ itemKey: "live", content: "", reasoning: null })} />,
    );
    rerender(<Reply item={saved} />);
    expect(copy()).toBeInTheDocument();
  });

  it("show at once with reduced motion", () => {
    motion(true);
    const { rerender } = render(<Reply item={live} />);
    rerender(<Reply item={saved} />);
    expect(screen.getByText(answer)).toBeInTheDocument();
    expect(copy()).toBeInTheDocument();
  });
});

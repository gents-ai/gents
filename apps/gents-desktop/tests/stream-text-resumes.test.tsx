import { act, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { StreamText } from "@/ui/screens/StreamText";

const shown = "The reply streams in and the reader sees all of this part.";
const more = `${shown} ${"Then it keeps going for a good while longer. ".repeat(8)}`;

beforeEach(() => {
  vi.stubGlobal(
    "matchMedia",
    vi.fn().mockImplementation((query: string) => ({
      matches: false,
      media: query,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    })),
  );
});
afterEach(() => vi.unstubAllGlobals());

describe("a streamed reply drawn again", () => {
  it("resumes from what was already shown", () => {
    vi.useFakeTimers({
      toFake: ["requestAnimationFrame", "cancelAnimationFrame", "performance"],
    });
    try {
      const first = render(<StreamText text={shown} revealKey="reply-resume" />);
      for (
        let frame = 0;
        frame < 2_000 && first.container.textContent !== shown;
        frame++
      )
        act(() => vi.advanceTimersToNextFrame());
      expect(first.container.textContent).toBe(shown);
      first.unmount();

      const { container } = render(<StreamText text={more} revealKey="reply-resume" />);
      /* its first frame holds what the reader had, not an empty row (this
         stored length ends before a space, so it does not reproduce the
         mid-word cut-back: see the next test for that) */
      expect(container.textContent?.length ?? 0).toBeGreaterThanOrEqual(shown.length);
      expect(container.textContent?.length ?? 0).toBeLessThan(more.trim().length);
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not cut back a word it stored half-typed (path D, mid-word)", () => {
    vi.useFakeTimers({
      toFake: ["requestAnimationFrame", "cancelAnimationFrame", "performance"],
    });
    try {
      const stored = "Saved reply, part of th";
      const longer = "Saved reply, part of the reply goes on";
      const first = render(<StreamText text={stored} revealKey="reply-midword" />);
      for (
        let frame = 0;
        frame < 2_000 && first.container.textContent !== stored;
        frame++
      )
        act(() => vi.advanceTimersToNextFrame());
      expect(first.container.textContent).toBe(stored);
      first.unmount();

      const { container } = render(
        <StreamText text={longer} revealKey="reply-midword" />,
      );
      expect(container.textContent?.length ?? 0).toBeGreaterThanOrEqual(stored.length);
    } finally {
      vi.useRealTimers();
    }
  });

  it("never draws less while a half-typed word is continued (single line)", () => {
    vi.useFakeTimers({
      toFake: ["requestAnimationFrame", "cancelAnimationFrame", "performance"],
    });
    try {
      const prefix = "Alpha beta gamma The";
      const later = "Alpha beta gamma Theory continues here";
      const { container, rerender } = render(
        <StreamText text={prefix} revealKey="reply-halfword" />,
      );
      for (let frame = 0; frame < 2_000 && container.textContent !== prefix; frame++)
        act(() => vi.advanceTimersToNextFrame());
      expect(container.textContent).toBe(prefix);

      rerender(<StreamText text={later} revealKey="reply-halfword" />);
      const lengths = [container.textContent?.length ?? 0];
      for (let frame = 0; frame < 2_000 && container.textContent !== later; frame++) {
        act(() => vi.advanceTimersToNextFrame());
        lengths.push(container.textContent?.length ?? 0);
      }
      expect(container.textContent).toBe(later);
      for (let i = 1; i < lengths.length; i++)
        expect(lengths[i]).toBeGreaterThanOrEqual(lengths[i - 1]!);
    } finally {
      vi.useRealTimers();
    }
  });

  it("never draws less when the saved text extends a caught-up live reply (path E)", () => {
    vi.useFakeTimers({
      toFake: ["requestAnimationFrame", "cancelAnimationFrame", "performance"],
    });
    try {
      const live = "Alpha beta gamma The";
      const saved = "Alpha beta gamma Theory.\n\nSecond paragraph";
      const { container, rerender } = render(
        <StreamText text={live} revealKey="reply-swap" />,
      );
      for (let frame = 0; frame < 2_000 && container.textContent !== live; frame++)
        act(() => vi.advanceTimersToNextFrame());
      expect(container.textContent).toBe(live);

      rerender(<StreamText text={saved} revealKey="reply-swap" />);
      const lengths = [container.textContent?.length ?? 0];
      /* Markdown's textContent keeps one newline between the two paragraphs */
      const whole = "Alpha beta gamma Theory.\nSecond paragraph";
      for (let frame = 0; frame < 2_000 && container.textContent !== whole; frame++) {
        act(() => vi.advanceTimersToNextFrame());
        lengths.push(container.textContent?.length ?? 0);
      }
      expect(container.textContent).toBe(whole);
      for (let i = 1; i < lengths.length; i++)
        expect(lengths[i]).toBeGreaterThanOrEqual(lengths[i - 1]!);
    } finally {
      vi.useRealTimers();
    }
  });

  it("warns in development when the text gets shorter after the reveal caught up", () => {
    vi.useFakeTimers({
      toFake: ["requestAnimationFrame", "cancelAnimationFrame", "performance"],
    });
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    try {
      const long = "Alpha beta gamma delta epsilon";
      const { container, rerender } = render(
        <StreamText text={long} revealKey="reply-shrink" />,
      );
      for (let frame = 0; frame < 2_000 && container.textContent !== long; frame++)
        act(() => vi.advanceTimersToNextFrame());
      expect(container.textContent).toBe(long);
      expect(warn).not.toHaveBeenCalled();

      rerender(<StreamText text="Alpha beta" revealKey="reply-shrink" />);
      expect(container.textContent).toBe("Alpha beta");
      expect(warn).toHaveBeenCalledTimes(1);
      expect(warn.mock.calls[0]![0]).toContain(`(${long.length} -> 10 characters)`);
    } finally {
      warn.mockRestore();
      vi.useRealTimers();
    }
  });

  it("types from the start when nothing of it was shown", () => {
    const { container } = render(<StreamText text={more} revealKey="reply-new" />);
    expect(container.textContent ?? "").toBe("");
  });
});

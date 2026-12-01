import { renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { systemBack, useSystemBack } from "../src/hooks/useSystemBack";

const host = () => window as Window & { __gentsBack?: () => boolean };

afterEach(() => {
  document.body.innerHTML = "";
});

describe("a system back", () => {
  it("closes an open dialog first, as Escape does, and leaves the screen", () => {
    document.body.innerHTML = '<div role="dialog"><button>Keep</button></div>';
    const button = document.querySelector("button")!;
    button.focus();
    const escapes = vi.fn();
    button.addEventListener("keydown", (event) => escapes(event.key));
    const back = vi.fn();

    expect(systemBack(document, { canBack: true, back })).toBe(true);
    expect(escapes).toHaveBeenCalledWith("Escape");
    expect(back).not.toHaveBeenCalled();
  });

  it("closes an alert dialog the same way", () => {
    document.body.innerHTML = '<div role="alertdialog"></div>';
    const escapes = vi.fn();
    document.addEventListener("keydown", escapes, { once: true });
    expect(systemBack(document, { canBack: false, back: vi.fn() })).toBe(true);
    expect(escapes).toHaveBeenCalledTimes(1);
  });

  it("closes an open popover, menu or select before going back", () => {
    for (const slot of ["popover-content", "dropdown-menu-content", "select-content"]) {
      document.body.innerHTML = `<div data-slot="${slot}"></div>`;
      const escapes = vi.fn();
      document.addEventListener("keydown", escapes, { once: true });
      const back = vi.fn();
      expect(systemBack(document, { canBack: true, back })).toBe(true);
      expect(escapes).toHaveBeenCalledTimes(1);
      expect(back).not.toHaveBeenCalled();
    }
  });

  it("goes back past a list shown inline in the page", () => {
    document.body.innerHTML =
      '<div role="listbox" aria-label="Advertised models"></div>';
    const back = vi.fn();
    expect(systemBack(document, { canBack: true, back })).toBe(true);
    expect(back).toHaveBeenCalledTimes(1);
  });

  it("closes a native modal directly, as a synthetic Escape wouldn't", () => {
    document.body.innerHTML = "<dialog open></dialog>";
    const modal = document.querySelector("dialog")!;
    modal.close = vi.fn(() => modal.removeAttribute("open"));
    const back = vi.fn();
    expect(systemBack(document, { canBack: true, back })).toBe(true);
    expect(modal.close).toHaveBeenCalledTimes(1);
    expect(back).not.toHaveBeenCalled();
  });

  it("goes back a screen when nothing is open", () => {
    const back = vi.fn();
    expect(systemBack(document, { canBack: true, back })).toBe(true);
    expect(back).toHaveBeenCalledTimes(1);
  });

  it("leaves it to the system at the first screen", () => {
    const back = vi.fn();
    expect(systemBack(document, { canBack: false, back })).toBe(false);
    expect(back).not.toHaveBeenCalled();
  });
});

describe("the system back offered to the shell", () => {
  it("answers with the newest history and is withdrawn on unmount", () => {
    const first = vi.fn();
    const second = vi.fn();
    const { rerender, unmount } = renderHook(
      ({ back }) => useSystemBack(true, { canBack: true, back }),
      { initialProps: { back: first } },
    );
    rerender({ back: second });
    expect(host().__gentsBack?.()).toBe(true);
    expect(second).toHaveBeenCalledTimes(1);
    expect(first).not.toHaveBeenCalled();
    unmount();
    expect(host().__gentsBack).toBeUndefined();
  });

  it("is not offered outside a mobile shell", () => {
    renderHook(() => useSystemBack(false, { canBack: true, back: vi.fn() }));
    expect(host().__gentsBack).toBeUndefined();
  });
});

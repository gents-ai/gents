// @vitest-environment jsdom
import { act, render } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { LiveAssistantItem } from "./MessageItems.js";

test("reveals complete Unicode characters at each step of a live reply", () => {
  vi.useFakeTimers();
  try {
    const initial = "a".repeat(15);
    const middle = `${initial}🙂${"b".repeat(14)}`;
    const complete = `${middle}🚀end`;
    const view = render(
      <LiveAssistantItem
        item={{
          kind: "liveAssistant",
          itemKey: "reply",
          content: complete,
          reasoning: null,
        }}
      />,
    );
    const content = view.container.querySelector(".markdown-content");
    expect(content?.textContent).toBe(initial);

    act(() => {
      vi.advanceTimersToNextTimer();
    });
    expect(content?.textContent).toBe(middle);

    act(() => {
      vi.advanceTimersToNextTimer();
    });
    expect(content?.textContent).toBe(complete);
  } finally {
    vi.useRealTimers();
  }
});

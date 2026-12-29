// @vitest-environment jsdom
import { act, fireEvent, render } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { LiveAssistantItem } from "./MessageItems.js";
import { MarkdownContent } from "./MarkdownContent.js";
import { TranscriptNavigationProvider } from "./TranscriptNavigation.js";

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

test("opens a source range at its first line and leaves external links alone", () => {
  const navigation = { openFile: vi.fn(), openDiff: vi.fn() };
  const view = render(
    <TranscriptNavigationProvider navigation={navigation}>
      <MarkdownContent value="[source](src/my%20file.ts#L42C2-L46C9) [external](https://example.org/a.ts#L3)" />
    </TranscriptNavigationProvider>,
  );
  const source = view.getByRole("link", { name: "source" });
  expect(fireEvent.click(source)).toBe(false);
  expect(navigation.openFile.mock.calls).toEqual([["src/my file.ts", 42]]);
  expect(
    view.getByRole("link", { name: "external" }).getAttribute("href"),
  ).toBe("https://example.org/a.ts#L3");
  view.unmount();
});

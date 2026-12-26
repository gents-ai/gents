// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import type { RenderedTimelineItem } from "@source-inc/gents-desktop-client";
import { afterEach, expect, it } from "vitest";
import { TimelineItem } from "./TimelineItem.js";

afterEach(cleanup);

const target: Extract<RenderedTimelineItem, { kind: "turnTarget" }> = {
  kind: "turnTarget",
  itemKey: "turn-target-request-1",
  requestId: "request-1",
  sequence: 2,
  backendId: "opencode-go",
  modelName: "kimi-k3.1-pro",
};

it("keeps routine inference metadata out of the transcript", () => {
  render(<TimelineItem item={target} />);
  expect(screen.queryByTestId("turn-target")).toBeNull();
});

it("shows the switch notice when the target changed", () => {
  render(
    <TimelineItem
      item={{
        ...target,
        notice:
          "Switched to opencode-go / kimi-k3.1-pro: zai-glm usage limit, resets 18:00.",
      }}
    />,
  );
  expect(
    screen.getByText(
      "Switched to opencode-go / kimi-k3.1-pro: zai-glm usage limit, resets 18:00.",
    ),
  ).toBeTruthy();
});

it("keeps a switch reason without printing the default backend identifier", () => {
  render(
    <TimelineItem
      item={{
        ...target,
        notice:
          "Switched to opencode-go / kimi-k3.1-pro: did:key:z6Mktest:backend usage limit, resets 18:00.",
      }}
    />,
  );
  expect(screen.getByTestId("turn-target").textContent).toBe(
    "Switched to opencode-go / kimi-k3.1-pro: default backend usage limit, resets 18:00.",
  );
});

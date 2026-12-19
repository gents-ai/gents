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

it("shows the target that served a turn", () => {
  render(<TimelineItem item={target} />);
  expect(screen.getByText("via opencode-go / kimi-k3.1-pro")).toBeTruthy();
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

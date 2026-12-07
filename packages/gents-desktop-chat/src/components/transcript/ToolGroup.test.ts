import type { RenderedToolCallView } from "@source-inc/gents-desktop-client";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { ToolGroup } from "./ToolGroup.js";
import { TranscriptNavigationProvider } from "./TranscriptNavigation.js";

const tool = (
  state: RenderedToolCallView["reconstruction"]["state"],
): RenderedToolCallView => ({
  itemKey: "tool-physical",
  toolName: "read",
  statusKind: "success",
  presentation: {
    kind: "generic",
    summary: null,
    input: "stale input",
    output: "stale partial result",
  },
  reconstruction: { state },
});

describe("canonical tool payload availability", () => {
  it("shows stopped action details with their native cancellation evidence", () => {
    const row = {
      ...tool("ready"),
      statusKind: "error",
      cancelCause: {
        cause: "userCancelled",
        source: "requestInterrupt",
        confidence: "direct",
        at: null,
        evidence: ["direct interrupt"],
      },
    };
    const html = renderToStaticMarkup(
      createElement(ToolGroup, {
        tools: [row],
        compactDetails: true,
        expandedItemKey: row.itemKey,
      }),
    );
    expect(html).toContain("tool-item-dot-cancelled");
    expect(html).not.toContain("tool-item-dot-error");
    expect(html).not.toContain("is-error");
    expect(html).toContain("stopped");
    expect(html).toContain("direct interrupt");
  });
  it("renders popup payloads only when their action is expanded", () => {
    const row = tool("ready");
    const collapsed = renderToStaticMarkup(
      createElement(ToolGroup, { tools: [row], compactDetails: true }),
    );
    expect(collapsed).not.toContain("stale partial result");
    const expanded = renderToStaticMarkup(
      createElement(ToolGroup, {
        tools: [row],
        compactDetails: true,
        expandedItemKey: row.itemKey,
      }),
    );
    expect(expanded).toContain("stale partial result");
  });
  it.each(["loading", "denied", "invalid"] as const)(
    "shows %s without presenting a partial result",
    (state) => {
      const html = renderToStaticMarkup(
        createElement(ToolGroup, { tools: [tool(state)] }),
      );
      expect(html).toContain(
        `data-testid="tool-output-${state}-tool-physical"`,
      );
      expect(html).not.toContain("stale input");
      expect(html).not.toContain("stale partial result");
      expect(html).not.toContain("tool-payload-copy");
      expect(html).toContain("completed");
    },
  );

  it("keeps an empty ready result distinct from loading", () => {
    const html = renderToStaticMarkup(
      createElement(ToolGroup, {
        tools: [
          {
            ...tool("ready"),
            presentation: {
              kind: "generic",
              summary: null,
              input: null,
              output: "",
            },
          },
        ],
      }),
    );
    expect(html).not.toContain("tool-output-loading");
    expect(html).toContain("completed");
  });
});

it.each(["grep", "glob", "list_files"])(
  "does not treat a %s search target as a file",
  (operation) => {
    const row: RenderedToolCallView = {
      ...tool("ready"),
      presentation: {
        kind: "fileRead",
        operation,
        target: "/workspace",
        returnedCount: 1,
        totalCount: 1,
        truncated: false,
        body: "matches",
        fallbackOutput: null,
      },
    };
    const html = renderToStaticMarkup(
      createElement(TranscriptNavigationProvider, {
        navigation: { openFile() {}, openDiff() {} },
        // oxlint-disable-next-line react/no-children-prop -- the provider's props type requires children
        children: createElement(ToolGroup, { tools: [row] }),
      }),
    );
    expect(html).not.toContain("Open file");
    expect(html).toContain("matches");
  },
);

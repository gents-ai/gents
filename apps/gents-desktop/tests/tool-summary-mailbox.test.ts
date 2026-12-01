import { describe, expect, it } from "vitest";
import type { RenderedToolCallView } from "@source-inc/gents-desktop-client";
import { toolSummary } from "../src/ui/screens/tool-summary";

const filed = (args: Record<string, unknown>) =>
  ({
    toolName: "mailbox",
    statusKind: "success",
    denial: null,
    presentation: {
      kind: "generic",
      summary: null,
      input: JSON.stringify(args),
      output: null,
    },
  }) as unknown as RenderedToolCallView;

describe("the mailbox tool's row", () => {
  it("says the agent asked a question, with its title", () => {
    expect(
      toolSummary(filed({ argv: ["ask"], options: { title: "Button colour" } })),
    ).toMatchObject({
      primary: "Asked you a question",
      secondary: "Button colour",
    });
  });

  it("says the agent asked a question when options include question", () => {
    expect(
      toolSummary(
        filed({
          argv: ["ask"],
          options: { title: "Button colour", question: { prompt: "Which?" } },
        }),
      ),
    ).toMatchObject({ primary: "Asked you a question" });
  });

  it("says something else was sent to the mailbox", () => {
    expect(
      toolSummary(filed({ argv: ["file"], options: { title: "Release done" } })),
    ).toMatchObject({
      primary: "Sent to your mailbox",
      secondary: "Release done",
    });
    expect(
      toolSummary(filed({ argv: ["create"], options: { title: "Release done" } })),
    ).toMatchObject({
      primary: "Sent to your mailbox",
      secondary: "Release done",
    });
  });

  it("distinguishes get, update with question, dismiss, delete, list, and help", () => {
    expect(toolSummary(filed({ argv: ["list"] }))).toMatchObject({
      primary: "Checked mailbox",
    });
    expect(toolSummary(filed({ argv: ["get", "item-1"] }))).toMatchObject({
      primary: "Read mailbox item",
    });
    expect(
      toolSummary(
        filed({
          argv: ["update", "item-1"],
          options: { title: "Clarified", question: { prompt: "Updated?" } },
        }),
      ),
    ).toMatchObject({
      primary: "Updated mailbox item",
      secondary: "Clarified",
    });
    expect(toolSummary(filed({ argv: ["dismiss", "item-1"] }))).toMatchObject({
      primary: "Dismissed mailbox item",
    });
    expect(toolSummary(filed({ argv: ["delete", "item-1"] }))).toMatchObject({
      primary: "Deleted mailbox item",
    });
    expect(toolSummary(filed({ argv: ["help", "ask"] }))).toMatchObject({
      primary: "Checked mailbox help",
    });
  });
});

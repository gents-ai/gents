import type { RenderedTimelineItem } from "@source-inc/gents-desktop-client";
import { describe, expect, it } from "vitest";

import {
  mergeOutline,
  messageAt,
  outlineOf,
  repliesAmong,
  previewText,
  sameOutline,
  type OutlineMessage,
} from "@/ui/lib/sessionOutline";
import { assistantMessage, userMessage } from "./timeline-fixture";

const message = (sequence: number, text = `message ${sequence}`): OutlineMessage => ({
  sequence,
  text,
  sentAt: null,
});

describe("outlineOf", () => {
  it("keeps the person's numbered messages, with the skills they named", () => {
    const outline = outlineOf([
      userMessage({ itemKey: "u-1", sequence: 1, content: "First\n\n  thing" }),
      assistantMessage({ itemKey: "a-2", sequence: 2, content: "Reply" }),
      userMessage({ itemKey: "u-3", sequence: null, content: "On its way" }),
      userMessage({
        itemKey: "u-4",
        sequence: 4,
        content: "the diff",
        selectedSkillIds: ["check"],
      }),
      userMessage({ itemKey: "u-5", sequence: 5, content: null }),
    ]);
    expect(outline.map(({ sequence, text }) => [sequence, text])).toEqual([
      [1, "First thing"],
      [4, "/check the diff"],
      [5, ""],
    ]);
  });
});

it("cuts a long message to its first words", () => {
  const cut = previewText("word ".repeat(400));
  expect(cut.endsWith("word…")).toBe(true);
  expect(cut.length).toBeLessThanOrEqual(241);
});

describe("mergeOutline", () => {
  it("adds newer messages in order, once each", () => {
    const merged = mergeOutline([message(1), message(5)], [message(3), message(5)]);
    expect(merged.map(({ sequence }) => sequence)).toEqual([1, 3, 5]);
  });

  it("returns the held list when nothing is new, so nothing redraws", () => {
    const held = [message(1), message(5)];
    expect(mergeOutline(held, [message(5)])).toBe(held);
  });

  it("takes the later reading of a message", () => {
    expect(mergeOutline([message(1, "cut")], [message(1, "whole")])[0]!.text).toBe(
      "whole",
    );
  });
});

it("tells lists with the same messages from ones that differ", () => {
  expect(sameOutline([message(1)], [message(1)])).toBe(true);
  expect(sameOutline([message(1)], [message(1, "edited")])).toBe(false);
  expect(sameOutline([message(1)], [message(1), message(2)])).toBe(false);
});

it("finds the message whose turn holds a row", () => {
  const messages = [message(10), message(20), message(30)];
  expect(
    [0, 10, 19, 20, 29, 30, Infinity].map((at) => messageAt(messages, at)),
  ).toEqual([0, 0, 0, 1, 1, 2, 2]);
});

describe("the replies among a session's rows", () => {
  const said = (sequence: number | null, content: string | null) =>
    ({ kind: "assistantMessage", sequence, content }) as RenderedTimelineItem;
  const sent = [10, 20, 30].map((sequence) => ({ sequence, text: "", sentAt: null }));

  it("are the last thing said in each turn", () => {
    const rows = [said(11, "Looking"), said(15, " Fixed "), said(21, "Yes")];
    expect([...repliesAmong(rows, sent)]).toEqual([
      [10, "Fixed"],
      [20, "Yes"],
    ]);
  });

  it("leave out what came before the first message, and rows without words", () => {
    expect(repliesAmong([said(5, "Welcome")], sent).size).toBe(0);
    const rows = [said(12, "Ok"), said(13, "  "), said(14, null), said(null, "Live")];
    expect([...repliesAmong(rows, sent)]).toEqual([[10, "Ok"]]);
    expect(repliesAmong([said(1, "Hi")], []).size).toBe(0);
  });
});

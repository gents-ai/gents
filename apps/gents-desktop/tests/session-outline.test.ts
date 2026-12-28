import { describe, expect, it } from "vitest";

import {
  mergeOutline,
  messageAt,
  outlineOf,
  previewText,
  sameOutline,
  type OutlineMessage,
} from "../src/ui/lib/sessionOutline";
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

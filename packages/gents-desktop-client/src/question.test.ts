import { expect, it } from "vitest";
import { parseQuestion, questionOpen } from "./question.js";
import type { QuestionView } from "./types.js";

const asked = {
  prompt: "Choose an approach",
  options: [
    { id: "small", label: "Small change", description: "Less disruption" },
    { id: "broad", label: "Broader change" },
  ],
  allow_free_text: true,
};

it("reads the question an ask call put", () => {
  expect(parseQuestion(asked)).toEqual({
    ...asked,
    multi_select: false,
    optional: false,
  });
  expect(parseQuestion({ prompt: "Say more", allow_free_text: true })).toEqual({
    prompt: "Say more",
    options: [],
    multi_select: false,
    allow_free_text: true,
    optional: false,
  });
});

it.each([
  null,
  [],
  { prompt: "" },
  { ...asked, version: 3 },
  { ...asked, options: [{ id: "a" }] },
  { ...asked, multi_select: "yes" },
])("reads nothing from a call that is not a question: %j", (value) => {
  expect(parseQuestion(value)).toBeNull();
});

it("a question waits only while open with no answer present", () => {
  const view = (status: string, answered: boolean) =>
    ({ status, answered }) as QuestionView;
  expect(questionOpen(view("open", false))).toBe(true);
  expect(questionOpen(view("open", true))).toBe(false);
  expect(questionOpen(view("withdrawn", false))).toBe(false);
});

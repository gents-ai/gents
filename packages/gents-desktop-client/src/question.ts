import type { Question, QuestionOption, QuestionView } from "./types.js";

/** Whether a question still waits for its answer: open at its node, with no
    answer document present. One answered while this client watched stays
    listed until the next snapshot, so the status alone says nothing. */
export const questionOpen = (question: QuestionView) =>
  question.status === "open" && !question.answered;

const text = (value: unknown): value is string =>
  typeof value === "string" && value.trim() !== "";
const flag = (value: unknown) => value === undefined || typeof value === "boolean";
const only = (value: object, keys: string[]) =>
  Object.keys(value).every((key) => keys.includes(key));

function option(value: unknown): QuestionOption | null {
  if (typeof value !== "object" || value === null) return null;
  if (!only(value, ["id", "label", "description", "prompt"])) return null;
  const { id, label, description, prompt } = value as Record<string, unknown>;
  if (!text(id) || !text(label)) return null;
  if (description !== undefined && description !== null && typeof description !== "string")
    return null;
  if (prompt !== undefined && prompt !== null && !text(prompt)) return null;
  return {
    id,
    label,
    ...(typeof description === "string" ? { description } : {}),
    ...(typeof prompt === "string" ? { prompt } : {}),
  };
}

/** The question an `ask` call put, read from its arguments for the
    transcript. Only its shape is read; the node decided whether it was
    valid when it filed it. */
export function parseQuestion(value: unknown): Question | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  if (
    !only(value, [
      "prompt",
      "options",
      "multi_select",
      "allow_free_text",
      "optional",
      "recommended_order",
    ])
  )
    return null;
  const { prompt, options, multi_select, allow_free_text, optional, recommended_order } =
    value as Record<string, unknown>;
  if (!text(prompt)) return null;
  if (options !== undefined && !Array.isArray(options)) return null;
  if (!flag(multi_select) || !flag(allow_free_text) || !flag(optional)) return null;
  const parsed = (options ?? []).map(option);
  if (parsed.some((entry) => entry === null)) return null;
  if (
    recommended_order !== undefined &&
    recommended_order !== null &&
    !(Array.isArray(recommended_order) && recommended_order.every(text))
  )
    return null;
  return {
    prompt,
    options: parsed as QuestionOption[],
    multi_select: multi_select === true,
    allow_free_text: allow_free_text === true,
    optional: optional === true,
    ...(Array.isArray(recommended_order) ? { recommended_order } : {}),
  };
}

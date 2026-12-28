import { expect, it } from "vitest";

import { enterAsks } from "../src/ui/lib/sendKey";

const press = (
  keys: Partial<Record<"metaKey" | "ctrlKey" | "shiftKey", boolean>> = {},
) => ({
  key: "Enter",
  metaKey: false,
  ctrlKey: false,
  shiftKey: false,
  nativeEvent: { isComposing: false },
  ...keys,
});

it("leaves sending to the field, and says what else Enter asks for", () => {
  expect(enterAsks(press(), "enter")).toBeNull();
  expect(enterAsks(press({ shiftKey: true }), "enter")).toBeNull();
  expect(enterAsks(press({ metaKey: true }), "enter")).toBe("other");

  expect(enterAsks(press(), "mod")).toBe("line");
  expect(enterAsks(press({ shiftKey: true }), "mod")).toBeNull();
  expect(enterAsks(press({ ctrlKey: true }), "mod")).toBeNull();
  expect(enterAsks(press({ metaKey: true, shiftKey: true }), "mod")).toBe("other");
});

it("keeps out of text still being composed", () => {
  const composing = { ...press(), nativeEvent: { isComposing: true } };
  expect(enterAsks(composing, "mod")).toBeNull();
});

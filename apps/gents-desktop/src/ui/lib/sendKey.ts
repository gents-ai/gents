import type { KeyboardEvent, RefObject } from "react";
import type { ComposerHandle } from "@gents/ui/conversation";
import { isEnter } from "@/ui/screens/shortcutKeys";

/** The key that sends a message: Enter, with Shift+Enter for a new line, or
    Enter with the command key, which leaves Enter for new lines. */
export type SendKey = "enter" | "mod";

type Pressed = Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "shiftKey"> & {
  nativeEvent: Pick<globalThis.KeyboardEvent, "isComposing" | "keyCode">;
};

/** What Enter asks for beside sending, which the field does itself: a new
    line, or the message sent the other way (steered rather than queued, or
    the reverse). */
export function enterAsks(event: Pressed, sendKey: SendKey): "line" | "other" | null {
  if (!isEnter(event)) return null;
  const mod = event.metaKey || event.ctrlKey;
  if (sendKey === "enter") return mod && !event.shiftKey ? "other" : null;
  if (mod) return event.shiftKey ? "other" : null;
  return event.shiftKey ? null : "line";
}

/** Starts a new line where Enter does, and says whether it did. */
export function startsLine(
  event: KeyboardEvent<HTMLElement>,
  sendKey: SendKey,
  field: RefObject<ComposerHandle | null>,
) {
  if (event.defaultPrevented || enterAsks(event, sendKey) !== "line") return false;
  event.preventDefault();
  field.current?.insertText("\n");
  return true;
}

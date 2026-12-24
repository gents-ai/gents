import { useRef, type KeyboardEvent, type MouseEvent, type PointerEvent } from "react";
import {
  acceptsPress,
  sameTurn,
  type composerAction,
  type TurnIdentity,
} from "../../../hooks/turnControl";

type Action = ReturnType<typeof composerAction>;
type Press = { button: HTMLButtonElement; action: Action; owner: TurnIdentity | null };

// RichComposer reuses the button element across turns. Keep the press with the
// action it started on without remounting the editor or losing its selection.
export function useComposerPress(
  owner: TurnIdentity | null,
  action: Action,
  label: string,
) {
  const press = useRef<Press | null>(null);
  function start(target: EventTarget) {
    const button = target instanceof Element && target.closest("button");
    press.current =
      button && button.getAttribute("aria-label") === label
        ? { button, action, owner }
        : null;
  }
  return {
    onPointerDownCapture(event: PointerEvent) {
      start(event.target);
    },
    onPointerCancelCapture() {
      press.current = null;
    },
    onKeyDownCapture(event: KeyboardEvent) {
      if (
        !(event.target instanceof HTMLButtonElement) ||
        event.target.getAttribute("aria-label") !== label ||
        (event.key !== "Enter" && event.key !== " ")
      )
        return;
      if (!acceptsPress(action, action, true, event.repeat)) {
        event.preventDefault();
        return;
      }
      start(event.target);
    },
    onClickCapture(event: MouseEvent) {
      const down = press.current;
      press.current = null;
      if (
        !down ||
        !(event.target instanceof Node) ||
        !down.button.contains(event.target)
      )
        return;
      const sameOwner =
        owner && down.owner ? sameTurn(owner, down.owner) : owner === down.owner;
      if (!acceptsPress(down.action, action, sameOwner, false)) {
        event.preventDefault();
        event.stopPropagation();
      }
    },
  };
}

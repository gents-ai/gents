import { useEffect, useRef } from "react";

type BackHistory = { canBack: boolean; back: () => void };

/* what closes on Escape: dialogs, and the popups of popovers, menus, selects
   and comboboxes (a list inline in a page is not one) */
const ESCAPE_CLOSES = [
  '[role="dialog"]',
  '[role="alertdialog"]',
  '[data-slot="popover-content"]',
  '[data-slot="dropdown-menu-content"]',
  '[data-slot="dropdown-menu-sub-content"]',
  '[data-slot="context-menu-content"]',
  '[data-slot="select-content"]',
  '[data-slot="combobox-content"]',
].join(", ");

/** A system back (Android's gesture or button) closes what is open first,
    then goes back a screen. Answers whether the app took it; at the first
    screen it doesn't, and the system does what it does for any other app. */
export function systemBack(doc: Document, history: BackHistory): boolean {
  /* a native modal answers only a real Escape key, so it is closed directly */
  const modal = doc.querySelector<HTMLDialogElement>("dialog[open]");
  if (modal) {
    modal.close();
    return true;
  }
  const popup = doc.querySelector(ESCAPE_CLOSES);
  if (popup) {
    (doc.activeElement ?? popup).dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
    );
    return true;
  }
  if (history.canBack) {
    history.back();
    return true;
  }
  return false;
}

type BackHost = Window & { __gentsBack?: () => boolean };

/** Offers `systemBack` to the Android activity as `window.__gentsBack`. */
export function useSystemBack(enabled: boolean, history: BackHistory) {
  const current = useRef(history);
  useEffect(() => {
    current.current = history;
  });
  useEffect(() => {
    if (!enabled) return;
    const host = window as BackHost;
    host.__gentsBack = () => systemBack(document, current.current);
    return () => {
      delete host.__gentsBack;
    };
  }, [enabled]);
}

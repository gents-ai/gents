import { useEffect, useRef } from "react";

/* what the app's history offers a system back */
type BackHistory = { canBack: boolean; back: () => void };

/** A system back (Android's gesture or button): an open dialog or menu closes
    first, as Escape closes it, then the app goes back a screen. Answers
    whether the app took it; at the first screen it doesn't, and the system
    does what it does for any other app. */
export function systemBack(doc: Document, history: BackHistory): boolean {
  const open = doc.querySelector('[role="dialog"], [role="alertdialog"]');
  if (open) {
    (doc.activeElement ?? open).dispatchEvent(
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

/** Offers `systemBack` to the native shell as `window.__gentsBack`, which the
    Android activity calls before it falls back to its own back. */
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

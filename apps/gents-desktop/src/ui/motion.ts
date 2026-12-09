/** What the person chose: follow the system's reduced-motion setting, or
    always reduce motion. */
export type ReduceMotionPreference = "system" | "always";

export const REDUCED_MOTION_QUERY = "(prefers-reduced-motion: reduce)";

export const systemReducedMotion = (): boolean => {
  try {
    return matchMedia(REDUCED_MOTION_QUERY).matches;
  } catch {
    return false;
  }
};

export const resolveReducedMotion = (
  preference: ReduceMotionPreference,
  system: boolean,
): boolean => preference === "always" || system;

/* the root's data-reduce-motion drives the motion-reduce and motion-safe
   variants and the app-wide rule in App.css */
export function applyReducedMotion(preference: ReduceMotionPreference) {
  markReducedMotion(document, resolveReducedMotion(preference, systemReducedMotion()));
}

export function markReducedMotion(doc: Document, reduced: boolean) {
  if (reduced) doc.documentElement.dataset.reduceMotion = "";
  else delete doc.documentElement.dataset.reduceMotion;
}

/** Whether motion is reduced now, for code that animates outside CSS. */
export const reducedMotion = (): boolean =>
  document.documentElement.dataset.reduceMotion !== undefined || systemReducedMotion();

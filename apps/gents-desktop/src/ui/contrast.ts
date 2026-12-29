/** What the person chose: follow the system's contrast setting, or always
    draw with more. */
export type ContrastPreference = "system" | "more";

export const MORE_CONTRAST_QUERY = "(prefers-contrast: more)";

const systemMoreContrast = (): boolean => {
  try {
    return matchMedia(MORE_CONTRAST_QUERY).matches;
  } catch {
    return false;
  }
};

/* the root's data-contrast drives the rules in App.css */
export function applyContrast(preference: ContrastPreference) {
  const root = document.documentElement;
  if (preference === "more" || systemMoreContrast()) root.dataset.contrast = "more";
  else delete root.dataset.contrast;
}

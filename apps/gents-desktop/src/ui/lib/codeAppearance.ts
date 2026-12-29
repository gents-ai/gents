import type { Theme } from "@/ui/theme";

/* what code can be colored in, by its name in the highlighter: every theme
   both highlighters ship */
const LIGHT = {
  "pierre-light": "Default",
  "ayu-light": "Ayu Light",
  "catppuccin-latte": "Catppuccin Latte",
  "everforest-light": "Everforest Light",
  "github-light": "GitHub Light",
  "github-light-default": "GitHub Light Default",
  "github-light-high-contrast": "GitHub Light High Contrast",
  "gruvbox-light-hard": "Gruvbox Light Hard",
  "gruvbox-light-medium": "Gruvbox Light Medium",
  "gruvbox-light-soft": "Gruvbox Light Soft",
  "horizon-bright": "Horizon Bright",
  "kanagawa-lotus": "Kanagawa Lotus",
  "light-plus": "Light Plus",
  "material-theme-lighter": "Material Lighter",
  "min-light": "Min Light",
  "night-owl-light": "Night Owl Light",
  "one-light": "One Light",
  "rose-pine-dawn": "Rosé Pine Dawn",
  "slack-ochin": "Slack Ochin",
  "snazzy-light": "Snazzy Light",
  "solarized-light": "Solarized Light",
  "vitesse-light": "Vitesse Light",
} as const;
const DARK = {
  "pierre-dark": "Default",
  andromeeda: "Andromeeda",
  "aurora-x": "Aurora X",
  "ayu-dark": "Ayu Dark",
  "ayu-mirage": "Ayu Mirage",
  "catppuccin-frappe": "Catppuccin Frappé",
  "catppuccin-macchiato": "Catppuccin Macchiato",
  "catppuccin-mocha": "Catppuccin Mocha",
  "dark-plus": "Dark Plus",
  dracula: "Dracula",
  "dracula-soft": "Dracula Soft",
  "everforest-dark": "Everforest Dark",
  "github-dark": "GitHub Dark",
  "github-dark-default": "GitHub Dark Default",
  "github-dark-dimmed": "GitHub Dark Dimmed",
  "github-dark-high-contrast": "GitHub Dark High Contrast",
  "gruvbox-dark-hard": "Gruvbox Dark Hard",
  "gruvbox-dark-medium": "Gruvbox Dark Medium",
  "gruvbox-dark-soft": "Gruvbox Dark Soft",
  horizon: "Horizon",
  houston: "Houston",
  "kanagawa-dragon": "Kanagawa Dragon",
  "kanagawa-wave": "Kanagawa Wave",
  laserwave: "LaserWave",
  "material-theme": "Material",
  "material-theme-darker": "Material Darker",
  "material-theme-ocean": "Material Ocean",
  "material-theme-palenight": "Material Palenight",
  "min-dark": "Min Dark",
  monokai: "Monokai",
  "night-owl": "Night Owl",
  nord: "Nord",
  "one-dark-pro": "One Dark Pro",
  plastic: "Plastic",
  poimandres: "Poimandres",
  red: "Red",
  "rose-pine": "Rosé Pine",
  "rose-pine-moon": "Rosé Pine Moon",
  "slack-dark": "Slack Dark",
  "solarized-dark": "Solarized Dark",
  "synthwave-84": "Synthwave '84",
  "tokyo-night": "Tokyo Night",
  vesper: "Vesper",
  "vitesse-black": "Vitesse Black",
  "vitesse-dark": "Vitesse Dark",
} as const;

/** The colors code can be drawn in, for the app's light and dark themes. */
export const CODE_THEMES: Readonly<Record<Theme, Readonly<Record<string, string>>>> = {
  light: LIGHT,
  dark: DARK,
};

/** The ones chosen. A highlighter takes them as they are. */
export type CodeThemes = { light: keyof typeof LIGHT; dark: keyof typeof DARK };

export const DEFAULT_CODE_THEMES: CodeThemes = {
  light: "pierre-light",
  dark: "pierre-dark",
};

export function restoreCodeThemes(saved: unknown, defaults: CodeThemes): CodeThemes {
  const { light, dark } = (saved ?? {}) as Partial<CodeThemes>;
  const known = (theme: Theme, id = "") => Object.keys(CODE_THEMES[theme]).includes(id);
  return {
    ...defaults,
    ...(known("light", light) && { light }),
    ...(known("dark", dark) && { dark }),
  };
}

/** The text size of code, in pixels, before the app's zoom. */
export const CODE_SIZES = [11, 12, 13, 14, 16] as const;
export type CodeSize = (typeof CODE_SIZES)[number];
export const DEFAULT_CODE_SIZE: CodeSize = 12;

/* a chat's own code blocks follow the message's size until one is chosen
   (App.css), so the default marks nothing */
export function applyCodeSize(size: CodeSize) {
  const root = document.documentElement;
  if (size === DEFAULT_CODE_SIZE) {
    delete root.dataset.codeSize;
    root.style.removeProperty("--code-size");
  } else {
    root.dataset.codeSize = String(size);
    root.style.setProperty("--code-size", `${size}px`);
  }
}

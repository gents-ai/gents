import { lazy, Suspense, useState } from "react";
import type { ToolDiffLineView } from "@source-inc/gents-desktop-client";
import {
  Combobox,
  ComboboxContent,
  ComboboxEmpty,
  ComboboxInput,
  ComboboxItem,
  ComboboxList,
  ComboboxTrigger,
} from "@gents/ui/components/combobox";
import { CODE_THEMES } from "@/ui/lib/codeAppearance";
import { SEARCH_FIELD } from "@/ui/lib/textAssist";
import { preferences, usePreferences, useTheme } from "@/ui/preferences";
import type { Theme } from "@/ui/theme";
import { StackedRow } from "@/ui/screens/agent/rows";
import { ThemeToggle } from "./ThemeToggle";

/* the highlighter loads with the first code shown */
const InlineDiff = lazy(() => import("@/ui/screens/InlineDiff"));

const SAMPLE: ToolDiffLineView[] = (
  [
    ["context", "// Greets someone by name"],
    ["context", "function greet(name: string) {"],
    ["context", "  const times = 2;"],
    ["removed", '  return "Hello " + name;'],
    ["added", '  return "Hello! ".repeat(times);'],
    ["context", "}"],
  ] as const
).map(([kind, text], i) => ({ kind, text, lineNumber: i + 1 }));

/** The colors of code, chosen apart for the app's light and dark themes: the
    one the app is in now, until the other is switched to. */
export function CodeColors() {
  const followed = useTheme();
  const [switched, setSwitched] = useState<Theme | null>(null);
  const theme = switched ?? followed;
  const chosen = usePreferences((p) => p.codeThemes[theme]);
  const names = CODE_THEMES[theme];
  return (
    <StackedRow
      label="Colors"
      description="How files and changes are colored. Light and dark each have their own."
    >
      <div className="flex items-center gap-2">
        <Combobox
          key={theme}
          items={Object.keys(names)}
          value={chosen}
          itemToStringLabel={(id: string) => names[id]!}
          onValueChange={(id) => id && preferences.setCodeThemes({ [theme]: id })}
        >
          <ComboboxTrigger
            aria-label={`Colors in ${theme}: ${names[chosen]}`}
            className="flex h-9 min-w-0 flex-1 items-center gap-2 rounded-2xl border border-transparent bg-input/50 px-3 text-sm outline-none focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/30"
          >
            <span className="min-w-0 flex-1 truncate text-start">{names[chosen]}</span>
          </ComboboxTrigger>
          <ComboboxContent aria-label={`Colors in ${theme}`}>
            <ComboboxInput
              showTrigger={false}
              aria-label="Search colors"
              placeholder={`Search ${Object.keys(names).length} themes`}
              {...SEARCH_FIELD}
            />
            <ComboboxEmpty>No theme by that name.</ComboboxEmpty>
            <ComboboxList>
              {(id: string) => (
                <ComboboxItem key={id} value={id}>
                  {names[id]}
                </ComboboxItem>
              )}
            </ComboboxList>
          </ComboboxContent>
        </Combobox>
        <ThemeToggle
          label="Colors for"
          themes={["light", "dark"]}
          value={theme}
          onChange={setSwitched}
        />
      </div>
      {/* the kit draws what is inside in the theme named here */}
      <div
        aria-hidden
        inert
        data-context="app"
        data-theme={theme}
        className="min-h-32 rounded-lg border border-(--border) bg-(--bg) py-2 text-(--text)"
      >
        <Suspense>
          <InlineDiff path="greet.ts" lines={SAMPLE} theme={theme} />
        </Suspense>
      </div>
    </StackedRow>
  );
}

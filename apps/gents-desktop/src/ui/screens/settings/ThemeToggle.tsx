import { Monitor, Moon, Sun } from "lucide-react";
import { ToggleGroup, ToggleGroupItem } from "@gents/ui/components/toggle-group";
import type { ThemePreference } from "@/ui/theme";
import { Hint } from "@/ui/screens/Hint";

const THEMES = {
  system: { label: "System", icon: Monitor },
  light: { label: "Light", icon: Sun },
  dark: { label: "Dark", icon: Moon },
};

/** Themes side by side, the chosen one filled; the arrow keys move between
    them. */
export function ThemeToggle<T extends ThemePreference>({
  label,
  themes,
  value,
  onChange,
}: {
  label: string;
  themes: readonly T[];
  value: T;
  onChange: (theme: T) => void;
}) {
  return (
    <ToggleGroup
      aria-label={label}
      value={[value]}
      onValueChange={(next) => {
        const chosen = next[0] as T | undefined;
        if (chosen) onChange(chosen);
      }}
      className="shrink-0 gap-0.5 rounded-xl bg-muted/60 p-0.5"
    >
      {themes.map((theme) => {
        const { label, icon: Icon } = THEMES[theme];
        return (
          <Hint key={theme} label={label}>
            <ToggleGroupItem
              value={theme}
              aria-label={label}
              className="size-7 rounded-lg text-muted-foreground hover:bg-transparent hover:text-foreground aria-pressed:bg-background aria-pressed:text-foreground aria-pressed:shadow-sm"
            >
              <Icon className="size-4" />
            </ToggleGroupItem>
          </Hint>
        );
      })}
    </ToggleGroup>
  );
}

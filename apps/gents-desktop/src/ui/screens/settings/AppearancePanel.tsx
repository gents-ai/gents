import type { ReduceMotionPreference } from "@/motion";
import type { ThemePreference } from "@/theme";
import type { SidebarMode } from "@/preferences";
import {
  preferences,
  useReduceMotionPreference,
  useSidebarMode,
  useThemePreference,
} from "@/preferences";
import { Monitor, Moon, Sun } from "lucide-react";
import { ToggleGroup, ToggleGroupItem } from "@gents/ui/components/toggle-group";
import { Button } from "@gents/ui/components/button";
import { openCustomizeNav } from "@/app/CustomizeNav";
import { SIDEBAR_MODES } from "@/app/sidebarModes";
import { sidebar } from "@/app/sidebarChange";
import { Hint } from "../Hint";
import { ChoiceRow } from "../agent/editors";
import { Group, Row } from "../agent/rows";

const THEMES: { value: ThemePreference; label: string; icon: typeof Sun }[] = [
  { value: "system", label: "System", icon: Monitor },
  { value: "light", label: "Light", icon: Sun },
  { value: "dark", label: "Dark", icon: Moon },
];

/* the three themes side by side, the chosen one filled; the arrow keys
   move between them */
function ThemeChoice({ value }: { value: ThemePreference }) {
  return (
    <ToggleGroup
      aria-label="Theme"
      value={[value]}
      onValueChange={(next) => {
        const chosen = next[0] as ThemePreference | undefined;
        if (chosen) preferences.setTheme(chosen);
      }}
      className="shrink-0 gap-0.5 rounded-xl bg-muted/60 p-0.5"
    >
      {THEMES.map(({ value: theme, label, icon: Icon }) => (
        <Hint key={theme} label={label}>
          <ToggleGroupItem
            value={theme}
            aria-label={label}
            className="size-7 rounded-lg text-muted-foreground hover:bg-transparent hover:text-foreground aria-pressed:bg-background aria-pressed:text-foreground aria-pressed:shadow-sm"
          >
            <Icon className="size-4" />
          </ToggleGroupItem>
        </Hint>
      ))}
    </ToggleGroup>
  );
}

export function AppearancePanel() {
  const theme = useThemePreference();
  const reduceMotion = useReduceMotionPreference();
  const sidebarShown = useSidebarMode();
  return (
    <div>
      <Group>
        <Row
          label="Theme"
          description="Follow the system, or always light or dark, for every window of the app."
        >
          <ThemeChoice value={theme} />
        </Row>
        <ChoiceRow
          id="settings-reduce-motion"
          label="Reduce motion"
          description="Cut animations and smooth scrolling, always or when the system asks."
          value={reduceMotion}
          onChange={(v) => preferences.setReduceMotion(v as ReduceMotionPreference)}
          items={[
            { value: "system", label: "Match system" },
            { value: "always", label: "Always reduce" },
          ]}
        />
      </Group>
      <Group title="Sidebar">
        <ChoiceRow
          id="settings-nav"
          label="Sidebar"
          description="How the sidebar shows on a wide window."
          value={sidebarShown}
          onChange={(v) => sidebar.setMode(v as SidebarMode)}
          items={SIDEBAR_MODES}
        />
        <Row
          label="Sidebar items"
          description="Reorder the sidebar's items, hide them, or add pages of the node to it."
        >
          <Button variant="outline" size="sm" onClick={openCustomizeNav}>
            Customize…
          </Button>
        </Row>
      </Group>
    </div>
  );
}

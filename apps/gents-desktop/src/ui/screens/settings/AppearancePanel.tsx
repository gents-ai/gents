import type { ContrastPreference } from "@/ui/contrast";
import type { ReduceMotionPreference } from "@/ui/motion";
import type { SidebarMode } from "@/ui/preferences";
import {
  preferences,
  usePreferences,
  useReduceMotionPreference,
  useSidebarMode,
  useThemePreference,
  useZoomLevel,
} from "@/ui/preferences";
import { stepZoom, type ZoomAction } from "@/ui/lib/zoom";
import { CODE_SIZES, DEFAULT_CODE_SIZE, type CodeSize } from "@/ui/lib/codeAppearance";
import { inNativeShell } from "@/lib/nativeShell";
import { Minus, Plus } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import { openCustomizeNav } from "@/ui/app/CustomizeNav";
import { SIDEBAR_MODES } from "@/ui/app/sidebarModes";
import { sidebar } from "@/ui/app/sidebarChange";
import type { ChatWidth } from "@/ui/lib/chatAppearance";
import type { TimeFormat } from "@/ui/lib/times";
import { ChoiceRow, SwitchRow } from "@/ui/screens/agent/editors";
import { Group, Row } from "@/ui/screens/agent/rows";
import { CodeColors } from "./CodeColors";
import { ThemeToggle } from "./ThemeToggle";

/* the zoom the keys set, a step down or up from it, and back to actual
   size */
function ZoomRow() {
  const zoom = useZoomLevel();
  const button = (action: ZoomAction) => ({
    disabled: stepZoom(zoom, action) === zoom,
    onClick: () => preferences.zoom(action),
  });
  return (
    <Row label="Zoom" description="Size of text and controls in every window.">
      <div className="flex shrink-0 items-center gap-2">
        <span className="text-sm text-muted-foreground tabular-nums">
          {Math.round(zoom * 100)}%
        </span>
        <Button
          variant="outline"
          size="icon-sm"
          aria-label="Zoom out"
          {...button("out")}
        >
          <Minus />
        </Button>
        <Button variant="outline" size="icon-sm" aria-label="Zoom in" {...button("in")}>
          <Plus />
        </Button>
        <Button variant="outline" size="sm" {...button("reset")}>
          Reset
        </Button>
      </div>
    </Row>
  );
}

export function AppearancePanel() {
  const theme = useThemePreference();
  const contrast = usePreferences((p) => p.contrast);
  const reduceMotion = useReduceMotionPreference();
  const sidebarShown = useSidebarMode();
  const codeSize = usePreferences((p) => p.codeSize);
  const wrapCode = usePreferences((p) => p.wrapCode);
  const chatWidth = usePreferences((p) => p.chatWidth);
  const timeFormat = usePreferences((p) => p.timeFormat);
  return (
    <div>
      <Group>
        <Row
          label="Theme"
          description="Follow the system, or always light or dark, for every window of the app."
        >
          <ThemeToggle
            label="Theme"
            themes={["system", "light", "dark"]}
            value={theme}
            onChange={preferences.setTheme}
          />
        </Row>
        <ChoiceRow
          id="settings-contrast"
          label="Contrast"
          description="Stronger text and borders, always or when the system asks."
          value={contrast}
          onChange={(v) => preferences.setContrast(v as ContrastPreference)}
          items={[
            { value: "system", label: "Match system" },
            { value: "more", label: "More" },
          ]}
        />
        {inNativeShell() && <ZoomRow />}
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
        <ChoiceRow
          id="settings-time-format"
          label="Time format"
          description="How times of day are written."
          value={timeFormat}
          onChange={(v) => preferences.setTimeFormat(v as TimeFormat)}
          items={[
            { value: "system", label: "Match system" },
            { value: "12", label: "12-hour (3:05 PM)" },
            { value: "24", label: "24-hour (15:05)" },
          ]}
        />
        <ChoiceRow
          id="settings-chat-width"
          label="Chat width"
          description="How wide a session's messages get in a large window."
          value={chatWidth}
          onChange={(v) => preferences.setChatWidth(v as ChatWidth)}
          items={[
            { value: "narrow", label: "Narrow" },
            { value: "standard", label: "Standard" },
            { value: "wide", label: "Wide" },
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
      <Group title="Code">
        <CodeColors />
        <ChoiceRow
          id="settings-code-size"
          label="Text size"
          description="Text in changes and in a chat's code blocks."
          value={String(codeSize)}
          onChange={(v) => preferences.setCodeSize(Number(v) as CodeSize)}
          items={CODE_SIZES.map((size) => ({
            value: String(size),
            label: size === DEFAULT_CODE_SIZE ? `${size} px (default)` : `${size} px`,
          }))}
        />
        <SwitchRow
          id="settings-wrap-code"
          label="Wrap code blocks"
          description="Wrap long lines in a reply's code instead of scrolling sideways."
          checked={wrapCode}
          onChange={preferences.setWrapCode}
        />
      </Group>
    </div>
  );
}

import type { ReduceMotionPreference } from "@/motion";
import type { ThemePreference } from "@/theme";
import { useEffect, useRef, useState } from "react";
import {
  inNativeShell,
  productTelemetryStatus,
  setProductTelemetry,
  type ProductTelemetryStatus,
} from "../../../lib/nativeShell";
import type { FollowUp, SentTurnPlacement, SidebarMode } from "@/preferences";
import {
  preferences,
  useFollowUp,
  useReduceMotionPreference,
  useSidebarMode,
  useSentTurnPlacement,
  useThemePreference,
  useZoomLevel,
} from "@/preferences";
import { stepZoom, type ZoomAction } from "@/lib/zoom";
import { MOD } from "../Shortcuts";
import { Minus, Monitor, Moon, Plus, Sun } from "lucide-react";
import { ToggleGroup, ToggleGroupItem } from "@gents/ui/components/toggle-group";
import { Hint } from "../Hint";
import { Button } from "@gents/ui/components/button";
import { openCustomizeNav } from "@/app/CustomizeNav";
import { SIDEBAR_MODES } from "@/app/sidebarModes";
import { sidebar } from "@/app/sidebarChange";
import { ChoiceRow } from "../agent/editors";
import { Group, Row } from "../agent/rows";
import { NodesGroup } from "./NodesGroup";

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

export function GeneralPanel() {
  const theme = useThemePreference();
  const reduceMotion = useReduceMotionPreference();
  const sidebarShown = useSidebarMode();
  const sentTurn = useSentTurnPlacement();
  const followUp = useFollowUp();
  const [usageTelemetry, setUsageTelemetry] = useState<ProductTelemetryStatus | null>(
    null,
  );
  const [telemetryUnread, setTelemetryUnread] = useState(false);
  const [telemetryUnsaved, setTelemetryUnsaved] = useState(false);
  const [telemetrySaving, setTelemetrySaving] = useState(false);
  const telemetryPending = useRef(false);
  useEffect(() => {
    void productTelemetryStatus()
      .then(setUsageTelemetry)
      .catch(() => setTelemetryUnread(true));
  }, []);
  return (
    <div>
      <Group title="Appearance">
        <Row
          label="Theme"
          description="Follow the system, or always light or dark, for every window of the app."
        >
          <ThemeChoice value={theme} />
        </Row>
        {inNativeShell() && <ZoomRow />}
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
      <NodesGroup />
      <Group title="Privacy">
        {usageTelemetry?.configured || usageTelemetry?.enabled ? (
          <ChoiceRow
            id="settings-usage-telemetry"
            label="Usage telemetry"
            description={
              usageTelemetry.configured
                ? "Share app opens with the configured analytics service on the next launch. Your network address is visible to that service."
                : "Usage telemetry is not configured. You can still turn off the saved preference."
            }
            value={usageTelemetry.enabled ? "on" : "off"}
            disabled={telemetrySaving}
            error={
              telemetryUnsaved
                ? "Couldn't save the change. It may not last after a restart."
                : undefined
            }
            onChange={(value) => {
              if (
                telemetryPending.current ||
                (value === "on" && !usageTelemetry.configured)
              )
                return;
              telemetryPending.current = true;
              setTelemetrySaving(true);
              setTelemetryUnsaved(false);
              void setProductTelemetry(value === "on")
                .then(setUsageTelemetry)
                .catch(async () => {
                  setTelemetryUnsaved(true);
                  try {
                    setUsageTelemetry(await productTelemetryStatus());
                  } catch {}
                })
                .finally(() => {
                  telemetryPending.current = false;
                  setTelemetrySaving(false);
                });
            }}
            items={[
              { value: "off", label: "Off" },
              { value: "on", label: "On" },
            ]}
          />
        ) : (
          <Row
            label="Usage telemetry"
            description={
              usageTelemetry
                ? "Not set up in this build, so nothing is sent."
                : telemetryUnread
                  ? "Couldn't read this setting."
                  : "Checking…"
            }
          />
        )}
      </Group>
      <Group title="Sessions">
        <ChoiceRow
          id="settings-sent-turn"
          label="After sending"
          description="Where the transcript goes while a reply fills in."
          value={sentTurn}
          onChange={(v) => preferences.setSentTurn(v as SentTurnPlacement)}
          items={[
            { value: "follow", label: "Follow the reply" },
            { value: "anchor", label: "Keep my message at the top" },
          ]}
        />
        <ChoiceRow
          id="settings-follow-up"
          label="Follow-up behavior"
          description={
            <>
              What a message sent while the agent works does.
              <br />
              {MOD}↵ sends one message the other way.
            </>
          }
          value={followUp}
          onChange={(v) => preferences.setFollowUp(v as FollowUp)}
          items={[
            { value: "steer", label: "Steer the running turn" },
            { value: "queue", label: "Queue for after it" },
          ]}
        />
      </Group>
    </div>
  );
}

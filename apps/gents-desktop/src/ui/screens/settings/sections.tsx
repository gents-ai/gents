import { useMemo, type ComponentType } from "react";
import {
  Bell,
  FlaskConical,
  Keyboard,
  Palette,
  SlidersHorizontal,
  Wrench,
} from "lucide-react";
import type { FlagId } from "@/ui/lib/flags";
import { flag, isOn, usePreferences } from "@/ui/preferences";
import { AppearancePanel } from "./AppearancePanel";
import { DeveloperPanel } from "./DeveloperPanel";
import { ExperimentalPanel } from "./ExperimentalPanel";
import { GeneralPanel } from "./GeneralPanel";
import { NotificationsGroup } from "./NotificationsGroup";
import { ShortcutsPanel } from "./ShortcutsPanel";

export type SettingsSection = {
  id: string;
  group: string;
  label: string;
  icon: ComponentType<{ className?: string }>;
  Panel: ComponentType;
  /** shown only while this experimental feature is on */
  flag?: FlagId;
};

/* the app's own settings, as the person sees them: what applies on this
   computer, not a node's configuration, which stays on its Node page */
export const SETTINGS_SECTIONS: SettingsSection[] = [
  {
    group: "App",
    id: "general",
    label: "General",
    icon: SlidersHorizontal,
    Panel: GeneralPanel,
  },
  {
    group: "App",
    id: "appearance",
    label: "Appearance",
    icon: Palette,
    Panel: AppearancePanel,
  },
  {
    group: "App",
    id: "shortcuts",
    label: "Keyboard shortcuts",
    icon: Keyboard,
    Panel: ShortcutsPanel,
  },
  {
    group: "App",
    id: "notifications",
    label: "Notifications",
    icon: Bell,
    Panel: NotificationsGroup,
  },
  {
    group: "App",
    id: "developer",
    label: "Developer",
    icon: Wrench,
    Panel: DeveloperPanel,
  },
  {
    group: "App",
    id: "experimental",
    label: "Experimental features",
    icon: FlaskConical,
    Panel: ExperimentalPanel,
  },
];

export const DEFAULT_SETTINGS_SECTION = SETTINGS_SECTIONS[0]!.id;

const sectionsWhere = (on: (id: FlagId) => boolean) =>
  SETTINGS_SECTIONS.filter((s) => !s.flag || on(s.flag));

/** The sections shown now: those behind an experimental feature only while
    it is on. */
export function useSettingsSections() {
  const flags = usePreferences((p) => p.flags);
  return useMemo(() => sectionsWhere((id) => isOn(flags, id)), [flags]);
}

/** `useSettingsSections` outside React, as of now. */
export const shownSettingsSections = () => sectionsWhere(flag);

import type { CommandGroup } from "@/ui/commands/commands";
import { isMacTauriShell } from "@/lib/shellPlatform";
import { sendKeyChosen } from "@/ui/preferences";
import { IS_MAC, MOD, otherWayKeys } from "./shortcutKeys";

export const COMMAND_GROUPS: CommandGroup[] = [
  "Pages",
  "Nodes",
  "Panel",
  "Session",
  "Help",
];

type FixedKeys = { title: string; rows: [keys: string, does: string][] };

/** Keys handled where they apply, or by the window itself, rather than as
    commands: named so a list of the app's keys is whole, and not to be
    changed. */
export const fixedKeys = (): FixedKeys[] => [
  {
    title: "Composer",
    rows: [
      [otherWayKeys(sendKeyChosen()), "Send a follow-up the other way: steer or queue"],
    ],
  },
  {
    title: "Finding and history",
    rows: [
      [`${MOD}F`, "Find in the session"],
      [IS_MAC ? "⌘G / ⇧⌘G" : "F3 / Shift+F3", "Next / previous match"],
      [IS_MAC ? "⌘[ / ⌘]" : "Alt+← / Alt+→", "Back / forward"],
    ],
  },
  ...(isMacTauriShell()
    ? [
        {
          title: "Window",
          rows: [
            ["⌘T", "New tab"],
            ["⇧⌘N", "New window"],
            ["⌘W", "Close tab or window"],
            ["⌃Tab / ⌃⇧Tab", "Next / previous tab"],
          ] satisfies [string, string][],
        },
      ]
    : []),
];

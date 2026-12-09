import { useEffect, useRef, useState } from "react";
import { menuBarShown, setMenuBarShown } from "../../../lib/nativeShell";
import { isMacTauriShell } from "../../../lib/shellPlatform";
import { SwitchRow } from "../agent/editors";
import { Group } from "../agent/rows";

/** How the desktop app itself behaves, where the shell offers it: only the
    macOS shell keeps a menu bar icon the person can do without, since the
    Dock brings the window back. */
export function DesktopAppGroup() {
  if (!isMacTauriShell()) return null;
  return (
    <Group title="Desktop app">
      <MenuBarRow />
    </Group>
  );
}

function MenuBarRow() {
  const [shown, setShown] = useState<boolean | null>(null);
  const [problem, setProblem] = useState<"unread" | "unsaved" | null>(null);
  const saving = useRef(false);
  useEffect(() => {
    let live = true;
    void menuBarShown()
      .then((now) => live && setShown(now))
      .catch(() => live && setProblem("unread"));
    return () => {
      live = false;
    };
  }, []);
  return (
    <SwitchRow
      id="settings-menu-bar"
      label="Show in menu bar"
      description="Keep the Gents icon in the menu bar."
      checked={shown ?? true}
      disabled={shown === null}
      error={
        problem === "unread"
          ? "Couldn't read this setting."
          : problem === "unsaved"
            ? "Couldn't change this setting."
            : undefined
      }
      onChange={(next) => {
        if (saving.current) return;
        saving.current = true;
        setShown(next);
        setProblem(null);
        void setMenuBarShown(next)
          .catch(() => {
            setShown(!next);
            setProblem("unsaved");
          })
          .finally(() => {
            saving.current = false;
          });
      }}
    />
  );
}

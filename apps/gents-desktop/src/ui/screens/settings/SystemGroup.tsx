import { useEffect, useRef, useState } from "react";
import {
  menuBarShown,
  runOnStartup,
  setMenuBarShown,
  setRunOnStartup,
} from "@/lib/nativeShell";
import { isDesktopTauriShell, isMacTauriShell } from "@/lib/shellPlatform";
import { useT, type MessageId } from "@/ui/lib/i18n";
import { preferences, usePreferences } from "@/ui/preferences";
import { SwitchRow } from "@/ui/screens/agent/editors";
import { Group } from "@/ui/screens/agent/rows";

/** How the app sits in the system, in the desktop shells. Only the macOS
    shell keeps a menu bar icon the person can do without, since the Dock
    brings the window back; only the shipped app can start at sign-in. */
export function SystemGroup() {
  const mac = isMacTauriShell();
  if (!mac && !isDesktopTauriShell()) return null;
  return <SystemRows mac={mac} />;
}

function SystemRows({ mac }: { mac: boolean }) {
  const t = useT();
  const startup = useShellSwitch(runOnStartup, setRunOnStartup);
  const startupOffered = startup.value != null || startup.problem === "unread";
  if (!mac && !startupOffered) return null;
  return (
    <Group title={t("settings.general.system")}>
      {mac && <MenuBarRow />}
      {mac && <KeepAwakeRow />}
      {startupOffered && (
        <SwitchRow
          id="settings-run-on-startup"
          label={t("settings.general.runOnStartup")}
          description={t("settings.general.runOnStartup.description")}
          checked={startup.value ?? false}
          disabled={startup.value == null}
          error={startup.problem ? t(PROBLEMS[startup.problem]) : undefined}
          onChange={startup.change}
        />
      )}
    </Group>
  );
}

function KeepAwakeRow() {
  const t = useT();
  const on = usePreferences((p) => p.keepAwake);
  return (
    <SwitchRow
      id="settings-keep-awake"
      label={t("settings.general.keepAwake")}
      description={t("settings.general.keepAwake.description")}
      checked={on}
      onChange={preferences.setKeepAwake}
    />
  );
}

function MenuBarRow() {
  const t = useT();
  const shown = useShellSwitch(menuBarShown, setMenuBarShown);
  return (
    <SwitchRow
      id="settings-menu-bar"
      label={t("settings.general.menuBar")}
      description={t("settings.general.menuBar.description")}
      checked={shown.value ?? true}
      disabled={shown.value == null}
      error={shown.problem ? t(PROBLEMS[shown.problem]) : undefined}
      onChange={shown.change}
    />
  );
}

const PROBLEMS = {
  unread: "settings.unread",
  unsaved: "settings.unsaved",
} as const satisfies Record<string, MessageId>;
type Problem = keyof typeof PROBLEMS | null;

/** A switch the shell keeps: read once, changed at once, and put back when
    the change fails. `value` is undefined until read and null where the
    shell offers no such setting. */
function useShellSwitch(
  read: () => Promise<boolean | null>,
  write: (on: boolean) => Promise<void>,
) {
  const [value, setValue] = useState<boolean | null | undefined>(undefined);
  const [problem, setProblem] = useState<Problem>(null);
  const saving = useRef(false);
  useEffect(() => {
    let live = true;
    void read()
      .then((now) => live && setValue(now))
      .catch(() => live && setProblem("unread"));
    return () => {
      live = false;
    };
  }, [read]);
  const change = (next: boolean) => {
    if (saving.current) return;
    saving.current = true;
    setValue(next);
    setProblem(null);
    void write(next)
      .catch(() => {
        setValue(!next);
        setProblem("unsaved");
      })
      .finally(() => {
        saving.current = false;
      });
  };
  return { value, problem, change };
}

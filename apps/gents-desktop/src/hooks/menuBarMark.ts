import { setMenuBarStatus, windowLabel, type MenuBarStatus } from "../lib/nativeShell";
import { isMacTauriShell } from "../lib/shellPlatform";
import { mailboxSeen } from "../ui/app/mailboxSeen";
import { seenMarks } from "../ui/app/sessionViews";
import { attentionCount, workingCount } from "../ui/lib/attention";
import type { FleetStore } from "./fleetStore";

export type MenuBarDeps = {
  /** the app has one menu bar icon, and the main window speaks for it */
  speaks: () => boolean;
  tell: (status: MenuBarStatus) => Promise<void>;
};

const defaults = (): MenuBarDeps => ({
  speaks: () => isMacTauriShell() && windowLabel() === "main",
  tell: (status) => setMenuBarStatus(status),
});

/** Keeps the menu bar icon and its menu told how many things wait on the
    person (`attentionCount`) and how many sessions are working, following
    the fleet and what this device has seen and opened. The icon hears only
    changes, and the first state, since a view reloading finds it as it was
    left; stopping clears it. */
export function markMenuBar(
  stores: { fleet: FleetStore },
  deps: MenuBarDeps = defaults(),
) {
  if (!deps.speaks()) return () => {};
  let told: MenuBarStatus | null = null;
  const send = (next: MenuBarStatus) => {
    told = next;
    void deps
      .tell(next)
      .catch((error: unknown) => console.warn("menu bar status not set", error));
  };
  const update = () => {
    const fleet = stores.fleet.getState();
    const next = { waiting: attentionCount(fleet), working: workingCount(fleet) };
    if (next.waiting !== told?.waiting || next.working !== told.working) send(next);
  };
  const stops = [
    stores.fleet.subscribe(update),
    seenMarks.follow(update),
    mailboxSeen.follow(update),
  ];
  update();
  return () => {
    for (const stop of stops) stop();
    if (told?.waiting || told?.working) send({ waiting: 0, working: 0 });
  };
}

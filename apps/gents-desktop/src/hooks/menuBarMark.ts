import { setMenuBarAttention, windowLabel } from "../lib/nativeShell";
import { isMacTauriShell } from "../lib/shellPlatform";
import { mailboxSeen } from "../ui/app/mailboxSeen";
import { seenMarks } from "../ui/app/sessionViews";
import { attentionLit } from "../ui/lib/attention";
import type { FleetStore } from "./fleetStore";

export type MenuBarDeps = {
  /** the app has one menu bar icon, and the main window speaks for it */
  speaks: () => boolean;
  mark: (lit: boolean) => Promise<void>;
};

const defaults = (): MenuBarDeps => ({
  speaks: () => isMacTauriShell() && windowLabel() === "main",
  mark: (lit) => setMenuBarAttention(lit),
});

/** Keeps the menu bar icon marked while something waits on the person
    (`attentionLit`), following the fleet and what this device has seen and
    opened. The icon hears only changes, and the first state, since a view
    reloading finds it as it was left; stopping clears it. */
export function markMenuBar(
  stores: { fleet: FleetStore },
  deps: MenuBarDeps = defaults(),
) {
  if (!deps.speaks()) return () => {};
  let lit: boolean | null = null;
  const send = (next: boolean) => {
    lit = next;
    void deps
      .mark(next)
      .catch((error: unknown) => console.warn("menu bar mark not set", error));
  };
  const update = () => {
    const next = attentionLit(stores.fleet.getState());
    if (next !== lit) send(next);
  };
  const stops = [
    stores.fleet.subscribe(update),
    seenMarks.follow(update),
    mailboxSeen.follow(update),
  ];
  update();
  return () => {
    for (const stop of stops) stop();
    if (lit) send(false);
  };
}

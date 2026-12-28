import { runtimeConnectionBlocksAdmission } from "@source-inc/gents-desktop-client";

import { keepAwake, windowLabel } from "@/lib/nativeShell";
import { isMacTauriShell } from "@/lib/shellPlatform";
import { stateOf } from "@/ui/lib/live";
import { followPreferences, keepAwakeChosen } from "@/ui/preferences";
import type { ClientStore } from "@/hooks/clientStore";
import { type FleetState, type FleetStore, nodeOf } from "@/hooks/fleetStore";

/** Whether an agent of this computer's own node is working. Work on another
    node goes on whether this computer sleeps or not. A node that stopped still
    lists its sessions as they were, so it must be connected too. */
function worksHere(fleet: FleetState, ownNodeDid: string | null) {
  const own = nodeOf(fleet, ownNodeDid);
  return (
    own !== null &&
    !runtimeConnectionBlocksAdmission(own.runtimeConnection) &&
    Object.values(fleet.sessions).some(
      (s) => s.nodeDid === own.nodeDid && stateOf(s.turnState) === "working",
    )
  );
}

/** How long after the last work ends this computer is still kept awake, so it
    doesn't sleep between one turn and the next. */
export const LET_GO_AFTER_MS = 60_000;

export type KeepAwakeDeps = {
  /** one window speaks for the app */
  speaks: () => boolean;
  tell: (on: boolean) => Promise<void>;
};

const defaults = (): KeepAwakeDeps => ({
  speaks: () => isMacTauriShell() && windowLabel() === "main",
  tell: keepAwake,
});

/** Keeps this computer awake while an agent on it works, unless the person
    turned that off. The shell hears the first state, since a view that reloads
    may have left it held, and then only changes. */
export function keepAwakeWhileWorking(
  stores: { fleet: FleetStore; client: ClientStore },
  deps: KeepAwakeDeps = defaults(),
) {
  if (!deps.speaks()) return () => {};
  let told: boolean | null = null;
  const send = (on: boolean) => {
    if (on === told) return;
    told = on;
    void deps
      .tell(on)
      .catch((error: unknown) => console.warn("keep awake not set", error));
  };
  let ending: ReturnType<typeof setTimeout> | undefined;
  const settle = (on: boolean) => {
    clearTimeout(ending);
    ending = undefined;
    send(on);
  };
  const update = () => {
    const own = stores.client.getState().snapshot?.bootstrap.initNodeDid ?? null;
    const chosen = keepAwakeChosen();
    const works = chosen && worksHere(stores.fleet.getState(), own);
    if (works || !chosen || !told) settle(works);
    else ending ??= setTimeout(() => settle(false), LET_GO_AFTER_MS);
  };
  const stops = [
    stores.fleet.subscribe(update),
    stores.client.subscribe(update),
    followPreferences(update),
  ];
  update();
  return () => {
    for (const stop of stops) stop();
    settle(false);
  };
}

import { createJSONStorage, persist } from "zustand/middleware";
import { createStore } from "zustand/vanilla";

import { shareUnchanged } from "../../hooks/fleetStore";
import { browserStorage } from "./storage";

/** A store every window of the app keeps its own copy of, saved whole under
    one localStorage key. A window hears another's save only afterwards, as a
    `storage` event, so its copy can be behind: a change applies to the copy
    caught up with what storage holds now (`join`, as for a save heard from
    another window), and a copy holding what storage lacks saves it back
    (`tla/SeenStoreWindows.tla`).

    Zustand rehydrates synchronously over this synchronous storage, so a
    change reads and saves within one task. External premise: a localStorage
    read returns every window's last save. Where a read lags, a save can drop
    another window's change until that window hears of it; what `join` keeps
    comes back then, what it overwrites does not. */
export function sharedStore<T extends object>(spec: {
  key: string;
  initial: () => T;
  restore: (stored: unknown) => T;
  /** this window's copy and what storage holds, as one */
  join: (own: T, stored: T) => T;
}) {
  let owed = false;
  const store = createStore<T>()(
    persist(spec.initial, {
      name: spec.key,
      version: 1,
      storage: createJSONStorage(() => browserStorage),
      merge: (stored, own) => {
        const saved = spec.restore(stored);
        const joined = spec.join(own, saved);
        owed = shareUnchanged(saved, joined) !== saved;
        /* what storage left unchanged keeps its identity here, so a save
           that changed nothing notifies no one */
        return shareUnchanged(own, joined);
      },
    }),
  );

  /* true when storage lacks part of the copy */
  const catchUp = () => {
    owed = false;
    void store.persist.rehydrate();
    return owed;
  };
  /* saves the copy as it is, notifying no one */
  const save = () => store.setState(store.getState(), true);

  if (typeof window !== "undefined")
    window.addEventListener("storage", (event) => {
      if (event.key === spec.key && catchUp()) save();
    });

  return {
    store,
    /** applies `change` to the copy caught up with storage, and saves it;
        a change that returns null saves only what storage lacks */
    change(change: (fresh: T) => Partial<T> | null) {
      const owes = catchUp();
      const next = change(store.getState());
      if (next) store.setState(next);
      else if (owes) save();
    },
    reset: () => store.setState(spec.initial(), true),
  };
}

/** A list several windows only add to, latest first, and what storage holds,
    as one (Lean `SeenMerge.openedJoin`): storage's list keeps its order, what
    only this copy holds follows it, and the first `kept` stay. */
export function joinList(
  own: readonly string[],
  stored: readonly string[],
  kept: number,
): string[] {
  const held = new Set(stored);
  return [...stored, ...own.filter((key) => !held.has(key))].slice(0, kept);
}

/** The earlier of two times, either missing. */
export const earliest = (a: string | null, b: string | null): string | null =>
  a === null ? b : b === null || Date.parse(a) <= Date.parse(b) ? a : b;

import { useStore } from "zustand";
import { createJSONStorage, persist } from "zustand/middleware";
import { createStore } from "zustand/vanilla";

import {
  emptyFilter,
  restoreSessionFilter,
  type SessionFilter,
} from "@/ui/lib/session-filter";
import { browserStorage } from "@/ui/lib/storage";

/** The side nav's recent sessions leave out sessions another session started:
    they belong to the work that started them, which shows them, and a few
    workers would fill the list. */
export const recentDefault: SessionFilter = {
  ...emptyFilter,
  sources: ["person", "task"],
};

export type ListViews = {
  sessionFilter: SessionFilter;
  /* the side nav's recent sessions narrow on their own */
  recentFilter: SessionFilter;
};

const initial = (): ListViews => ({
  sessionFilter: emptyFilter,
  recentFilter: recentDefault,
});

export function restoreListViews(stored: unknown): ListViews {
  const saved = (typeof stored === "object" && stored !== null ? stored : {}) as Record<
    string,
    unknown
  >;
  return {
    sessionFilter: restoreSessionFilter(saved.sessionFilter),
    recentFilter:
      saved.recentFilter === undefined
        ? recentDefault
        : restoreSessionFilter(saved.recentFilter),
  };
}

/** Version 2 leaves workers out of the recent sessions by default; a recent
    filter saved earlier that chose nothing about who started a session takes
    that default, and one that did is kept. */
export function migrateListViews(stored: unknown, version: number): unknown {
  if (version >= 2 || typeof stored !== "object" || stored === null) return stored;
  const saved = stored as Record<string, unknown>;
  const recent = restoreSessionFilter(saved.recentFilter);
  return recent.sources.length > 0
    ? saved
    : { ...saved, recentFilter: { ...recent, sources: recentDefault.sources } };
}

const store = createStore<ListViews>()(
  persist(initial, {
    name: "gents-list-views",
    version: 2,
    storage: createJSONStorage(() => browserStorage),
    migrate: migrateListViews,
    merge: (stored) => restoreListViews(stored),
  }),
);

export const listViews = {
  setSessionFilter(sessionFilter: SessionFilter) {
    store.setState({ sessionFilter });
  },

  setRecentFilter(recentFilter: SessionFilter) {
    store.setState({ recentFilter });
  },
};

export function useListViews<T>(select: (views: ListViews) => T): T {
  return useStore(store, select);
}

export const resetListViews = () => store.setState(initial(), true);

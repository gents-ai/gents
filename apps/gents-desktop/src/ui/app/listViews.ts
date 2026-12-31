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

/** the parts of the side nav that fold away under their title */
const NAV_FOLDS = ["pinned", "recent", "node-list"] as const;

export type NavFold = (typeof NAV_FOLDS)[number];

export type ListViews = {
  sessionFilter: SessionFilter;
  /* the side nav's recent sessions narrow on their own */
  recentFilter: SessionFilter;
  /** the parts of the side nav folded away */
  navFolded: NavFold[];
};

const initial = (): ListViews => ({
  sessionFilter: emptyFilter,
  recentFilter: recentDefault,
  navFolded: [],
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
    navFolded: NAV_FOLDS.filter(
      (fold) => Array.isArray(saved.navFolded) && saved.navFolded.includes(fold),
    ),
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

  foldNav(fold: NavFold, folded: boolean) {
    store.setState(({ navFolded }) => {
      const others = navFolded.filter((id) => id !== fold);
      return { navFolded: folded ? [...others, fold] : others };
    });
  },
};

export function useListViews<T>(select: (views: ListViews) => T): T {
  return useStore(store, select);
}

export const resetListViews = () => store.setState(initial(), true);

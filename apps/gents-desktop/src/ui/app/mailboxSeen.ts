import { createJSONStorage, persist } from "zustand/middleware";
import { createStore } from "zustand/vanilla";
import { useStore } from "zustand";
import type { MailboxItemView } from "@source-inc/gents-desktop-client";

import { browserStorage } from "@/lib/storage";
import { shareUnchanged } from "../../hooks/fleetStore";

/** The mailbox items opened on this device, in the order first opened, the
    latest first, and when it started keeping them. An item is new until it is
    opened here; one that arrived before `since` never counts as new. */
export type MailboxSeen = { opened: string[]; since: string | null };

const KEPT = 500;

const initial = (): MailboxSeen => ({ opened: [], since: null });

/* item ids are a node's own, so a key carries its node */
const keyOf = (item: Pick<MailboxItemView, "nodeDid" | "itemId">) =>
  `${item.nodeDid}:${item.itemId}`;

export function restoreMailboxSeen(stored: unknown): MailboxSeen {
  const saved = (typeof stored === "object" && stored !== null ? stored : {}) as Record<
    string,
    unknown
  >;
  const opened = Array.isArray(saved.opened) ? saved.opened : [];
  return {
    opened: opened
      .filter((key): key is string => typeof key === "string")
      .slice(0, KEPT),
    since: typeof saved.since === "string" ? saved.since : null,
  };
}

const KEY = "gents-mailbox-seen";

const store = createStore<MailboxSeen>()(
  persist(initial, {
    name: KEY,
    version: 1,
    storage: createJSONStorage(() => browserStorage),
    /* a write from another window that changed nothing notifies no one */
    merge: (stored, current) => shareUnchanged(current, restoreMailboxSeen(stored)),
  }),
);

/* every window keeps its own copy; an item opened in one is opened in all */
if (typeof window !== "undefined")
  window.addEventListener("storage", (event) => {
    if (event.key === KEY) void store.persist.rehydrate();
  });

export function isNewItem(
  item: Pick<MailboxItemView, "nodeDid" | "itemId" | "createdAt">,
  seen: MailboxSeen,
): boolean {
  if (seen.since === null || seen.opened.includes(keyOf(item))) return false;
  return Date.parse(item.createdAt) > Date.parse(seen.since);
}

export const useNewItem = (item: MailboxItemView) =>
  useStore(store, (state) => isNewItem(item, state));

export const mailboxSeen = {
  /** items already opened keep their place; none new writes nothing */
  open(items: readonly Pick<MailboxItemView, "nodeDid" | "itemId">[]) {
    const { opened } = store.getState();
    const added = items.map(keyOf).filter((key) => !opened.includes(key));
    if (!added.length) return;
    store.setState({ opened: [...new Set(added), ...opened].slice(0, KEPT) });
  },
  state: () => store.getState(),
  /** calls `then` each time what was opened, or since when, changes */
  follow: (then: () => void) => store.subscribe(then),
  /** the first call on a device sets when it started keeping them */
  start(now: string) {
    if (!store.getState().since) store.setState({ since: now });
  },
};

export const resetMailboxSeen = () => store.setState(initial(), true);

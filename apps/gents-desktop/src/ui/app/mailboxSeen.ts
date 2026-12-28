import { useStore } from "zustand";
import type { MailboxItemView } from "@source-inc/gents-desktop-client";

import { earliest, joinList, sharedStore } from "@/ui/lib/sharedStore";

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

/* every window keeps its own copy; an item opened in one is opened in all,
   and stays opened */
const shared = sharedStore<MailboxSeen>({
  key: "gents-mailbox-seen",
  initial,
  restore: restoreMailboxSeen,
  join: (own, stored) => ({
    opened: joinList(own.opened, stored.opened, KEPT),
    since: earliest(own.since, stored.since),
  }),
});
const { store } = shared;

/** Whether `item` was opened on this device. */
export const openedHere = (
  item: Pick<MailboxItemView, "nodeDid" | "itemId">,
  seen: MailboxSeen,
) => seen.opened.includes(keyOf(item));

export function isNewItem(
  item: Pick<MailboxItemView, "nodeDid" | "itemId" | "createdAt">,
  seen: MailboxSeen,
): boolean {
  if (seen.since === null || openedHere(item, seen)) return false;
  return Date.parse(item.createdAt) > Date.parse(seen.since);
}

export const useNewItem = (item: MailboxItemView) =>
  useStore(store, (state) => isNewItem(item, state));

export const mailboxSeen = {
  /** items already opened keep their place; none new writes nothing */
  open(items: readonly Pick<MailboxItemView, "nodeDid" | "itemId">[]) {
    shared.change(({ opened }) => {
      const added = items.map(keyOf).filter((key) => !opened.includes(key));
      return added.length
        ? { opened: [...new Set(added), ...opened].slice(0, KEPT) }
        : null;
    });
  },
  state: () => store.getState(),
  /** calls `then` each time what was opened, or since when, changes */
  follow: (then: () => void) => store.subscribe(then),
  /** the first call on a device sets when it started keeping them */
  start(now: string) {
    shared.change(({ since }) => (since ? null : { since: now }));
  },
};

export const resetMailboxSeen = shared.reset;

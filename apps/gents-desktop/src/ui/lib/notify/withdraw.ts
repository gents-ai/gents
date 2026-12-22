import type { FleetState, FleetStore, SessionKey } from "../../../hooks/fleetStore";
import { mailboxSeen, openedHere, type MailboxSeen } from "@/app/mailboxSeen";
import { seenMarks, type SeenMark } from "@/app/sessionViews";
import { questionOpen } from "@source-inc/gents-desktop-client";
import { notShown } from "./pace";

/** An item under the node that holds it; `question`: a core question put to
    this reader, read from the node's served questions rather than its
    mailbox. */
type Item = { nodeDid: string; itemId: string; question?: true };

/** What one line of a notice announces: a session's request that finished
    or failed, or a mailbox item or core question that arrived, under the node
    that holds it, made only once the fleet listed it open. `after`: the
    request is announced through another session that shows it (a worker's
    failure, under the session that started it). */
export type About =
  { session: SessionKey; request: string; after?: boolean } | { item: Item };

/** Whether a session request a notice announced was seen (Lean
    `NoticeWithdrawal.sessionSeen`): its mark is on that request and says it
    had ended, or the mark moved to another request since the post; for one
    announced through another session, only the latter. */
export const sessionSeen = (
  marked: boolean,
  same: boolean,
  done: boolean,
  moved: boolean,
  after: boolean,
) => marked && (same && !after ? done : moved);

/** Whether a node's mailbox says anything of its items (Lean
    `NoticeWithdrawal.mailboxListed`): its mailbox items, questions or
    sessions. */
export const mailboxListed = (
  nodeListed: boolean,
  refused: boolean,
  showsAnything: boolean,
) => nodeListed && !refused && showsAnything;

/** Whether the node is asked whether an item a notice announced was settled
    (Lean `NoticeWithdrawal.asksNode`): the item, listed open when its event
    was made, has left its node's mailbox while that is still listed. */
export const asksNode = (listed: boolean, stillOpen: boolean) => listed && !stillOpen;

/** Whether an item a notice announced was settled elsewhere (Lean
    `NoticeWithdrawal.itemSettled`): the node, asked, reported it answered,
    dismissed or expired, or a question answered or withdrawn. */
export const itemSettled = (listed: boolean, stillOpen: boolean, terminal: boolean) =>
  asksNode(listed, stillOpen) && terminal;

/** Whether an item a notice announced was seen (Lean
    `NoticeWithdrawal.itemSeen`): opened here, or settled anywhere. */
export const itemSeen = (opened: boolean, settled: boolean) => opened || settled;

/** A notice is withdrawn once everything it announces was seen (Lean
    `NoticeWithdrawal.withdraws`). */
export const withdraws = (seen: readonly boolean[]) =>
  seen.length > 0 && seen.every(Boolean);

/* the notices whose withdrawal this view waits on; the oldest go first past
   the cap, and stay in the system's list until the person dismisses them */
export const LEDGER_KEPT = 64;
/* the nodes' answers about items that left their mailbox, kept while asked */
const ANSWERS_KEPT = 256;

type Fleet = Pick<FleetState, "nodes" | "sessionsOf" | "mailboxOf" | "questionsOf">;

/** Asks the node that holds `item` whether it was answered, dismissed or
    expired, or for a question answered or withdrawn
    (`hooks/mailboxItemSettled.ts`); a missing or unreadable item is
    `false`, and a read that was not made or failed rejects. */
export type SettledAtNode = (item: Item) => Promise<boolean>;

export type WithdrawalDeps = {
  markOf: (session: SessionKey) => SeenMark | null;
  opened: () => MailboxSeen;
  fleet: () => Fleet;
  settledAtNode: SettledAtNode;
  /** calls `then` each time a mark, an opened item or the fleet changes;
      returns how to stop */
  follow: (then: () => void) => () => void;
  /** called when all announced events in `place` were seen and withdrawn */
  onWithdrawn?: (place: string) => void;
};

/** The app's marks, opened items and `fleet`, followed in every window: a
    look in another window arrives here as its `storage` event. */
export const withdrawalDefaults = (
  fleet: FleetStore,
  settledAtNode: SettledAtNode,
): WithdrawalDeps => ({
  markOf: seenMarks.of,
  opened: mailboxSeen.state,
  fleet: fleet.getState,
  settledAtNode,
  follow: (then) => {
    const stops = [
      seenMarks.follow(then),
      mailboxSeen.follow(then),
      fleet.subscribe(then),
    ];
    return () => stops.forEach((stop) => stop());
  },
});

/** What a post that settled reports: `false` when the system refused it,
    `"unanswered"` when it did not answer in time and may still show it, or
    else how to withdraw it where the platform can. */
export type Settled = false | "unanswered" | { withdraw?: () => Promise<void> };

/* a session request with the request its mark was on as the post started,
   or an item */
type Watched =
  | { session: SessionKey; request: string; after?: boolean; before: string | null }
  | { item: Item };

/* whether the item is listed open: a question while it has no answer and
   is not withdrawn, a mailbox item while its status is open */
const listedOpen = (fleet: Fleet, item: Item) => {
  if (item.question) {
    const question = fleet.questionsOf[item.nodeDid]?.find(
      (q) => q.questionId === item.itemId,
    );
    return question !== undefined && questionOpen(question);
  }
  return (
    fleet.mailboxOf[item.nodeDid]?.find((m) => m.itemId === item.itemId)?.status ===
    "open"
  );
};

/* a refused read empties the node's store before the refusal is reported */
const mailboxListedIn = (fleet: Fleet, nodeDid: string) => {
  const node = fleet.nodes[nodeDid];
  return mailboxListed(
    node !== undefined,
    node?.runtimeConnection === "refused",
    (fleet.mailboxOf[nodeDid]?.length ?? 0) > 0 ||
      (fleet.questionsOf[nodeDid]?.length ?? 0) > 0 ||
      (fleet.sessionsOf[nodeDid]?.length ?? 0) > 0,
  );
};

const itemKey = (item: Item) =>
  `${item.question ? "question" : "mailbox"}\u0000${item.nodeDid}\u0000${item.itemId}`;

/** The ledger of the notices this view delivered, each withdrawn once all
    it announces was seen (Lean `NoticeWithdrawal`, `tla/NoticeWithdrawal.tla`).
    `posting(place, announces)` is called as a post starts, and what it
    returns once the post settled. A post the system took retires what its
    place held; one that failed leaves it; one it did not answer in time
    retires it and is not kept, since it may yet show. No place is swept
    while a post under it is settling, and only the newest post the system
    took is kept, so a withdrawal never removes a notice that took its place.
    A sweep follows each settled post, so a notice seen while it was posted
    goes at once. An item that left a listed mailbox is asked about once
    each time it leaves, and again while a read answers nothing, and
    settles only on its node's word. */
export function createWithdrawals(deps: WithdrawalDeps) {
  const ledger = new Map<
    string,
    { watched: Watched[]; withdraw: () => Promise<void> }
  >();
  /* original baseline marks per place, kept even on platforms without
     withdrawal so a moved mark still counts a carried event as seen */
  const baselines = new Map<string, Watched[]>();
  /* by place, how many posts are settling, and the newest the system took
     or left unanswered meanwhile */
  const settling = new Map<string, { posts: number; newest: number }>();
  /* by item, the node's answer while the item is out of its mailbox, or
     the read still asking for it: each read its own, so a read made before
     the item came back never answers for one made after it left again */
  const answers = new Map<string, symbol | boolean>();
  let count = 0;
  let stopped = false;

  const watching = (about: About): Watched =>
    "session" in about
      ? { ...about, before: deps.markOf(about.session)?.request ?? null }
      : about;

  const liveItemKeys = () => {
    const keys = new Set<string>();
    for (const entry of ledger.values()) {
      for (const watched of entry.watched) {
        if ("item" in watched) keys.add(itemKey(watched.item));
      }
    }
    return keys;
  };

  const ask = (item: Item, key: string) => {
    const read = Symbol(key);
    answers.set(key, read);
    if (answers.size > ANSWERS_KEPT) {
      const pinned = liveItemKeys();
      for (const oldest of answers.keys()) {
        if (answers.size <= ANSWERS_KEPT) break;
        if (oldest === key || pinned.has(oldest)) continue;
        answers.delete(oldest);
      }
    }
    const asking = () => !stopped && answers.get(key) === read;
    deps.settledAtNode(item).then(
      (terminal) => {
        if (!asking()) return;
        answers.set(key, terminal);
        if (terminal) sweep();
      },
      /* a read that answered nothing is made again at the next sweep, as
         often as the fleet changes */
      () => {
        if (asking()) answers.delete(key);
      },
    );
  };

  /* what the node said of an item out of its mailbox, asking it once for
     each time the item leaves, and again after a read that answered
     nothing */
  const terminal = (watched: { item: Item }, fleet: Fleet) => {
    const key = itemKey(watched.item);
    const listed = mailboxListedIn(fleet, watched.item.nodeDid);
    const stillOpen = listedOpen(fleet, watched.item);
    if (!asksNode(listed, stillOpen)) answers.delete(key);
    else if (!answers.has(key)) ask(watched.item, key);
    return itemSettled(listed, stillOpen, answers.get(key) === true);
  };

  const isSeen = (watched: Watched, fleet: Fleet, opened: MailboxSeen) => {
    if ("item" in watched)
      return itemSeen(openedHere(watched.item, opened), terminal(watched, fleet));
    const mark = deps.markOf(watched.session);
    return sessionSeen(
      mark !== null,
      mark?.request === watched.request,
      mark?.done ?? false,
      (mark?.request ?? null) !== watched.before,
      watched.after ?? false,
    );
  };

  const sweep = () => {
    if (ledger.size === 0) return;
    const fleet = deps.fleet();
    const opened = deps.opened();
    for (const [place, entry] of [...ledger]) {
      if (settling.has(place)) continue;
      if (!withdraws(entry.watched.map((w) => isSeen(w, fleet, opened)))) continue;
      ledger.delete(place);
      baselines.delete(place);
      deps.onWithdrawn?.(place);
      void entry.withdraw().catch(notShown);
    }
  };
  const stopFollowing = deps.follow(sweep);

  const recordedFor = (about: About, place?: string | null): Watched | undefined => {
    if (!place) return undefined;
    const list = ledger.get(place)?.watched ?? baselines.get(place);
    if (!list) return undefined;
    return list.find((w) =>
      "item" in about
        ? "item" in w &&
          w.item.nodeDid === about.item.nodeDid &&
          w.item.itemId === about.item.itemId &&
          (w.item.question ?? false) === (about.item.question ?? false)
        : "session" in w &&
          w.session === about.session &&
          w.request === about.request &&
          (w.after ?? false) === (about.after ?? false),
    );
  };

  return {
    /** whether what an event announces is seen already as it is told: its
        mark is on its request and done, or its item was opened or its node
        reported it settled. When `place` holds a recorded baseline for
        `about`, that baseline mark is reused so a moved mark still counts
        as seen. */
    seen(about: About, place?: string | null) {
      return isSeen(
        recordedFor(about, place) ?? watching(about),
        deps.fleet(),
        deps.opened(),
      );
    },
    posting(place: string, announces: readonly About[]) {
      const watched = announces.map(
        (about) => recordedFor(about, place) ?? watching(about),
      );
      if (watched.length > 0) {
        baselines.set(place, watched);
        for (const oldest of baselines.keys()) {
          if (baselines.size <= LEDGER_KEPT) break;
          baselines.delete(oldest);
        }
      } else {
        baselines.delete(place);
      }
      const post = (count += 1);
      const state = settling.get(place) ?? { posts: 0, newest: 0 };
      state.posts += 1;
      settling.set(place, state);
      return (shown: Settled) => {
        if (stopped) return;
        state.posts -= 1;
        if (shown !== false && post > state.newest) {
          state.newest = post;
          ledger.delete(place);
          if (shown !== "unanswered" && shown.withdraw && watched.length > 0) {
            ledger.set(place, { watched, withdraw: shown.withdraw });
            for (const oldest of ledger.keys()) {
              if (ledger.size <= LEDGER_KEPT) break;
              ledger.delete(oldest);
            }
          }
        }
        if (state.posts === 0) settling.delete(place);
        sweep();
      };
    },
    stop() {
      stopped = true;
      stopFollowing();
      ledger.clear();
      baselines.clear();
      settling.clear();
      answers.clear();
    },
  };
}

export type Withdrawals = ReturnType<typeof createWithdrawals>;

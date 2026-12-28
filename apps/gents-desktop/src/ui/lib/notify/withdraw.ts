import type { SessionKey } from "../../../hooks/fleetStore";
import { seenMarks, type SeenMark } from "@/app/sessionViews";
import { notShown } from "./pace";

/** What one line of a notice announces: a session's request that finished
    or failed. `after`: the request is announced through another session
    that shows it (a worker's failure, under the session that started it). */
export type About = { session: SessionKey; request: string; after?: boolean };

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

/** A notice is withdrawn once everything it announces was seen (Lean
    `NoticeWithdrawal.withdraws`). */
export const withdraws = (seen: readonly boolean[]) =>
  seen.length > 0 && seen.every(Boolean);

/* the notices whose withdrawal this view waits on; the oldest go first past
   the cap, and stay in the system's list until the person dismisses them */
export const LEDGER_KEPT = 64;

export type WithdrawalDeps = {
  markOf: (session: SessionKey) => SeenMark | null;
  /** calls `then` each time a mark or the fleet changes; returns how to stop */
  follow: (then: () => void) => () => void;
  /** called when all announced events in `place` were seen and withdrawn */
  onWithdrawn?: (place: string) => void;
};

/** The app's seen marks, followed in every window: a look in another
    window arrives here as its `storage` event. */
export const withdrawalDefaults = (): WithdrawalDeps => ({
  markOf: seenMarks.of,
  follow: (then) => seenMarks.follow(then),
});

/** What a post that settled reports: `false` when the system refused it,
    `"unanswered"` when it did not answer in time and may still show it, or
    else how to withdraw it where the platform can. */
export type Settled = false | "unanswered" | { withdraw?: () => Promise<void> };

/* a session request with the request its mark was on as the post started */
type Watched = {
  session: SessionKey;
  request: string;
  after?: boolean;
  before: string | null;
};

/** The ledger of the notices this view delivered, each withdrawn once all
    it announces was seen (Lean `NoticeWithdrawal`, `tla/NoticeWithdrawal.tla`). */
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
  let count = 0;
  let stopped = false;

  const watching = (about: About): Watched => ({
    ...about,
    before: deps.markOf(about.session)?.request ?? null,
  });

  const isSeen = (watched: Watched) => {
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
    for (const [place, entry] of [...ledger]) {
      if (settling.has(place)) continue;
      if (!withdraws(entry.watched.map((w) => isSeen(w)))) continue;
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
    return list.find(
      (w) =>
        w.session === about.session &&
        w.request === about.request &&
        (w.after ?? false) === (about.after ?? false),
    );
  };

  return {
    seen(about: About, place?: string | null) {
      return isSeen(recordedFor(about, place) ?? watching(about));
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
    },
  };
}

export type Withdrawals = ReturnType<typeof createWithdrawals>;

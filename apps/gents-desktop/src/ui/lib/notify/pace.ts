import { Bell } from "lucide-react";
import { toast } from "sonner";
import { showChoice } from "../../components/ChoiceToast";
import { notifyOffered, preferences } from "@/preferences";
import {
  appInFront,
  inNativeShell,
  openPlaceIn,
  windowLabel,
} from "../../../lib/nativeShell";
import { isMobileTauriShell } from "../../../lib/shellPlatform";
import { errorText } from "../../../lib/errorText";
import { navigate, pathFor, type Route } from "../router";
import { notifyDue, showNotificationsOn, turnOn, type Due } from "./permission";
import {
  notifyPlatform,
  Unanswered,
  type Notice,
  type NotifyPlatform,
  type Shown,
} from "./platform";
import type { About, Settled } from "./withdraw";

/** Pacing, for each owner of notifications in a window on its own. A burst
    told while no notice was told for this long is told at once, and opens
    a window of this length; what falls due inside it is held, and when it
    ends everything held is told as one summary (one notice per kind or per
    plugin, counting each session once), which opens the next window. A
    window opens only once the system took a notice. A question or a failure needs the person, so it is never held:
    it is told at its burst, and telling it neither opens nor ends a
    window. Held notices go the way of a pending burst: dropped when the
    window comes to the front, and without the ones about the session on
    screen when the summary is due. */
export const PACE = 60_000;
/* without a click callback, coming back to the app this soon after a
   notification offers what it was about; the app never goes there unasked */
export const FOLLOW_WITHIN = 20_000;

/** What a notification offers once the window is back: what it told, and
    Open for one thing or Show for several. */
export type Offer = { title: string; action: "Open" | "Show"; to: Route };

/** What the app tells: the system's notice, where it leads, the line that
    says it in the app, and what it announces, for withdrawing it once all
    of that was seen. */
export type Told = Notice & {
  to: Route;
  many: boolean;
  said: string;
  announces?: readonly About[];
};

/** Up to three titles, and how many more of `total` there are. */
export const listed = (titles: string[], total = titles.length) => {
  const named = titles.slice(0, 3);
  return total > named.length
    ? `${named.join(", ")}, and ${total - named.length} more`
    : named.join(", ");
};

/** this window is in front and shown */
export const windowInFront = () =>
  document.visibilityState === "visible" && document.hasFocus();

export type PaceDeps = {
  platform: NotifyPlatform;
  now: () => number;
  /** the window is in front and shown */
  focused: () => boolean;
  /** a window of the app that would show the notice itself is in front,
      this one or another; a plugin's own window counts only with `pages` */
  appInFront: (pages: boolean) => Promise<boolean>;
  /** opens `to` here, or in the view labelled `window` */
  open: (to: Route, window?: string) => void;
  /** offers to open what a notification was about, in the app */
  offer: (offer: Offer, open: () => void) => void;
  /** calls `then` each time the window comes back to the front */
  onFocus: (then: () => void) => () => void;
  /** whether this device already offered to turn notifications on */
  offered: () => boolean;
  markOffered: () => void;
  /** offers in the app to turn the system's notifications on, saying what
      was missed; only `turnOn` asks the system */
  askOffer: (missed: string, turnOn: () => void) => void;
  /** says in the app that something the person asked for failed */
  failed: (message: string) => void;
  /** a notice announcing `announces` starts posting under `place`, the id
      it takes the place of or one of its own; what it returns hears how the
      post settled (`Withdrawals.posting`) */
  posting?: (place: string, announces: readonly About[]) => (shown: Settled) => void;
};

/** Where paced events come from: how they are told together, which are
    told at once, which count once as their latest, and which are still
    worth telling when their summary is due. */
export type Source<E> = {
  noticesFor: (events: readonly E[]) => Told[];
  urgent: (event: E) => boolean;
  once: (event: E) => string;
  stillDue: (event: E) => boolean;
  /** a plugin's own window in front shows these itself */
  pages: boolean;
  /** what is kept of the held events once more arrive */
  hold?: (held: readonly E[]) => E[];
  /** says in the app what was held when the person comes back */
  back?: (held: readonly E[]) => void;
  /** the place an event's notice takes in place of the last one there;
      null for one that stays beside the others */
  place?: (event: E) => string | null;
};

export type Pacer<E> = {
  /** what a notice that fell due in this window becomes now */
  due: (speaks: boolean) => Promise<Due>;
  /** tells what fell due through the system, at this owner's pace */
  tell: (events: readonly E[]) => void;
  /** offers to turn notifications on, saying what was missed: at once
      while the window is in front, otherwise when the person is back, for
      everything missed until then */
  missed: (events: readonly E[]) => void;
  /** drops the carried events of a place whose notice was withdrawn */
  forget: (place: string) => void;
  stop: () => void;
};

/** The app's own platform, clock, window and navigation. */
/** `node`: this view's node, which a place opened in another view is read
    against there, as it would be here. */
export const paceDefaults = (node: () => string | null = () => null): PaceDeps => ({
  platform: notifyPlatform,
  now: () => Date.now(),
  focused: windowInFront,
  appInFront: (pages) =>
    inNativeShell() && !isMobileTauriShell()
      ? appInFront(pages)
      : Promise.resolve(false),
  open: (to, window) =>
    window && inNativeShell() && window !== windowLabel()
      ? void openPlaceIn(window, pathFor(to), node()).catch(notShown)
      : navigate(to),
  offer: (offer, open) =>
    void toast(offer.title, { action: { label: offer.action, onClick: open } }),
  onFocus: (then) => {
    if (typeof window === "undefined") return () => {};
    window.addEventListener("focus", then);
    return () => window.removeEventListener("focus", then);
  },
  offered: notifyOffered,
  markOffered: () => preferences.markNotifyOffered(),
  askOffer: (missed, turnOn) =>
    showChoice({
      id: "notify-permission-offer",
      title: "Turn on desktop notifications?",
      description: `While you were away: ${missed}`,
      icon: Bell,
      choices: [
        { label: "Not now", onSelect: () => {} },
        { label: "Turn on", onSelect: turnOn },
      ],
    }),
  failed: (message) => void toast.error(message),
});

export const notShown = (error: unknown) =>
  console.warn("notification not shown", error);

/* what the one offer keeps of what was missed: what needs the person
   first, then the rest, the newest of each */
export const MISSED_KEPT = 64;

/* each once, as its latest, in the order of their latest */
const latest = <E>(source: Source<E>, events: readonly E[]) => {
  const kept = new Map<string, E>();
  for (const e of events) {
    kept.delete(source.once(e));
    kept.set(source.once(e), e);
  }
  return [...kept.values()];
};

/* what needs the person first, each kind in the order it came, cut to
   `most` keeping the newest of each */
const urgentFirst = <E>(source: Source<E>, events: readonly E[], most = Infinity) => {
  const urgent = events.filter(source.urgent).slice(-most);
  const rest = events.filter((e) => !source.urgent(e));
  return [...urgent, ...rest.slice(rest.length - (most - urgent.length))];
};

/** One owner's teller of system notifications in this window, at its own
    pace. Before the system was ever asked, what falls due is offered once,
    in the app, when the person comes back, since a permission prompt
    raised from the background is easily missed or refused. */
export function createPacer<E>(deps: PaceDeps, source: Source<E>): Pacer<E> {
  let missed: E[] = [];
  let toldAt: number | null = null;
  let held: E[] = [];
  let paced: ReturnType<typeof setTimeout> | null = null;
  /* what the notice in each place told, so the next one there still names
     what is not yet seen rather than taking it away */
  const standing = new Map<string, E[]>();
  const withStanding = (events: readonly E[]) => {
    const place = source.place;
    if (!place) return events;
    const places = new Set(events.map(place).filter((p) => p !== null));
    const carried = [...places].flatMap((p) =>
      (standing.get(p) ?? []).filter(source.stillDue),
    );
    const all = latest(source, [...carried, ...events]);
    for (const p of places)
      standing.set(
        p,
        all.filter((e) => place(e) === p),
      );
    return all;
  };
  const teller = createTeller(deps);
  const decide = async (speaks: boolean, inFront: boolean | Promise<boolean>) => {
    const [permission, front] = await Promise.all([
      deps.platform.permission(),
      inFront,
    ]);
    return notifyDue(
      deps.platform.supported,
      permission,
      deps.offered(),
      speaks,
      front,
    );
  };
  /* a window that doesn't speak may not ask whether the app is in front */
  const due = (speaks: boolean) =>
    decide(speaks, speaks && deps.appInFront(source.pages));
  /* the person is back for what fell due while this window spoke and the
     app was in the background; only the permission and the offer changed */
  const stillOffered = () => decide(true, false);
  const pressedTurnOn = () =>
    void turnOn(deps.platform).then(
      (now) => {
        if (now !== "granted") return;
        void showNotificationsOn(deps.platform).catch((error: unknown) =>
          deps.failed(`Couldn't show a notification: ${errorText(error)}`),
        );
      },
      (error: unknown) =>
        deps.failed(`Couldn't turn on notifications: ${errorText(error)}`),
    );
  /* what needs the person first */
  const offer = (events: readonly E[]) => {
    deps.markOffered();
    deps.askOffer(
      listed(source.noticesFor(urgentFirst(source, events)).map((n) => n.said)),
      pressedTurnOn,
    );
  };
  const stopOffering = deps.onFocus(() => {
    const dropped = latest(source, held);
    held = [];
    if (dropped.length > 0) source.back?.(dropped);
    /* what was seen while the person was away, in another window, is not
       named */
    const events = missed.filter(source.stillDue);
    missed = [];
    if (events.length === 0) return;
    void stillOffered().then((now) => now === "offer" && offer(events), notShown);
  });

  const tellAll = (notices: readonly Told[]) =>
    Promise.allSettled(notices.map((notice) => teller.tell(notice))).then((results) => {
      for (const result of results)
        if (result.status === "rejected") notShown(result.reason);
      return results.some((result) => result.status === "fulfilled");
    });

  const tellPaced = (notices: readonly Told[], opened: number, before: number | null) =>
    void tellAll(notices).then((shown) => {
      if (!shown && toldAt === opened) toldAt = before;
    });

  const summarize = () => {
    paced = null;
    const events = latest(source, held.filter(source.stillDue));
    held = [];
    if (events.length === 0 || deps.focused()) return;
    /* a burst flushing while the permission is read is held for the next
       summary, not told just before this one takes its place; what was
       held, this window spoke for when it fell due */
    const before = toldAt;
    const opened = deps.now();
    toldAt = opened;
    void due(true).then((now) => {
      /* what fell due is read again as it is told */
      const still = events.filter(source.stillDue);
      if (now === "tell" && !deps.focused() && still.length > 0)
        tellPaced(source.noticesFor(withStanding(still)), opened, before);
      else if (toldAt === opened) toldAt = before;
    }, notShown);
  };

  const tell = (events: readonly E[]) => {
    const at = deps.now();
    /* a summary whose timer is late still covers what arrives before it runs */
    const open = paced !== null || (toldAt !== null && at - toldAt < PACE);
    const urgent = events.filter(source.urgent);
    const rest = latest(
      source,
      events.filter((e) => !source.urgent(e)),
    );
    if (urgent.length > 0) void tellAll(source.noticesFor(urgent));
    if (open && rest.length > 0) {
      const more = [...held, ...rest];
      held = source.hold ? source.hold(more) : more;
    } else if (rest.length > 0) {
      const before = toldAt;
      toldAt = at;
      tellPaced(source.noticesFor(withStanding(rest)), at, before);
    }
    if (held.length > 0 && !paced && toldAt !== null)
      paced = setTimeout(summarize, toldAt + PACE - at);
  };

  return {
    due,
    tell,
    missed: (events) => {
      if (deps.focused()) offer(latest(source, events));
      else
        missed = urgentFirst(
          source,
          latest(source, [...missed, ...events]),
          MISSED_KEPT,
        );
    },
    forget: (place: string) => {
      standing.delete(place);
    },
    stop: () => {
      teller.stop();
      stopOffering();
      if (paced) clearTimeout(paced);
      paced = null;
      held = [];
      standing.clear();
    },
  };
}

/** Hands notices to the system, and opens what one is about when it is
    clicked. Where a click isn't reported, coming back to the window soon
    after offers it instead. */
export function createTeller(
  deps: Pick<PaceDeps, "platform" | "now" | "open" | "offer" | "onFocus" | "posting">,
) {
  let pending: (Offer & { at: number })[] = [];
  let posts = 0;
  const stop = deps.onFocus(() => {
    if (!pending.length) return;
    const recent = pending.filter((p) => deps.now() - p.at <= FOLLOW_WITHIN);
    pending = [];
    for (const { at: _at, ...offer } of recent)
      deps.offer(offer, () => deps.open(offer.to));
  });
  const tell = (
    notice: Notice & { to: Route; many?: boolean; said?: string } & Pick<
        Told,
        "announces"
      >,
  ) => {
    const offer = {
      title: notice.said ?? notice.title,
      action: notice.many ? ("Show" as const) : ("Open" as const),
      to: notice.to,
      at: deps.now(),
    };
    /* a notice without a place of its own is alone in its place */
    const settled = deps.posting?.(
      notice.replaces ?? `\u0000${(posts += 1)}`,
      notice.announces ?? [],
    );
    /* a platform that throws before it returns still settles the post */
    return new Promise<void | Shown>((resolve) =>
      resolve(
        deps.platform.show({
          title: notice.title,
          body: notice.body,
          replaces: notice.replaces,
          onClick: (window) => {
            pending = [];
            deps.open(notice.to, window);
          },
        }),
      ),
    ).then(
      (shown) => {
        if (!deps.platform.reportsClicks || shown?.reportsClick === false)
          pending.push(offer);
        settled?.({ withdraw: shown?.withdraw });
      },
      (error: unknown) => {
        settled?.(error instanceof Unanswered ? "unanswered" : false);
        throw error;
      },
    );
  };
  return { tell, stop };
}

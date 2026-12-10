import type { FleetStore } from "../../../hooks/fleetStore";
import type { SelectionStore } from "../../../hooks/selectionStore";
import { Bell } from "lucide-react";
import { toast } from "sonner";
import { showChoice } from "../../components/ChoiceToast";
import { flag, notifyKinds, notifyOffered, preferences } from "@/preferences";
import { navigate, type Route } from "../router";
import { changesBetween, type NotifyEvent, type NotifyKind } from "./events";
import { errorText } from "../../../lib/errorText";
import { notifyDue, showNotificationsOn, turnOn } from "./permission";
import { notifyPlatform, type Notice, type NotifyPlatform } from "./platform";

/* what arrives together is told together: a quiet gap closes a burst, and
   a burst that keeps going is told after a while anyway */
export const BURST_QUIET = 2500;
export const BURST_MOST = 6000;
/** Pacing. A burst told while no notice was told for this long is told at
    once, and opens a window of this length; what falls due inside it is
    held, and when it ends everything held is told as one summary (one
    notice per kind, counting each session once), which opens the next
    window. A window opens only once the system took a notice. A question
    or a failure needs the person, so it is never held: it is told at its
    burst, and telling it neither opens nor ends a window. Held notices go
    the way of a pending burst: dropped when the window comes to the front,
    and without the ones about the session on screen when the summary is
    due. */
export const PACE = 60_000;
const UNPACED: ReadonlySet<NotifyKind> = new Set(["question", "failed"]);
/* without a click callback, coming back to the app this soon after a
   notification offers what it was about; the app never goes there unasked */
export const FOLLOW_WITHIN = 20_000;

/** What a notification offers once the window is back: what it told, and
    Open for one thing or Show for several. */
export type Offer = { title: string; action: "Open" | "Show"; to: Route };

export type NotifyDeps = {
  platform: NotifyPlatform;
  now: () => number;
  /** the window is in front and shown */
  focused: () => boolean;
  /** the window is shown, in front or not */
  visible: () => boolean;
  enabled: () => boolean;
  kinds: () => Record<NotifyKind, boolean>;
  open: (to: Route) => void;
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
};

const defaults = (): NotifyDeps => ({
  platform: notifyPlatform,
  now: () => Date.now(),
  focused: () => document.visibilityState === "visible" && document.hasFocus(),
  visible: () => document.visibilityState === "visible",
  enabled: () => flag("notifications"),
  kinds: notifyKinds,
  open: navigate,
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

const COUNTED: Record<NotifyKind, (n: number) => string> = {
  finished: (n) => `${n} sessions finished`,
  failed: (n) => `${n} sessions failed`,
  question: (n) => `${n} questions need your answer`,
  mailbox: (n) => `${n} new items in the mailbox`,
};

/* a notification's title shows on a locked screen even where its body is
   hidden, so a title never names a session or an item */
const ONE: Record<NotifyKind, (e: NotifyEvent) => string> = {
  finished: () => "Session finished",
  failed: (e) => (e.worker ? "Worker failed" : "Session failed"),
  question: () => "A session needs your answer",
  mailbox: () => "New in your mailbox",
};

/** One thing told as a line in the app, where it may name what it is about. */
const SAID: Record<NotifyKind, (e: NotifyEvent) => string> = {
  finished: (e) => `${e.title} finished`,
  failed: (e) => (e.worker ? `Worker ${e.title} failed` : `${e.title} failed`),
  question: (e) => `Needs your answer: ${e.title}`,
  mailbox: (e) => `New in your mailbox: ${e.title}`,
};

/** What the app tells: the system's notice, where it leads, and the line
    that says it in the app. */
export type Told = Notice & { to: Route; many: boolean; said: string };

const MANY_LEADS_TO: Record<NotifyKind, Route> = {
  finished: { name: "sessions" },
  failed: { name: "sessions" },
  question: { name: "mailbox" },
  mailbox: { name: "mailbox" },
};

const listed = (titles: string[]) =>
  titles.length > 3
    ? `${titles.slice(0, 3).join(", ")}, and ${titles.length - 3} more`
    : titles.join(", ");

const replacing = (kind: NotifyKind) => (UNPACED.has(kind) ? {} : { replaces: kind });

/** One notification per kind for what arrived together. A paced kind's
    notice takes the place of the last one of its kind; a question or a
    failure stays beside the others until the person deals with it. */
export function noticesFor(events: readonly NotifyEvent[]): Told[] {
  const byKind = new Map<NotifyKind, NotifyEvent[]>();
  for (const e of events) byKind.set(e.kind, [...(byKind.get(e.kind) ?? []), e]);
  return [...byKind].map(([kind, group]) =>
    group.length === 1
      ? {
          title: ONE[kind](group[0]!),
          body: group[0]!.title,
          said: SAID[kind](group[0]!),
          to: group[0]!.to,
          many: false,
          ...replacing(kind),
        }
      : {
          title: COUNTED[kind](group.length),
          said: COUNTED[kind](group.length),
          body: listed(group.map((e) => e.title)),
          to: MANY_LEADS_TO[kind],
          many: true,
          ...replacing(kind),
        },
  );
}

/** The app's one owner of system notifications. It watches the fleet for
    what finished, failed, asked or arrived after it started, and tells the
    person while the window is in the background: never about the session
    on screen, never twice for one request or item, a burst as one notice
    per kind, each kind as this device has it switched. Before the system
    was ever asked, what falls due is offered once, in the app, when the
    person comes back, since a permission prompt raised from the background
    is easily missed or refused. */
export function watchNotifications(
  stores: { fleet: FleetStore; selection: SelectionStore },
  deps: NotifyDeps = defaults(),
) {
  const since = new Date(deps.now()).toISOString();
  const told = new Set<string>();
  let prev = stores.fleet.getState();
  let queued: NotifyEvent[] = [];
  let first = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let missed: Told | null = null;
  let toldAt: number | null = null;
  let held: NotifyEvent[] = [];
  let paced: ReturnType<typeof setTimeout> | null = null;
  const teller = createTeller(deps);
  const due = () =>
    deps.platform
      .permission()
      .then((permission) =>
        notifyDue(deps.platform.supported, permission, deps.offered()),
      );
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
  const offer = (notice: Told) => {
    deps.markOffered();
    deps.askOffer(notice.said, pressedTurnOn);
  };
  const stopOffering = deps.onFocus(() => {
    held = [];
    const notice = missed;
    missed = null;
    if (!notice) return;
    void due().then((now) => now === "offer" && offer(notice), notShown);
  });

  const onScreen = (e: NotifyEvent) => {
    if (!e.session || !deps.visible()) return false;
    const { nodeDid, sessionId } = stores.selection.getState();
    return e.session.nodeDid === nodeDid && e.session.sessionId === sessionId;
  };

  const tellAll = (events: readonly NotifyEvent[]) =>
    Promise.allSettled(noticesFor(events).map((notice) => teller.tell(notice))).then(
      (results) => {
        for (const result of results)
          if (result.status === "rejected") notShown(result.reason);
        return results.some((result) => result.status === "fulfilled");
      },
    );

  const tellPaced = (
    events: readonly NotifyEvent[],
    opened: number,
    before: number | null,
  ) =>
    void tellAll(events).then((shown) => {
      if (!shown && toldAt === opened) toldAt = before;
    });

  const summarize = () => {
    paced = null;
    const events = latestPerSession(held.filter((e) => !onScreen(e)));
    held = [];
    if (events.length === 0 || deps.focused()) return;
    /* a burst flushing while the permission is read is held for the next
       summary, not told just before this one takes its place */
    const before = toldAt;
    const opened = deps.now();
    toldAt = opened;
    void due().then((now) => {
      if (now === "tell" && !deps.focused()) tellPaced(events, opened, before);
      else if (toldAt === opened) toldAt = before;
    }, notShown);
  };

  const pace = (events: readonly NotifyEvent[]) => {
    const at = deps.now();
    /* a summary whose timer is late still covers what arrives before it runs */
    const open = paced !== null || (toldAt !== null && at - toldAt < PACE);
    const urgent = events.filter((e) => UNPACED.has(e.kind));
    const rest = latestPerSession(events.filter((e) => !UNPACED.has(e.kind)));
    if (urgent.length > 0) void tellAll(urgent);
    if (open) held.push(...rest);
    else if (rest.length > 0) {
      const before = toldAt;
      toldAt = at;
      tellPaced(rest, at, before);
    }
    if (held.length > 0 && !paced && toldAt !== null)
      paced = setTimeout(summarize, toldAt + PACE - at);
  };

  const flush = () => {
    timer = null;
    const events = queued;
    queued = [];
    if (deps.focused() || events.length === 0) return;
    void due().then((now) => {
      const missedNow = noticesFor(events)[0]!;
      /* the person may have come back while the permission was read */
      if (now === "offer" && deps.focused()) offer(missedNow);
      else if (now === "offer") missed = missedNow;
      else if (now === "tell" && !deps.focused()) pace(events);
    }, notShown);
  };

  const unsubscribe = stores.fleet.subscribe((next) => {
    const events = changesBetween(prev, next, since);
    prev = next;
    if (!deps.enabled()) return;
    const kinds = deps.kinds();
    for (const e of events) {
      if (!kinds[e.kind] || told.has(e.key)) continue;
      told.add(e.key);
      if (deps.focused() || onScreen(e)) continue;
      if (queued.length === 0) first = deps.now();
      queued.push(e);
    }
    if (queued.length === 0) return;
    if (timer) clearTimeout(timer);
    const left = BURST_MOST - (deps.now() - first);
    timer = setTimeout(flush, Math.max(0, Math.min(BURST_QUIET, left)));
  });

  return () => {
    unsubscribe();
    teller.stop();
    stopOffering();
    if (timer) clearTimeout(timer);
    if (paced) clearTimeout(paced);
  };
}

const notShown = (error: unknown) => console.warn("notification not shown", error);

/** A session that finished several turns is told once, as its latest. */
const latestPerSession = (events: readonly NotifyEvent[]) => {
  const latest = new Map<string, NotifyEvent>();
  for (const e of events)
    latest.set(
      e.session && e.kind === "finished"
        ? `${e.session.nodeDid}\u0000${e.session.sessionId}`
        : e.key,
      e,
    );
  return [...latest.values()];
};

/** Hands notices to the system, and opens what one is about when it is
    clicked. Where a click isn't reported, coming back to the window soon
    after offers it instead. */
export function createTeller(
  deps: Pick<NotifyDeps, "platform" | "now" | "open" | "offer" | "onFocus">,
) {
  let pending: (Offer & { at: number })[] = [];
  const stop = deps.onFocus(() => {
    if (!pending.length) return;
    const recent = pending.filter((p) => deps.now() - p.at <= FOLLOW_WITHIN);
    pending = [];
    for (const { at: _at, ...offer } of recent)
      deps.offer(offer, () => deps.open(offer.to));
  });
  const tell = (notice: Notice & { to: Route; many?: boolean; said?: string }) => {
    const offer = {
      title: notice.said ?? notice.title,
      action: notice.many ? ("Show" as const) : ("Open" as const),
      to: notice.to,
      at: deps.now(),
    };
    return deps.platform
      .show({
        title: notice.title,
        body: notice.body,
        replaces: notice.replaces,
        onClick: () => {
          pending = [];
          deps.open(notice.to);
        },
      })
      .then((shown) => {
        if (!deps.platform.reportsClicks || shown?.reportsClick === false)
          pending.push(offer);
      });
  };
  return { tell, stop };
}

/** The app's own platform, clock, window and navigation, for another
    notification owner's teller. */
export const defaultTellerDeps = defaults;

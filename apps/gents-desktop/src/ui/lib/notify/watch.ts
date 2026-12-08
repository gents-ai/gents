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
/* without a click callback, coming back to the app this soon after a
   notification offers what it was about; the app never goes there unasked */
export const FOLLOW_WITHIN = 20_000;

/** What a notification offers once the window is back: its own words, and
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
  askOffer: (missed: Notice, turnOn: () => void) => void;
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
      description: `So you hear when a session finishes or needs you. While you were away: ${missed.title}`,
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

const ONE: Record<NotifyKind, (e: NotifyEvent) => string> = {
  finished: (e) => `Finished: ${e.title}`,
  failed: (e) => (e.worker ? `Worker failed: ${e.title}` : `Failed: ${e.title}`),
  question: (e) => `Needs your answer: ${e.title}`,
  mailbox: (e) => `In your mailbox: ${e.title}`,
};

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

/** One notification per kind for what arrived together. */
export function noticesFor(
  events: readonly NotifyEvent[],
): (Notice & { to: Route; many: boolean })[] {
  const byKind = new Map<NotifyKind, NotifyEvent[]>();
  for (const e of events) byKind.set(e.kind, [...(byKind.get(e.kind) ?? []), e]);
  return [...byKind].map(([kind, told]) =>
    told.length === 1
      ? { title: ONE[kind](told[0]!), to: told[0]!.to, many: false }
      : {
          title: COUNTED[kind](told.length),
          body: listed(told.map((e) => e.title)),
          to: MANY_LEADS_TO[kind],
          many: true,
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
  let missed: Notice | null = null;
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
  const offer = (notice: Notice) => {
    deps.markOffered();
    deps.askOffer(notice, pressedTurnOn);
  };
  const stopOffering = deps.onFocus(() => {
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

  const flush = () => {
    timer = null;
    const events = queued;
    queued = [];
    if (deps.focused()) return;
    const notices = noticesFor(events);
    if (notices.length === 0) return;
    void due().then((now) => {
      /* the person may have come back while the permission was read */
      if (now === "offer" && deps.focused()) offer(notices[0]!);
      else if (now === "offer") missed = notices[0]!;
      if (now !== "tell") return;
      for (const notice of notices) void teller.tell(notice).catch(notShown);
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
  };
}

const notShown = (error: unknown) => console.warn("notification not shown", error);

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
  const tell = (notice: Notice & { to: Route; many?: boolean }) => {
    const offer = {
      title: notice.title,
      action: notice.many ? ("Show" as const) : ("Open" as const),
      to: notice.to,
      at: deps.now(),
    };
    return deps.platform
      .show({
        title: notice.title,
        body: notice.body,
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

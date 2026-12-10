import { Bell } from "lucide-react";
import { toast } from "sonner";
import { showChoice } from "../../components/ChoiceToast";
import { notifyOffered, preferences } from "@/preferences";
import { appInFront, inNativeShell } from "../../../lib/nativeShell";
import { isMobileTauriShell } from "../../../lib/shellPlatform";
import { errorText } from "../../../lib/errorText";
import { navigate, type Route } from "../router";
import { notifyDue, showNotificationsOn, turnOn, type Due } from "./permission";
import { notifyPlatform, type Notice, type NotifyPlatform } from "./platform";

/** Pacing. A burst told while no notice was told for this long is told at
    once, and opens a window of this length; what falls due inside it is
    held, and when it ends everything held is told as one summary (one
    notice per kind and one per plugin, counting each session once), which
    opens the next window. A window opens only once the system took a
    notice. A question or a failure needs the person, so it is never held:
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

/** What the app tells: the system's notice, where it leads, and the line
    that says it in the app. */
export type Told = Notice & { to: Route; many: boolean; said: string };

export const listed = (titles: string[]) =>
  titles.length > 3
    ? `${titles.slice(0, 3).join(", ")}, and ${titles.length - 3} more`
    : titles.join(", ");

/** this window is in front and shown */
export const windowInFront = () =>
  document.visibilityState === "visible" && document.hasFocus();

export type PaceDeps = {
  platform: NotifyPlatform;
  now: () => number;
  /** the window is in front and shown */
  focused: () => boolean;
  /** some window of the app is in front, this one or another */
  appInFront: () => Promise<boolean>;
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

/** Where paced events come from: how they are told together, which are
    told at once, which count once as their latest, and which are still
    worth telling when their summary is due. */
export type Source<E> = {
  noticesFor: (events: readonly E[]) => Told[];
  urgent: (event: E) => boolean;
  once: (event: E) => string;
  stillDue: (event: E) => boolean;
};

export type Pacer = {
  /** what a notice that fell due in this window becomes now */
  due: (speaks: boolean) => Promise<Due>;
  /** tells what fell due through the system, at the window's pace */
  tell: <E>(source: Source<E>, events: readonly E[]) => void;
  /** offers to turn notifications on, saying what was missed: at once
      while the window is in front, otherwise when the person is back */
  missed: (notice: Told) => void;
  stop: () => void;
};

const defaults = (): PaceDeps => ({
  platform: notifyPlatform,
  now: () => Date.now(),
  focused: windowInFront,
  appInFront: () =>
    inNativeShell() && !isMobileTauriShell() ? appInFront() : Promise.resolve(false),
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

let here: Pacer | null = null;

/** This window's one pacer, which every notification owner in it shares. */
export const windowPacer = () => (here ??= createPacer(defaults()));

export const notShown = (error: unknown) =>
  console.warn("notification not shown", error);

const latest = <E>(source: Source<E>, events: readonly E[]) => {
  const kept = new Map<string, E>();
  for (const e of events) kept.set(source.once(e), e);
  return [...kept.values()];
};

/** The window's one teller of system notifications, at one pace for every
    owner that tells through it. Before the system was ever asked, what
    falls due is offered once, in the app, when the person comes back,
    since a permission prompt raised from the background is easily missed
    or refused. */
export function createPacer(deps: PaceDeps): Pacer {
  let missed: Told | null = null;
  let toldAt: number | null = null;
  let held = new Map<Source<unknown>, unknown[]>();
  let paced: ReturnType<typeof setTimeout> | null = null;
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
  const due = (speaks: boolean) => decide(speaks, speaks && deps.appInFront());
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
  const offer = (notice: Told) => {
    deps.markOffered();
    deps.askOffer(notice.said, pressedTurnOn);
  };
  const stopOffering = deps.onFocus(() => {
    held = new Map();
    const notice = missed;
    missed = null;
    if (!notice) return;
    void stillOffered().then((now) => now === "offer" && offer(notice), notShown);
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
    const notices = [...held].flatMap(([source, events]) => {
      const still = latest(source, events.filter(source.stillDue));
      return still.length > 0 ? source.noticesFor(still) : [];
    });
    held = new Map();
    if (notices.length === 0 || deps.focused()) return;
    /* a burst flushing while the permission is read is held for the next
       summary, not told just before this one takes its place; what was
       held, this window spoke for when it fell due */
    const before = toldAt;
    const opened = deps.now();
    toldAt = opened;
    void due(true).then((now) => {
      if (now === "tell" && !deps.focused()) tellPaced(notices, opened, before);
      else if (toldAt === opened) toldAt = before;
    }, notShown);
  };

  const tell = <E>(source: Source<E>, events: readonly E[]) => {
    const at = deps.now();
    /* a summary whose timer is late still covers what arrives before it runs */
    const open = paced !== null || (toldAt !== null && at - toldAt < PACE);
    const urgent = events.filter(source.urgent);
    const rest = latest(
      source,
      events.filter((e) => !source.urgent(e)),
    );
    if (urgent.length > 0) void tellAll(source.noticesFor(urgent));
    const keep = held as Map<Source<E>, E[]>;
    if (open && rest.length > 0)
      keep.set(source, [...(keep.get(source) ?? []), ...rest]);
    else if (rest.length > 0) {
      const before = toldAt;
      toldAt = at;
      tellPaced(source.noticesFor(rest), at, before);
    }
    if (held.size > 0 && !paced && toldAt !== null)
      paced = setTimeout(summarize, toldAt + PACE - at);
  };

  return {
    due,
    tell,
    missed: (notice) => {
      if (deps.focused()) offer(notice);
      else missed = notice;
    },
    stop: () => {
      teller.stop();
      stopOffering();
      if (paced) clearTimeout(paced);
    },
  };
}

/** Hands notices to the system, and opens what one is about when it is
    clicked. Where a click isn't reported, coming back to the window soon
    after offers it instead. */
export function createTeller(
  deps: Pick<PaceDeps, "platform" | "now" | "open" | "offer" | "onFocus">,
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

import type { FleetStore } from "../../../hooks/fleetStore";
import type { SelectionStore } from "../../../hooks/selectionStore";
import { flag, notifyKinds } from "@/preferences";
import { inNativeShell, windowLabel } from "../../../lib/nativeShell";
import type { Route } from "../router";
import { changesBetween, type NotifyEvent, type NotifyKind } from "./events";
import {
  listed,
  notShown,
  windowInFront,
  windowPacer,
  type Pacer,
  type Source,
  type Told,
} from "./pace";

/* what arrives together is told together: a quiet gap closes a burst, and
   a burst that keeps going is told after a while anyway */
export const BURST_QUIET = 2500;
export const BURST_MOST = 6000;
/* a question or a failure needs the person, so the pace never holds it */
const UNPACED: ReadonlySet<NotifyKind> = new Set(["question", "failed"]);

export type NotifyDeps = {
  /** this window's teller of system notifications */
  pacer: Pacer;
  now: () => number;
  /** the window is in front and shown */
  focused: () => boolean;
  /** the window is shown, in front or not */
  visible: () => boolean;
  enabled: () => boolean;
  kinds: () => Record<NotifyKind, boolean>;
  /** this window tells about the fleet: the main window, or a browser tab */
  speaks: () => boolean;
};

const defaults = (): NotifyDeps => ({
  pacer: windowPacer(),
  now: () => Date.now(),
  focused: windowInFront,
  visible: () => document.visibilityState === "visible",
  enabled: () => flag("notifications"),
  kinds: notifyKinds,
  speaks: () => !inNativeShell() || windowLabel() === "main",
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

const MANY_LEADS_TO: Record<NotifyKind, Route> = {
  finished: { name: "sessions" },
  failed: { name: "sessions" },
  question: { name: "mailbox" },
  mailbox: { name: "mailbox" },
};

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

/** The app's one owner of the fleet's notifications. It watches the fleet
    for what finished, failed, asked or arrived after it started, and tells
    the person while the app is in the background: never about the session
    on screen, never twice for one request or item, a burst as one notice
    per kind, each kind as this device has it switched. Every window runs
    it; only the one that speaks tells, through its pacer. */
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

  const onScreen = (e: NotifyEvent) => {
    if (!e.session || !deps.visible()) return false;
    const { nodeDid, sessionId } = stores.selection.getState();
    return e.session.nodeDid === nodeDid && e.session.sessionId === sessionId;
  };

  const fleet: Source<NotifyEvent> = {
    noticesFor,
    urgent: (e) => UNPACED.has(e.kind),
    /* a session that finished several turns is told once, as its latest */
    once: (e) =>
      e.session && e.kind === "finished"
        ? `${e.session.nodeDid}\u0000${e.session.sessionId}`
        : e.key,
    stillDue: (e) => !onScreen(e),
  };

  const flush = () => {
    timer = null;
    const events = queued;
    queued = [];
    if (deps.focused() || events.length === 0) return;
    void deps.pacer.due(deps.speaks()).then((now) => {
      if (now === "offer") deps.pacer.missed(noticesFor(events)[0]!);
      else if (now === "tell" && !deps.focused()) deps.pacer.tell(fleet, events);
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
    if (timer) clearTimeout(timer);
  };
}

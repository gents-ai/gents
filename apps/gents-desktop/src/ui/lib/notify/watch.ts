import type { FleetStore } from "../../../hooks/fleetStore";
import type { SelectionStore } from "../../../hooks/selectionStore";
import { keepsSeen, type SessionShownStore } from "../../../hooks/sessionShown";
import { notifyKinds, notifyMinSeconds } from "@/preferences";
import { inNativeShell, windowLabel } from "../../../lib/nativeShell";
import type { Route } from "../router";
import { changesBetween, type NotifyEvent, type NotifyKind } from "./events";
import {
  createPacer,
  listed,
  notShown,
  paceDefaults,
  type PaceDeps,
  type Source,
  type Told,
} from "./pace";
import { createTurnClock, heldBack } from "./length";
import { createWithdrawals, withdrawalDefaults, type SettledAtNode } from "./withdraw";

/* what arrives together is told together: a quiet gap closes a burst, and
   a burst that keeps going is told after a while anyway */
export const BURST_QUIET = 2500;
export const BURST_MOST = 6000;
/* a question or a failure needs the person, so the pace never holds it */
const UNPACED: ReadonlySet<NotifyKind> = new Set(["question", "failed"]);

export type NotifyDeps = PaceDeps & {
  /** the window is shown, in front or not */
  visible: () => boolean;
  kinds: () => Record<NotifyKind, boolean>;
  /** the shortest finished turn told, in seconds; 0 tells every one */
  minimum: () => number;
  /** this window tells about the fleet: the main window, or a browser tab */
  speaks: () => boolean;
};

const defaults = (selection: SelectionStore): NotifyDeps => ({
  ...paceDefaults(() => selection.getState().nodeDid),
  visible: () => document.visibilityState === "visible",
  kinds: notifyKinds,
  minimum: notifyMinSeconds,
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
  /* questions are answered in their sessions, wherever they were asked */
  question: { name: "sessions" },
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
          announces: [group[0]!.about],
          ...replacing(kind),
        }
      : {
          title: COUNTED[kind](group.length),
          said: COUNTED[kind](group.length),
          body: listed(group.map((e) => e.title)),
          to: MANY_LEADS_TO[kind],
          many: true,
          announces: group.map((e) => e.about),
          ...replacing(kind),
        },
  );
}

/** The app's one owner of the fleet's notifications. It watches the fleet
    for what finished, failed, asked or arrived after it started, and tells
    the person while the app is in the background: never about the session
    on screen, never twice for one request or item, a burst as one notice
    per kind, each kind as this device has it switched, and a finished turn
    only once it ran for the device's minimum. Every window runs
    it; only the one that speaks tells, at a pace of its own, and withdraws
    a notice it delivered once everything it announced was seen, in any
    window. */
export function watchNotifications(
  stores: {
    fleet: FleetStore;
    selection: SelectionStore;
    /** whether the selected session's page is the one showing */
    sessionShown: SessionShownStore;
    /** asks a node whether a mailbox item it held was settled */
    settledAtNode: SettledAtNode;
  },
  deps: NotifyDeps = defaults(stores.selection),
) {
  const since = new Date(deps.now()).toISOString();
  const told = new Set<string>();
  let prev = stores.fleet.getState();
  const clock = createTurnClock(prev, deps.now());
  /* a finished event announces its own session's request */
  const ran = (e: NotifyEvent, at: number) =>
    e.kind === "finished" && "session" in e.about
      ? clock.ran(e.about.session, at)
      : null;
  let queued: NotifyEvent[] = [];
  let first = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;

  /* the selected session is on screen only on its own page, as its seen
     mark is kept (Lean `SessionShown.keepsSeen`) */
  const onScreen = (e: NotifyEvent) => {
    if (!e.session) return false;
    if (!keepsSeen(deps.visible(), stores.sessionShown.getState().shown, true))
      return false;
    const { nodeDid, sessionId } = stores.selection.getState();
    return e.session.nodeDid === nodeDid && e.session.sessionId === sessionId;
  };

  let onPlaceWithdrawn: ((place: string) => void) | null = null;
  const withdrawals = createWithdrawals({
    ...withdrawalDefaults(stores.fleet, stores.settledAtNode),
    onWithdrawn: (place) => onPlaceWithdrawn?.(place),
  });
  /* what was seen already as it is told is not told, rather than posted and
     withdrawn at once */
  const unseen = (e: NotifyEvent) =>
    !withdrawals.seen(e.about, replacing(e.kind).replaces);

  const fleet: Source<NotifyEvent> = {
    noticesFor,
    urgent: (e) => UNPACED.has(e.kind),
    /* a session that finished several turns is told once, as its latest */
    once: (e) =>
      e.session && e.kind === "finished"
        ? `${e.session.nodeDid}\u0000${e.session.sessionId}`
        : e.key,
    stillDue: (e) => !onScreen(e) && unseen(e),
    /* a plugin's own window shows one page, never the fleet */
    pages: false,
    place: (e) => replacing(e.kind).replaces ?? null,
  };
  const pacer = createPacer({ ...deps, posting: withdrawals.posting }, fleet);
  onPlaceWithdrawn = pacer.forget;

  const flush = () => {
    timer = null;
    /* read once now, so a node asked whether an item settled may answer
       while the permission is read */
    const events = queued.filter(unseen);
    queued = [];
    if (deps.focused() || events.length === 0) return;
    void pacer.due(deps.speaks()).then((now) => {
      const due = events.filter(unseen);
      if (due.length === 0) return;
      if (now === "offer") pacer.missed(due);
      else if (now === "tell" && !deps.focused()) pacer.tell(due);
    }, notShown);
  };

  const unsubscribe = stores.fleet.subscribe((next) => {
    const events = changesBetween(prev, next, since);
    const at = deps.now();
    const kinds = deps.kinds();
    const minimum = deps.minimum();
    for (const e of events) {
      if (!kinds[e.kind] || told.has(e.key)) continue;
      told.add(e.key);
      if (heldBack(e.kind, minimum, ran(e, at))) continue;
      if (deps.focused() || onScreen(e)) continue;
      if (queued.length === 0) first = deps.now();
      queued.push(e);
    }
    clock.advance(next, at);
    prev = next;
    if (queued.length === 0) return;
    if (timer) clearTimeout(timer);
    const left = BURST_MOST - (deps.now() - first);
    timer = setTimeout(flush, Math.max(0, Math.min(BURST_QUIET, left)));
  });

  return () => {
    unsubscribe();
    pacer.stop();
    withdrawals.stop();
    if (timer) clearTimeout(timer);
  };
}

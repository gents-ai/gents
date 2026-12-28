import type { SessionSummary } from "@source-inc/gents-desktop-client";
import { shallow } from "zustand/shallow";
import { sessionKeyOf } from "../../hooks/fleetStore";
import { isLive, stateOf, turnLabel } from "./live";

export type StartedCounts = {
  /** the sessions it started */
  started: number;
  /** of those, the ones still working, or with work running under them */
  running: number;
  /** of those, the ones that failed, or with a failure under them */
  failed: number;
  /** of those, the ones stopped, or with a stopped session under them */
  stopped: number;
};

type Lifted = Exclude<keyof StartedCounts, "started">;
const HOLDS: Record<Lifted, (session: SessionSummary) => boolean> = {
  running: (session) => isLive(session.turnState),
  failed: (session) => stateOf(session.turnState) === "failed",
  /* stopped by someone, not replaced by an edit */
  stopped: (session) => turnLabel(session.turnState) === "Stopped",
};
const LIFTED = Object.keys(HOLDS) as Lifted[];

/**
 * The states each session shows for itself or for any session under it
 * (`childrenOf`), and the `counts` of what a session started that show them.
 * Each session is walked once, so a loop in who started whom ends.
 */
export function liftedStates(
  childrenOf: (session: SessionSummary) => readonly SessionSummary[],
) {
  const known = new Map<string, Record<Lifted, boolean>>();
  const shows = (session: SessionSummary): Record<Lifted, boolean> => {
    const key = sessionKeyOf(session);
    const was = known.get(key);
    if (was) return was;
    const shown = {
      running: HOLDS.running(session),
      failed: HOLDS.failed(session),
      stopped: HOLDS.stopped(session),
    };
    known.set(key, shown);
    for (const child of childrenOf(session)) {
      const under = shows(child);
      for (const state of LIFTED) shown[state] ||= under[state];
    }
    return shown;
  };
  const counts = (session: SessionSummary): StartedCounts => {
    const kin = childrenOf(session);
    const of = (state: Lifted) => kin.filter((s) => shows(s)[state]).length;
    return {
      started: kin.length,
      running: of("running"),
      failed: of("failed"),
      stopped: of("stopped"),
    };
  };
  return { shows, counts };
}

export type SessionRow = StartedCounts & {
  session: SessionSummary;
  /** while narrowed: the sessions between the level shown and this one */
  path: readonly SessionSummary[] | null;
  /** how far it is opened out under a row of the level */
  depth: number;
  /** its started sessions show under it, on this level */
  open: boolean;
  /** the starter the list holds, and the level that starter sits on (null
      for the top); absent for a top session */
  starter: { key: string; level: string | null } | null;
  /** of the sessions it started, the ones its open group leaves out */
  hidden: number;
  /** the person keeps it at the head of its level */
  pinned: boolean;
};

/** Whether two rows show the same: made apart, from the same facts. */
export function sameRow(a: SessionRow, b: SessionRow): boolean {
  return (
    shallow({ ...a, path: null, starter: null }, { ...b, path: null, starter: null }) &&
    shallow(a.path, b.path) &&
    shallow(a.starter, b.starter)
  );
}

/* an open row shows this many of what it started; the rest are a level of
   their own away */
export const OPENED_SHOWN = 5;
const NONE_PINNED: ReadonlySet<string> = new Set();

/**
 * One level of `sessions` (the sessions in scope, in list order): the ones
 * `under` started, or the top ones when `under` is null.
 *
 * - A session sits under the nearest starter the list holds (`parentOf`),
 *   through starters it leaves out; one with none listed is a top session.
 * - `trail` runs from the top to `under`. A starter the list no longer holds
 *   shows the top level, so a narrowed pick can't strand the person.
 * - A row the person opened on this level (`isOpen`) shows what it started
 *   under it, one level deeper, and so on for the rows opened there: the
 *   first `OPENED_SHOWN`, and any still working beyond them.
 * - While narrowed (`matches`), the level is flat: every match at or below
 *   it, each with the path from the level to it.
 * - Pinned sessions (`pinned`) come first among the sessions beside them,
 *   in list order.
 *
 * `shown` counts the matches (every session on the level when not narrowed),
 * out of `total`, the sessions at or below the level.
 */
export function sessionRows({
  sessions,
  parentOf,
  under,
  matches,
  isOpen = () => false,
  pinned = NONE_PINNED,
}: {
  sessions: readonly SessionSummary[];
  parentOf: (session: SessionSummary) => SessionSummary | null;
  under: string | null;
  /** null when nothing narrows the list */
  matches: ((session: SessionSummary) => boolean) | null;
  isOpen?: (key: string) => boolean;
  /** session keys */
  pinned?: ReadonlySet<string>;
}): { rows: SessionRow[]; trail: SessionSummary[]; shown: number; total: number } {
  const first = (s: SessionSummary) => pinned.has(sessionKeyOf(s));
  const inOrder = pinned.size
    ? [...sessions.filter(first), ...sessions.filter((s) => !first(s))]
    : sessions;
  const listed = new Map(inOrder.map((s) => [sessionKeyOf(s), s]));
  const starterOf = new Map<string, string>();
  for (const session of inOrder) {
    const parent = parentOf(session);
    const key = parent && sessionKeyOf(parent);
    if (key && listed.has(key)) starterOf.set(sessionKeyOf(session), key);
  }
  /* a loop in who started whom has no top: each in it stands on its own */
  const lineOf = (key: string) => {
    const line = [key];
    for (let at = starterOf.get(key); at; at = starterOf.get(at)) {
      if (line.includes(at)) return [key];
      line.unshift(at);
    }
    return line;
  };
  const tops: SessionSummary[] = [];
  const startedBy = new Map<string, SessionSummary[]>();
  for (const session of inOrder) {
    const line = lineOf(sessionKeyOf(session));
    if (line.length === 1) {
      tops.push(session);
      continue;
    }
    const starter = line[line.length - 2]!;
    const kin = startedBy.get(starter);
    if (kin) kin.push(session);
    else startedBy.set(starter, [session]);
  }
  const childrenOf = (key: string | null) =>
    key === null ? tops : (startedBy.get(key) ?? []);

  const level = under && listed.has(under) ? under : null;
  const trail = level ? lineOf(level).map((key) => listed.get(key)!) : [];

  const lifted = liftedStates((session) => childrenOf(sessionKeyOf(session)));
  const working = (session: SessionSummary) => lifted.shows(session).running;
  const row = (
    session: SessionSummary,
    path: readonly SessionSummary[] | null,
    depth: number,
  ): SessionRow => {
    const key = sessionKeyOf(session);
    const kin = childrenOf(key);
    const starter = starterOf.get(key);
    return {
      ...lifted.counts(session),
      session,
      path,
      depth,
      open: !path && kin.length > 0 && isOpen(key),
      hidden: 0,
      pinned: pinned.has(key),
      starter:
        starter && lineOf(key).length > 1
          ? {
              key: starter,
              level: lineOf(starter).length > 1 ? starterOf.get(starter)! : null,
            }
          : null,
    };
  };

  const rows: SessionRow[] = [];
  let total = 0;
  const walk = (key: string | null, path: SessionSummary[]) => {
    for (const session of childrenOf(key)) {
      total += 1;
      if (matches?.(session)) rows.push(row(session, path, 0));
      walk(sessionKeyOf(session), [...path, session]);
    }
  };
  walk(level, []);
  if (matches) return { rows, trail, shown: rows.length, total };
  const openOut = (key: string | null, depth: number, from: SessionRow | null) => {
    const kin = childrenOf(key);
    const drawn = from ? kin.filter((s, n) => n < OPENED_SHOWN || working(s)) : kin;
    if (from) from.hidden = kin.length - drawn.length;
    for (const session of drawn) {
      const shown = row(session, null, depth);
      rows.push(shown);
      if (shown.open) openOut(sessionKeyOf(session), depth + 1, shown);
    }
  };
  openOut(level, 0, null);
  return { rows, trail, shown: childrenOf(level).length, total };
}

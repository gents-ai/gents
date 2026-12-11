import {
  runtimeConnectionBlocksAdmission,
  type SessionSummary,
} from "@source-inc/gents-desktop-client";
import type { FleetState, SessionKey } from "../../../hooks/fleetStore";
import { stateOf } from "../live";
import type { NotifyKind } from "./events";

/** The setting "Only after working longer than", in seconds, that the person
    can pick; 0 is Off. */
export const NOTIFY_MINIMUMS = [0, 30, 60, 300] as const;
export type NotifyMinimum = (typeof NOTIFY_MINIMUMS)[number];

/** Whether an event stays untold for being a finished turn that did not work
    longer than `minimum` seconds (`ClientShell.NotifyLength.heldBack`). `ran`
    is how long it worked, or at most, in milliseconds, or null where the app
    cannot tell; a turn of unknown length is told, and Off holds nothing
    back. */
export const heldBack = (kind: NotifyKind, minimum: number, ran: number | null) =>
  kind === "finished" && ran !== null && minimum > 0 && ran <= minimum * 1000;

/** What the view before says of when a session's stretch of work began
    (`ClientShell.NotifyLength.Known`). */
export type Known = "carried" | "from_view" | "unknown";

/** What the app knows of when a session's stretch of work began, from the
    view before (`ClientShell.NotifyLength.known`): work that ran on keeps
    its start, whatever request it is on; work begun after a view whose node
    read connected began after it; otherwise nothing is known. */
export const known = (
  sessionBefore: boolean,
  connectedBefore: boolean,
  atWorkBefore: boolean,
): Known =>
  atWorkBefore ? "carried" : sessionBefore && connectedBefore ? "from_view" : "unknown";

type Fleet = Pick<FleetState, "sessions" | "nodes">;

/* waiting to be claimed counts: a follow-up shows so between two requests */
const atWork = (session: SessionSummary) => {
  const state = stateOf(session.turnState);
  return state === "waiting" || state === "working";
};

const connected = (fleet: Fleet, nodeDid: string) =>
  fleet.nodes[nodeDid] !== undefined &&
  !runtimeConnectionBlocksAdmission(fleet.nodes[nodeDid].runtimeConnection);

/** When each session's stretch of work began, as the views of the fleet
    show it (`ClientShell.NotifyLength.startOf`, `ranOf`). A session at work
    in the first view, or first seen at work after a view that did not list
    it or whose node did not read connected, has no start, and so no
    length. */
export function createTurnClock(first: Fleet, firstAt: number) {
  let view = first;
  let viewAt = firstAt;
  /* the sessions at work in `view`, with the start held for each */
  let started = new Map<SessionKey, number | null>();
  for (const [key, session] of Object.entries(first.sessions))
    if (atWork(session)) started.set(key as SessionKey, null);

  const before = (key: SessionKey) => {
    const was = view.sessions[key];
    return known(
      was !== undefined,
      was !== undefined && connected(view, was.nodeDid),
      started.has(key),
    );
  };

  return {
    /** How long `session` worked by `now`, in milliseconds: since the start
        held for it, or at most since the view before when it began and
        ended between the two; null when the app cannot tell. */
    ran(session: SessionKey, now: number): number | null {
      const held = started.get(session) ?? null;
      switch (before(session)) {
        case "carried":
          return held === null ? null : Math.max(0, now - held);
        case "from_view":
          return Math.max(0, now - viewAt);
        case "unknown":
          return null;
      }
    },
    /** Moves on to `next`, seen at `now`: a session at work keeps its start,
        one that began after the view before starts at `now`, and one no
        longer at work is forgotten. */
    advance(next: Fleet, now: number) {
      const live = new Map<SessionKey, number | null>();
      for (const [key, session] of Object.entries(next.sessions)) {
        if (!atWork(session)) continue;
        const at = key as SessionKey;
        const was = before(at);
        live.set(
          at,
          was === "carried"
            ? (started.get(at) ?? null)
            : was === "from_view"
              ? now
              : null,
        );
      }
      started = live;
      view = next;
      viewAt = now;
    },
  };
}

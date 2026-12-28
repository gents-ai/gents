import { useStore } from "zustand";

import { earliest, sharedStore } from "@/lib/sharedStore";
import type { SessionKey } from "../../hooks/fleetStore";

/** Where the reader left a session: the row read, its distance below the
    top of the view, and its message number, for reading the page around it
    when it is not loaded. */
export type ReadingPlace = { key: string; offset: number; sequence: number | null };

/** What a session had done when it was last on screen: its latest request,
    and whether that request had finished. */
export type SeenMark = { request: string | null; done: boolean };

/** How each session was last seen on this device, for the sessions seen
    most recently. It is the reader's, not the session's: nothing here is
    session data. */
export type SessionViews = {
  /** by session, the most recently read first */
  places: { session: string; place: ReadingPlace }[];
  /** by session, the started sessions its dock shows nested, the most
      recently changed first */
  opened: { session: string; rows: string[] }[];
  /** by node-qualified session key, the most recently seen first */
  seen: { session: SessionKey; mark: SeenMark }[];
  /** when this device started keeping `seen`: work that ended before it,
      in a session never seen here, is not new */
  since: string | null;
};

export const PLACES_KEPT = 200;
export const SEEN_KEPT = 500;

const initial = (): SessionViews => ({ places: [], opened: [], seen: [], since: null });

const isSeenMark = (value: unknown): value is SeenMark => {
  if (typeof value !== "object" || value === null) return false;
  const mark = value as Record<string, unknown>;
  return (
    (mark.request === null || typeof mark.request === "string") &&
    typeof mark.done === "boolean"
  );
};

const samePlace = (a: ReadingPlace | undefined, b: ReadingPlace) =>
  a?.key === b.key && a.offset === b.offset && a.sequence === b.sequence;

function isPlace(value: unknown): value is ReadingPlace {
  if (typeof value !== "object" || value === null) return false;
  const place = value as Record<string, unknown>;
  return (
    typeof place.key === "string" &&
    typeof place.offset === "number" &&
    Number.isFinite(place.offset) &&
    (place.sequence === null ||
      (typeof place.sequence === "number" && Number.isInteger(place.sequence)))
  );
}

export function restoreSessionViews(stored: unknown): SessionViews {
  const saved = (typeof stored === "object" && stored !== null ? stored : {}) as Record<
    string,
    unknown
  >;
  const places = Array.isArray(saved.places) ? saved.places : [];
  const opened = Array.isArray(saved.opened) ? saved.opened : [];
  const seen = Array.isArray(saved.seen) ? saved.seen : [];
  return {
    places: places
      .filter(
        (entry): entry is SessionViews["places"][number] =>
          typeof entry?.session === "string" && isPlace(entry.place),
      )
      .slice(0, PLACES_KEPT),
    opened: opened
      .filter(
        (entry): entry is SessionViews["opened"][number] =>
          typeof entry?.session === "string" &&
          Array.isArray(entry.rows) &&
          entry.rows.every((row: unknown) => typeof row === "string"),
      )
      .slice(0, PLACES_KEPT),
    seen: seen
      .filter(
        (entry): entry is SessionViews["seen"][number] =>
          typeof entry?.session === "string" && isSeenMark(entry.mark),
      )
      .slice(0, SEEN_KEPT),
    since: typeof saved.since === "string" ? saved.since : null,
  };
}

/* every window keeps its own copy; a session seen in one is seen in all.
   Marks are set and forgotten, so what storage holds stands: joining them
   would bring a forgotten one back */
const shared = sharedStore<SessionViews>({
  key: "gents-session-views",
  initial,
  restore: restoreSessionViews,
  join: (own, stored) => ({ ...stored, since: earliest(own.since, stored.since) }),
});
const { store } = shared;

export const sessionViews = {
  placeOf(session: string | null): ReadingPlace | null {
    if (!session) return null;
    return (
      store.getState().places.find((entry) => entry.session === session)?.place ?? null
    );
  },
  /** a place saved moves its session to the front; none, at the foot,
      forgets it; the place it has already changes nothing */
  setPlace(session: string, place: ReadingPlace | null) {
    shared.change(({ places }) => {
      const at = places.findIndex((entry) => entry.session === session);
      const held = places[at]?.place;
      if (place ? at === 0 && samePlace(held, place) : !held) return null;
      const others = places.filter((entry) => entry.session !== session);
      return {
        places: (place ? [{ session, place }, ...others] : others).slice(
          0,
          PLACES_KEPT,
        ),
      };
    });
  },
  openedOf(session: string | null): readonly string[] {
    if (!session) return [];
    return (
      store.getState().opened.find((entry) => entry.session === session)?.rows ?? []
    );
  },
  /** none open forgets the session */
  setOpened(session: string, rows: readonly string[]) {
    shared.change(({ opened }) => {
      const others = opened.filter((entry) => entry.session !== session);
      return {
        opened: (rows.length
          ? [{ session, rows: [...rows] }, ...others]
          : others
        ).slice(0, PLACES_KEPT),
      };
    });
  },
};

const seenOf = (state: SessionViews, session: SessionKey) =>
  state.seen.find((entry) => entry.session === session)?.mark ?? null;

/** What `session` had done when it was last on screen here, kept current. */
export const useSeenMark = (session: SessionKey): SeenMark | null =>
  useStore(store, (state) => seenOf(state, session));

/** When this device started keeping what was seen, kept current. */
export const useSeenSince = (): string | null =>
  useStore(store, (state) => state.since);

export const seenMarks = {
  of: (session: SessionKey) => seenOf(store.getState(), session),
  /** when this device started keeping marks */
  since: () => store.getState().since,
  /** a mark saved moves its session to the front; one unchanged writes nothing */
  set(session: SessionKey, mark: SeenMark) {
    shared.change((state) => {
      const was = seenOf(state, session);
      if (was && was.request === mark.request && was.done === mark.done) return null;
      const others = state.seen.filter((entry) => entry.session !== session);
      return { seen: [{ session, mark }, ...others].slice(0, SEEN_KEPT) };
    });
  },
  /** drops a session's mark, as if it was never on screen here */
  forget(session: SessionKey) {
    shared.change((state) =>
      seenOf(state, session)
        ? { seen: state.seen.filter((entry) => entry.session !== session) }
        : null,
    );
  },
  /** the first call on a device sets when it started keeping marks */
  start(now: string) {
    shared.change(({ since }) => (since ? null : { since: now }));
  },
  /** calls `then` each time a mark, or since when, changes */
  follow: (then: () => void) =>
    store.subscribe((state, prev) => {
      if (state.seen !== prev.seen || state.since !== prev.since) then();
    }),
};

export const resetSessionViews = shared.reset;

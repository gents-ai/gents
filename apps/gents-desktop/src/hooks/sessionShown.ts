import { createStore, type StoreApi } from "zustand/vanilla";

/** Whether the selected session is on screen. A window shows one page at a
    time, at any width, so going from a session to another page leaves it
    selected but out of sight: work it finishes then is not seen. */
export type SessionShown = { shown: boolean };

export type SessionShownStore = StoreApi<SessionShown>;

export const createSessionShownStore = (): SessionShownStore =>
  createStore<SessionShown>(() => ({ shown: true }));

/** The selected session is shown only on its own page (Lean
    `SessionShown.shown`). */
export const sessionShownOn = (routeName: string): boolean => routeName === "session";

/** Whether the selected session's seen mark is kept now: the window is
    visible, the session is on screen and the list holds it (Lean
    `SessionShown.keepsSeen`). */
export const keepsSeen = (visible: boolean, shown: boolean, listed: boolean): boolean =>
  visible && shown && listed;

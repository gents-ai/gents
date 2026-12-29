import {
  isTerminalTurnState,
  type DesktopSessionSnapshot,
} from "@source-inc/gents-desktop-client";

export type DesktopUpdateRefreshScope =
  | "snapshot"
  | "sessionDelta"
  | "storeUpdate"
  | "session"
  | "sessionEvent"
  | "full"
  | "checkHealth"
  | "checkStore";

/** What the drain loop can be asked for: an update's scope, or a waiting
    phase's re-read, which continues its streak unless another request for
    the session joins it. */
export type ProjectionRequest =
  | DesktopUpdateRefreshScope
  | "reread"
  | "selection"
  | "mobileForeground";

/** How long an idle controller waits for more requests to join a read. */
export const BURST_MS = 120;

export function desktopUpdateRefreshScope(
  reason: string | undefined,
  selectedSessionId: string | null,
  selectedTrackedRequestId: string | null,
  selectedSessionUnresolved = false,
  sessionListChanged = true,
  checkAtRead = false,
): DesktopUpdateRefreshScope {
  if (reason === "health") {
    if (!selectedSessionId || !selectedSessionUnresolved) return "snapshot";
    return checkAtRead ? "checkHealth" : "full";
  }
  /* while the open session's turn is followed, an update that changed a row
     the session list shows still reads the list: the followed turn need not
     end soon (ProjectionDrain `OthersCatchUp`). The turn's own reply pieces
     change no row, so they read only the open session. */
  if (selectedSessionId && selectedTrackedRequestId) {
    if (reason !== "store") return "full";
    return sessionListChanged ? "storeUpdate" : "sessionDelta";
  }
  if (reason === "store" && selectedSessionId) {
    if (!selectedSessionUnresolved) return "storeUpdate";
    if (checkAtRead) return "checkStore";
  }
  return "full";
}

const SNAPSHOT = 1 << 0;
const SESSION_DELTA = 1 << 1;
const SESSION = 1 << 2;
const INDEX_AFTER_TERMINAL = 1 << 3;
const REREAD = 1 << 4;
const CHECK_SESSION = 1 << 5;
const MOBILE_FOREGROUND = 1 << 6;

export type ProjectionController = {
  request: (scope: ProjectionRequest) => Promise<void>;
  dispose: () => void;
};

type ProjectionControllerOptions = {
  currentSessionId: () => string | null;
  refreshSnapshot: () => Promise<void>;
  refreshSession: (sessionId: string | null) => Promise<DesktopSessionSnapshot | null>;
  /** a waiting phase's re-read of the session */
  rereadSession: (sessionId: string | null) => Promise<DesktopSessionSnapshot | null>;
  /** reads a store update for the open session; resolves to the ms until
      it is owed a full read (0: now), or null when a read covers it */
  readSessionUpdate: () => Promise<number | null>;

  canOverlapForeground?: () => boolean;
  selectedSessionUnresolved?: () => boolean;
  defersUpdates?: () => boolean;
  onError?: (error: unknown) => void;
};

function requestedWork(scope: ProjectionRequest) {
  switch (scope) {
    case "reread":
      return REREAD;
    case "snapshot":
      return SNAPSHOT;
    case "sessionDelta":
      return SESSION_DELTA;
    case "storeUpdate":
      return SNAPSHOT | SESSION_DELTA;
    case "checkHealth":
      return SNAPSHOT | CHECK_SESSION;
    case "checkStore":
      return SNAPSHOT | CHECK_SESSION | SESSION_DELTA;
    case "selection":
    case "session":
      return SESSION;
    case "sessionEvent":
      return SESSION | INDEX_AFTER_TERMINAL;
    case "full":
      return SNAPSHOT | SESSION;
    case "mobileForeground":
      return MOBILE_FOREGROUND;
  }
}

export function createProjectionController({
  currentSessionId,
  refreshSnapshot,
  refreshSession,
  rereadSession,
  readSessionUpdate,
  canOverlapForeground = () => false,
  selectedSessionUnresolved = () => true,
  defersUpdates = () => false,
  onError = () => {},
}: ProjectionControllerOptions): ProjectionController {
  let active: Promise<void> | null = null;
  let snapshotActive: Promise<void> | null = null;
  let snapshotPending = false;
  let pending = 0;
  let disposed = false;
  /* the one full read an update not yet read in full is owed; a full read
     that starts after the update pays it */
  let owed: { timer: ReturnType<typeof setTimeout>; index: boolean } | undefined;
  const settleOwed = () => {
    clearTimeout(owed?.timer);
    owed = undefined;
  };

  const enqueue = (work: number) => {
    pending |= work;
    if (pending & (SESSION | REREAD) && pending & SESSION_DELTA) {
      /* a full read of the session covers a store update's delta, but not
         the index read the update owes once the tracked turn ends (alone, a
         due delta reads as a session event): the session read pays it when
         it finds the turn ended */
      pending &= ~SESSION_DELTA;
      pending |= INDEX_AFTER_TERMINAL;
    }
  };

  const refreshIndex = () => {
    snapshotPending = true;
    if (!snapshotActive) {
      snapshotActive = Promise.resolve().then(async () => {
        try {
          while (snapshotPending) {
            snapshotPending = false;
            try {
              await refreshSnapshot();
            } catch (error) {
              onError(error);
            }
          }
        } finally {
          /* Release in the last check's turn: a trailing notice could
             otherwise join a finished loop (ProjectionIndexHandoff). */
          snapshotActive = null;
        }
      });
    }
    return snapshotActive;
  };

  /* Native reads cannot be cancelled. A moved read can stop holding up
     the drain (ClientSessionLoad.moved_pass_ready); its answer still runs
     through the session owner's selection and refusal checks. Allow only
     one such outstanding read, even during rapid navigation. */
  let endBurst: (() => void) | undefined;
  let leaveRead: (() => void) | undefined;
  let detached = false;
  let moved = false;
  function releaseMovedRead() {
    if (moved && !detached) leaveRead?.();
  }
  async function waitForSelection<T>(read: Promise<T>): Promise<T | null> {
    const left = new Promise<null>((resolve) => {
      leaveRead = () => {
        leaveRead = undefined;
        detached = true;
        const finished = () => {
          detached = false;
          releaseMovedRead();
        };
        void read.then(finished, finished);
        resolve(null);
      };
      releaseMovedRead();
    });
    try {
      return await Promise.race([read, left]);
    } finally {
      leaveRead = undefined;
    }
  }

  const drain = async () => {
    /* a snapshot refresh is shared while it runs and the next starts only
       after it ends, so the latest is the only one still to wait for; a loop
       kept busy by requests must not hold one per pass */
    let snapshot: Promise<void> | null = null;
    try {
      while (!disposed && pending !== 0) {
        /* A notice during a phone's first read may have seen no session
           yet. Only promote it to a full read if that is still true. */
        if (pending & CHECK_SESSION && selectedSessionUnresolved()) enqueue(SESSION);
        /* Keep focus/show distinct until take: even a plain session or
           snapshot request joining this full pass requires the old order. */
        const foregroundOnly = pending === MOBILE_FOREGROUND;
        if (pending & MOBILE_FOREGROUND) enqueue(requestedWork("full"));
        const work = pending;
        pending = 0;
        moved = false;
        let needsIndex = (work & SNAPSHOT) !== 0;
        try {
          const sessionId = currentSessionId();
          if (work & (SESSION | REREAD)) {
            const overlap =
              foregroundOnly &&
              !!sessionId &&
              !owed &&
              !detached &&
              !snapshotActive &&
              canOverlapForeground();
            settleOwed();
            const read = waitForSelection(
              work & SESSION ? refreshSession(sessionId) : rereadSession(sessionId),
            );
            if (overlap) {
              snapshot = refreshIndex();
              needsIndex = false;
            }
            const next = await read;
            if (
              !sessionId ||
              (work & INDEX_AFTER_TERMINAL &&
                next?.turnState &&
                isTerminalTurnState(next.turnState))
            )
              needsIndex = true;
          } else if (sessionId && work & SESSION_DELTA && !defersUpdates()) {
            const owedRead = work & SNAPSHOT ? "session" : "sessionEvent";
            const due = await waitForSelection(readSessionUpdate());
            if (due === 0) enqueue(requestedWork(owedRead));
            else if (due !== null && owed === undefined && !disposed) {
              owed = {
                index: owedRead === "sessionEvent",
                timer: setTimeout(() => {
                  owed = undefined;
                  if (!defersUpdates()) void controller.request(owedRead);
                }, due),
              };
            }
          }
        } catch (error) {
          onError(error);
        }
        /* A moved read cannot tell us whether the old turn ended. */
        if (needsIndex || (moved && work & (SESSION_DELTA | INDEX_AFTER_TERMINAL))) {
          try {
            snapshot = refreshIndex();
          } catch (error) {
            onError(error);
          }
        }
      }
    } finally {
      active = null;
    }
    /* wrapped: an async function returning a promise would wait for it */
    return { snapshot };
  };

  const controller: ProjectionController = {
    request(scope) {
      if (disposed) return Promise.resolve();
      enqueue(requestedWork(scope));
      if (scope === "selection" && (owed?.index || pending & INDEX_AFTER_TERMINAL))
        enqueue(SNAPSHOT);
      if (!active) {
        /* a burst of updates (a reconnect's snapshots, a turn's events)
           lands as one read: requests in the next moment join this one */
        active = new Promise<void>((resolve) => {
          const timer = setTimeout(() => endBurst?.(), BURST_MS);
          endBurst = () => {
            clearTimeout(timer);
            endBurst = undefined;
            resolve();
          };
        })
          .then(drain)
          .then(async ({ snapshot }) => {
            await snapshot;
          });
      }
      if (scope === "selection") {
        endBurst?.();
        moved = true;
        releaseMovedRead();
      }
      return active;
    },
    dispose() {
      disposed = true;
      pending = 0;
      endBurst?.();
      settleOwed();
    },
  };
  return controller;
}

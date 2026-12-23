import { describe, expect, it, vi } from "vitest";

import type { DesktopSessionSnapshot } from "@source-inc/gents-desktop-client";
import {
  BURST_MS,
  createProjectionController,
  desktopUpdateRefreshScope,
  type ProjectionController,
} from "../src/hooks/projectionController";
import { deferred } from "./deferred";

/* a request reads once the burst it starts has passed (requests made
   together join one read), so under fake timers it is stepped through */
async function requested(
  projection: ProjectionController,
  scope: Parameters<ProjectionController["request"]>[0],
) {
  const done = projection.request(scope);
  await vi.advanceTimersByTimeAsync(BURST_MS);
  await done;
}

function controller(
  overrides: Partial<Parameters<typeof createProjectionController>[0]> = {},
) {
  return createProjectionController({
    currentSessionId: () => "session-1",
    refreshSnapshot: vi.fn(async () => {}),
    refreshSession: vi.fn(async () => null),
    rereadSession: vi.fn(async () => null),
    readSessionUpdate: vi.fn(async (): Promise<number | null> => null),
    ...overrides,
  });
}

describe("createProjectionController", () => {
  it.each([
    "full",
    "snapshot",
    "checkHealth",
    "storeUpdate",
    "checkStore",
    "session",
    "selection",
    "reread",
    "sessionDelta",
    "sessionEvent",
    "owed",
  ] as const)(
    "does not move the index ahead of %s joined by a foreground request",
    async (scope) => {
      vi.useFakeTimers();
      const session = deferred<DesktopSessionSnapshot | null>();
      const refreshSession = vi.fn(() => session.promise);
      const refreshSnapshot = vi.fn(async () => {});
      const projection = controller({
        canOverlapForeground: () => true,
        readSessionUpdate: async () => 700,
        refreshSession,
        refreshSnapshot,
      });
      try {
        if (scope === "owed") await requested(projection, "sessionDelta");
        const first = projection.request("mobileForeground");
        if (scope !== "owed") void projection.request(scope);
        void projection.request("mobileForeground");
        await vi.advanceTimersByTimeAsync(BURST_MS);
        expect(refreshSession).toHaveBeenCalledOnce();
        expect(refreshSnapshot).not.toHaveBeenCalled();
        session.resolve({ turnState: "completed" } as DesktopSessionSnapshot);
        await first;
        await vi.runOnlyPendingTimersAsync();
        expect(refreshSession).toHaveBeenCalledOnce();
        expect(refreshSnapshot).toHaveBeenCalledOnce();
      } finally {
        projection.dispose();
        vi.useRealTimers();
      }
    },
  );

  it.each(["session", "list"])(
    "waits for the shared foreground burst after %s settles first",
    async (first) => {
      vi.useFakeTimers();
      const session = deferred<null>();
      const list = deferred();
      const refreshSession = vi.fn(() => session.promise);
      const refreshSnapshot = vi.fn(() => list.promise);
      const projection = controller({
        canOverlapForeground: () => true,
        refreshSession,
        refreshSnapshot,
      });
      try {
        const settled = vi.fn();
        const done = projection.request("mobileForeground").then(settled);
        const joined = projection.request("mobileForeground").then(settled);
        await vi.advanceTimersByTimeAsync(BURST_MS);
        expect(refreshSession).toHaveBeenCalledBefore(refreshSnapshot);
        if (first === "session") session.resolve(null);
        else list.resolve();
        await vi.advanceTimersByTimeAsync(0);
        expect(settled).not.toHaveBeenCalled();
        if (first === "session") list.resolve();
        else session.resolve(null);
        await Promise.all([done, joined]);
        expect(refreshSession).toHaveBeenCalledOnce();
        expect(refreshSnapshot).toHaveBeenCalledOnce();
      } finally {
        projection.dispose();
        vi.useRealTimers();
      }
    },
  );

  it("keeps a later foreground pass serial while the first list is in flight", async () => {
    vi.useFakeTimers();
    const first = deferred<null>();
    const second = deferred<null>();
    const list = deferred();
    const refreshSession = vi
      .fn(() => second.promise)
      .mockReturnValueOnce(first.promise);
    const refreshSnapshot = vi.fn(async () => {}).mockReturnValueOnce(list.promise);
    const projection = controller({
      canOverlapForeground: () => true,
      refreshSession,
      refreshSnapshot,
    });
    try {
      const shown = projection.request("mobileForeground");
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(refreshSnapshot).toHaveBeenCalledOnce();
      const focused = projection.request("mobileForeground");
      first.resolve(null);
      await vi.advanceTimersByTimeAsync(0);
      expect(refreshSession).toHaveBeenCalledTimes(2);
      list.resolve();
      await vi.advanceTimersByTimeAsync(0);
      expect(refreshSnapshot).toHaveBeenCalledOnce();
      second.resolve(null);
      await Promise.all([shown, focused]);
      expect(refreshSnapshot).toHaveBeenCalledTimes(2);
    } finally {
      projection.dispose();
      vi.useRealTimers();
    }
  });

  it("reads a trailing health notice even when both foreground replies arrive together", async () => {
    vi.useFakeTimers();
    const session = deferred<null>();
    const list = deferred();
    const later = deferred();
    const refreshSnapshot = vi
      .fn(() => later.promise)
      .mockReturnValueOnce(list.promise);
    const projection = controller({
      canOverlapForeground: () => true,
      refreshSession: () => session.promise,
      refreshSnapshot,
    });
    try {
      const done = projection.request("mobileForeground");
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(refreshSnapshot).toHaveBeenCalledOnce();
      const settled = vi.fn();
      const trailing = projection.request("snapshot").then(settled);
      session.resolve(null);
      list.resolve();
      await vi.advanceTimersByTimeAsync(0);
      expect(refreshSnapshot).toHaveBeenCalledTimes(2);
      expect(settled).not.toHaveBeenCalled();
      later.resolve();
      await Promise.all([done, trailing]);
    } finally {
      projection.dispose();
      vi.useRealTimers();
    }
  });

  it.each([0, 1])(
    "bounds mobile supersession when read %i settles first",
    async (first) => {
      vi.useFakeTimers();
      const reads = [deferred(), deferred()];
      let current = "a";
      const seen: (string | null)[] = [];
      const projection = controller({
        currentSessionId: () => current,
        refreshSession: async (id) => {
          seen.push(id);
          await reads[seen.length - 1]?.promise;
          return null;
        },
      });
      try {
        const done = projection.request("session");
        await vi.advanceTimersByTimeAsync(BURST_MS);
        current = "b";
        void projection.request("selection");
        await vi.advanceTimersByTimeAsync(0);
        expect(seen).toEqual(["a", "b"]);
        current = "c";
        void projection.request("selection");
        await vi.advanceTimersByTimeAsync(BURST_MS);
        expect(seen).toEqual(["a", "b"]);
        current = "d";
        void projection.request("selection");
        reads[first]!.resolve();
        await vi.advanceTimersByTimeAsync(0);
        expect(seen).toEqual(["a", "b", "d"]);
        reads[1 - first]!.resolve();
        await done;
      } finally {
        projection.dispose();
        vi.useRealTimers();
      }
    },
  );

  it.each(["sessionDelta", "sessionEvent"] as const)(
    "keeps the previous turn's list read on selection during %s",
    async (scope) => {
      vi.useFakeTimers();
      let selected = "a";
      const closed = deferred();
      const refreshSnapshot = vi.fn(async () => {});
      const projection = controller({
        currentSessionId: () => selected,
        refreshSnapshot,
        readSessionUpdate: async () => {
          await closed.promise;
          return null;
        },
        refreshSession: async (id) => {
          if (id === "a") await closed.promise;
          return null;
        },
      });
      try {
        const done = projection.request(scope);
        await vi.advanceTimersByTimeAsync(BURST_MS);
        selected = "b";
        void projection.request("selection");
        await vi.advanceTimersByTimeAsync(0);
        await done;
        expect(refreshSnapshot).toHaveBeenCalledOnce();
      } finally {
        closed.resolve();
        projection.dispose();
        vi.useRealTimers();
      }
    },
  );

  it.each(["queued", "deferred"])(
    "pays the old turn's %s list read when selecting a new session",
    async (phase) => {
      vi.useFakeTimers();
      const refreshSnapshot = vi.fn(async () => {});
      let selected = "a";
      const projection = controller({
        currentSessionId: () => selected,
        readSessionUpdate: async () => 700,
        refreshSnapshot,
      });
      try {
        void projection.request("sessionDelta");
        if (phase === "deferred") await vi.advanceTimersByTimeAsync(BURST_MS);
        selected = "b";
        await projection.request("selection");
        await vi.runOnlyPendingTimersAsync();
        expect(refreshSnapshot).toHaveBeenCalledOnce();
      } finally {
        projection.dispose();
        vi.useRealTimers();
      }
    },
  );

  it("does not delay a phone selection behind a burst or a live update", async () => {
    vi.useFakeTimers();
    const live = deferred();
    const readSessionUpdate = vi.fn(async () => {
      await live.promise;
      return 0;
    });
    const refreshSession = vi.fn(async (_session: string | null) => null);
    const refreshSnapshot = vi.fn(async () => {});
    let selected = "a";
    const projection = controller({
      currentSessionId: () => selected,
      refreshSession,
      readSessionUpdate,
      refreshSnapshot,
    });
    try {
      const first = projection.request("snapshot");
      void projection.request("selection");
      await vi.advanceTimersByTimeAsync(0);
      expect(refreshSession).toHaveBeenCalledWith("a");
      await first;
      const update = projection.request("storeUpdate");
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(readSessionUpdate).toHaveBeenCalledOnce();
      selected = "b";
      void projection.request("selection");
      await vi.advanceTimersByTimeAsync(0);
      expect(refreshSession).toHaveBeenLastCalledWith("b");
      expect(refreshSnapshot).toHaveBeenCalledTimes(2);
      live.resolve();
      await update;
      await vi.advanceTimersByTimeAsync(BURST_MS);
      expect(refreshSession).toHaveBeenCalledTimes(2);
    } finally {
      live.resolve();
      projection.dispose();
      vi.useRealTimers();
    }
  });

  it("settles a coalesced update burst once its shared snapshot refresh has finished", async () => {
    const session = deferred();
    const fleet = deferred();
    const refreshSession = vi.fn(async () => {
      await session.promise;
      return null;
    });
    const refreshSnapshot = vi.fn(async () => fleet.promise);
    const projection = controller({ refreshSession, refreshSnapshot });
    let settled = false;
    const first = projection.request("full").then(() => {
      settled = true;
    });
    await vi.waitFor(() => expect(refreshSession).toHaveBeenCalledTimes(1));
    for (let index = 0; index < 256; index++) {
      void projection.request("full");
    }

    session.resolve();
    await vi.waitFor(() => expect(refreshSession).toHaveBeenCalledTimes(2));
    expect(settled).toBe(false);
    fleet.resolve();
    await first;
    expect(refreshSnapshot).toHaveBeenCalledTimes(2);
  });

  it("coalesces a synchronous delta wave and serializes one trailing wave", async () => {
    const passes = [deferred(), deferred()];
    const readSessionUpdate = vi.fn(async () => {
      const pass = passes[readSessionUpdate.mock.calls.length - 1];
      await pass.promise;
      return null;
    });
    const projection = controller({ readSessionUpdate });

    const first = projection.request("sessionDelta");
    void projection.request("sessionDelta");
    expect(readSessionUpdate).toHaveBeenCalledTimes(0);
    await vi.waitFor(() => expect(readSessionUpdate).toHaveBeenCalledTimes(1));
    void projection.request("sessionDelta");

    passes[0].resolve();
    await vi.waitFor(() => expect(readSessionUpdate).toHaveBeenCalledTimes(2));
    passes[1].resolve();
    await first;
    expect(readSessionUpdate).toHaveBeenCalledTimes(2);
  });

  it("lets a full session projection supersede a queued live delta", async () => {
    const calls: string[] = [];
    const projection = controller({
      refreshSnapshot: vi.fn(async () => {
        calls.push("snapshot");
      }),
      refreshSession: vi.fn(async () => {
        calls.push("session");
        return null;
      }),
      readSessionUpdate: vi.fn(async () => {
        calls.push("delta");
        return null;
      }),
    });

    const delta = projection.request("sessionDelta");
    const full = projection.request("full");
    await Promise.all([delta, full]);

    expect(calls).toEqual(["session", "snapshot"]);
  });

  it("projects the selected chat before a slow fleet refresh on foreground", async () => {
    const fleet = deferred();
    const refreshSession = vi.fn(async () => null);
    const refreshSnapshot = vi.fn(async () => fleet.promise);
    const projection = controller({ refreshSession, refreshSnapshot });

    const refresh = projection.request("full");
    try {
      await vi.waitFor(() => expect(refreshSnapshot).toHaveBeenCalledTimes(1));
      expect(refreshSession).toHaveBeenCalledExactlyOnceWith("session-1");
    } finally {
      fleet.resolve();
      await refresh;
    }
  });

  it("keeps session updates moving while a fleet refresh is blocked", async () => {
    const fleet = deferred();
    const refreshSnapshot = vi.fn(async () => fleet.promise);
    const refreshSession = vi.fn(async () => null);
    const projection = controller({ refreshSnapshot, refreshSession });
    const first = projection.request("snapshot");
    await vi.waitFor(() => expect(refreshSnapshot).toHaveBeenCalledTimes(1));
    await projection.request("session");
    expect(refreshSession).toHaveBeenCalledExactlyOnceWith("session-1");
    fleet.resolve();
    await first;
  });

  it("coalesces fleet reads without blocking session completion", async () => {
    const fleet = deferred();
    const refreshSnapshot = vi.fn(async () => fleet.promise);
    const refreshSession = vi.fn(
      async () => ({ turnState: "completed" }) as DesktopSessionSnapshot,
    );
    const projection = controller({ refreshSnapshot, refreshSession });
    const first = projection.request("snapshot");
    await vi.waitFor(() => expect(refreshSnapshot).toHaveBeenCalledTimes(1));
    const terminal = projection.request("sessionEvent");
    await vi.waitFor(() => expect(refreshSession).toHaveBeenCalledTimes(1));
    expect(refreshSnapshot).toHaveBeenCalledTimes(1);
    fleet.resolve();
    await Promise.all([first, terminal]);
    expect(refreshSnapshot).toHaveBeenCalledTimes(2);
  });

  it("still refreshes the bounded session when the fleet snapshot fails", async () => {
    const error = new Error("snapshot unavailable");
    const refreshSession = vi.fn(async () => null);
    const onError = vi.fn();
    const projection = controller({
      refreshSnapshot: vi.fn(async () => {
        throw error;
      }),
      refreshSession,
      onError,
    });

    await projection.request("full");

    expect(onError).toHaveBeenCalledExactlyOnceWith(error);
    expect(refreshSession).toHaveBeenCalledExactlyOnceWith("session-1");
  });

  it("promotes a rejected delta to one bounded session projection", async () => {
    const readSessionUpdate = vi.fn(async () => 0);
    const refreshSession = vi.fn(async () => null);
    const projection = controller({ readSessionUpdate, refreshSession });

    await projection.request("sessionDelta");

    expect(readSessionUpdate).toHaveBeenCalledTimes(1);
    expect(refreshSession).toHaveBeenCalledExactlyOnceWith("session-1");
  });

  it("refreshes the fleet when a delta fallback observes terminal completion", async () => {
    const refreshSnapshot = vi.fn(async () => {});
    const projection = controller({
      refreshSnapshot,
      readSessionUpdate: async () => 0,
      refreshSession: async () =>
        ({ turnState: "completed" }) as DesktopSessionSnapshot,
    });
    await projection.request("sessionDelta");
    expect(refreshSnapshot).toHaveBeenCalledTimes(1);
  });

  /* a store update for a tracked turn owes the session list a read once the
     turn ends; a session read requested beside it covers the update's delta,
     and must pay that read too when it finds the turn ended */
  it("refreshes the fleet when a delta merged into a session read observes terminal completion", async () => {
    const refreshSnapshot = vi.fn(async () => {});
    const refreshSession = vi.fn(
      async () => ({ turnState: "completed" }) as DesktopSessionSnapshot,
    );
    const projection = controller({
      refreshSnapshot,
      refreshSession,
      readSessionUpdate: async () => 0,
    });
    const session = projection.request("session");
    const delta = projection.request("sessionDelta");
    await Promise.all([session, delta]);
    expect(refreshSession).toHaveBeenCalledTimes(1);
    expect(refreshSnapshot).toHaveBeenCalledTimes(1);
  });

  it("refreshes the index once after a terminal session event projection", async () => {
    const refreshSnapshot = vi.fn(async () => {});
    const refreshSession = vi.fn(async () => {
      return { turnState: "completed" } as DesktopSessionSnapshot;
    });
    const projection = controller({ refreshSnapshot, refreshSession });

    await projection.request("sessionEvent");

    expect(refreshSession).toHaveBeenCalledTimes(1);
    expect(refreshSnapshot).toHaveBeenCalledTimes(1);
  });

  it("finishes the terminal index refresh even when request tracking disposes", async () => {
    const terminal = deferred();
    const refreshSnapshot = vi.fn(async () => {});
    const refreshSession = vi.fn(async () => {
      await terminal.promise;
      return { turnState: "completed" } as DesktopSessionSnapshot;
    });
    const projection = controller({ refreshSnapshot, refreshSession });

    const request = projection.request("sessionEvent");
    await vi.waitFor(() => expect(refreshSession).toHaveBeenCalledTimes(1));
    projection.dispose();
    terminal.resolve();
    await request;

    expect(refreshSnapshot).toHaveBeenCalledTimes(1);
  });

  it("does not refresh the fleet index when selecting an already terminal session", async () => {
    const refreshSnapshot = vi.fn(async () => {});
    const refreshSession = vi.fn(async () => {
      return { turnState: "completed" } as DesktopSessionSnapshot;
    });
    const projection = controller({ refreshSnapshot, refreshSession });

    await projection.request("session");

    expect(refreshSession).toHaveBeenCalledTimes(1);
    expect(refreshSnapshot).not.toHaveBeenCalled();
  });

  it("continues a waiting streak only for a re-read no other request joins", async () => {
    const pass = deferred();
    const refreshSession = vi.fn(async () => null);
    const rereadSession = vi.fn(async () => null);
    const readSessionUpdate = vi.fn(async () => {
      await pass.promise;
      return null;
    });
    const projection = controller({
      refreshSession,
      rereadSession,
      readSessionUpdate,
    });
    void projection.request("sessionDelta");
    await vi.waitFor(() => expect(readSessionUpdate).toHaveBeenCalledTimes(1));
    void projection.request("reread");
    const done = projection.request("session");
    pass.resolve();
    await done;
    expect(refreshSession).toHaveBeenCalledTimes(1);
    expect(rereadSession).not.toHaveBeenCalled();
    await projection.request("reread");
    expect(rereadSession).toHaveBeenCalledTimes(1);
    expect(refreshSession).toHaveBeenCalledTimes(1);
  });

  it("drops queued trailing work when disposed", async () => {
    const pass = deferred();
    const readSessionUpdate = vi.fn(async () => {
      await pass.promise;
      return null;
    });
    const refreshSession = vi.fn(async () => null);
    const projection = controller({ readSessionUpdate, refreshSession });

    const active = projection.request("sessionDelta");
    await vi.waitFor(() => expect(readSessionUpdate).toHaveBeenCalledTimes(1));
    void projection.request("session");
    projection.dispose();
    pass.resolve();
    await active;

    expect(refreshSession).not.toHaveBeenCalled();
  });

  it("reads an update it could not read yet in full once the gap ends, never dropping it", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const readSessionUpdate = vi.fn(async (): Promise<number | null> => 700);
      const refreshSession = vi.fn(async () => null);
      const projection = controller({ readSessionUpdate, refreshSession });

      await requested(projection, "sessionDelta");
      await requested(projection, "sessionDelta");
      expect(readSessionUpdate).toHaveBeenCalledTimes(2);
      expect(refreshSession).not.toHaveBeenCalled();

      await vi.advanceTimersByTimeAsync(699);
      expect(refreshSession).not.toHaveBeenCalled();
      await vi.advanceTimersByTimeAsync(1);
      expect(refreshSession).toHaveBeenCalledExactlyOnceWith("session-1");
      await vi.advanceTimersByTimeAsync(5_000);
      expect(refreshSession).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("lets a full read that starts after an update pay the read it was owed", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const refreshSession = vi.fn(async () => null);
      const projection = controller({
        readSessionUpdate: vi.fn(async (): Promise<number | null> => 700),
        refreshSession,
      });

      await requested(projection, "sessionDelta");
      await requested(projection, "session");
      expect(refreshSession).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(5_000);
      expect(refreshSession).toHaveBeenCalledTimes(1);

      await requested(projection, "sessionDelta");
      projection.dispose();
      await vi.advanceTimersByTimeAsync(5_000);
      expect(refreshSession).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("refreshes the index on a store update and paces the shown session's read", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const refreshSnapshot = vi.fn(async () => {});
      const readSessionUpdate = vi.fn(async (): Promise<number | null> => 700);
      const refreshSession = vi.fn(
        async () => ({ turnState: "completed" }) as DesktopSessionSnapshot,
      );
      const projection = controller({
        refreshSnapshot,
        readSessionUpdate,
        refreshSession,
      });

      for (let i = 0; i < 5; i++) await requested(projection, "storeUpdate");
      expect(refreshSnapshot).toHaveBeenCalledTimes(5);
      expect(readSessionUpdate).toHaveBeenCalledTimes(5);
      expect(refreshSession).not.toHaveBeenCalled();

      await vi.advanceTimersByTimeAsync(700);
      expect(refreshSession).toHaveBeenCalledExactlyOnceWith("session-1");
      /* the update refreshed the index already; a terminal session read
         owes it no second refresh */
      expect(refreshSnapshot).toHaveBeenCalledTimes(5);

      readSessionUpdate.mockResolvedValue(0);
      await requested(projection, "storeUpdate");
      expect(refreshSession).toHaveBeenCalledTimes(2);
      expect(refreshSnapshot).toHaveBeenCalledTimes(6);
    } finally {
      vi.useRealTimers();
    }
  });

  it("defers a store update's session read while the caller holds it, but not the index", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      let deferred = false;
      const refreshSnapshot = vi.fn(async () => {});
      const readSessionUpdate = vi.fn(async (): Promise<number | null> => 700);
      const refreshSession = vi.fn(async () => null);
      const projection = controller({
        refreshSnapshot,
        readSessionUpdate,
        refreshSession,
        defersUpdates: () => deferred,
      });

      await requested(projection, "storeUpdate");
      expect(readSessionUpdate).toHaveBeenCalledTimes(1);
      deferred = true;
      await requested(projection, "storeUpdate");
      await vi.advanceTimersByTimeAsync(60_000);
      expect(readSessionUpdate).toHaveBeenCalledTimes(1);
      expect(refreshSession).not.toHaveBeenCalled();
      expect(refreshSnapshot).toHaveBeenCalledTimes(2);

      deferred = false;
      await requested(projection, "full");
      expect(refreshSession).toHaveBeenCalledExactlyOnceWith("session-1");
    } finally {
      vi.useRealTimers();
    }
  });

  it("clears the bounded React session projection when selection is empty", async () => {
    const refreshSession = vi.fn(async () => null);
    const refreshSnapshot = vi.fn(async () => {});
    const projection = controller({
      currentSessionId: () => null,
      refreshSession,
      refreshSnapshot,
    });

    await projection.request("session");

    expect(refreshSession).toHaveBeenCalledExactlyOnceWith(null);
    expect(refreshSnapshot).toHaveBeenCalledTimes(1);
  });
});

describe("desktopUpdateRefreshScope", () => {
  it("uses ordinary store wakes to probe the canonical live cursor", () => {
    expect(desktopUpdateRefreshScope("health", "session-1", "request-1")).toBe(
      "snapshot",
    );
    expect(desktopUpdateRefreshScope("health", "session-1", "request-1", false)).toBe(
      "snapshot",
    );
    expect(desktopUpdateRefreshScope("store", "session-1", "request-1")).toBe(
      "storeUpdate",
    );
    expect(desktopUpdateRefreshScope("store", "session-1", null)).toBe("storeUpdate");
    expect(desktopUpdateRefreshScope("store", null, null)).toBe("full");
    expect(desktopUpdateRefreshScope("config", "session-1", null)).toBe("full");
    expect(desktopUpdateRefreshScope("config", null, null)).toBe("full");
  });

  it("reads the list on an update that changed a row while the open session's turn is followed", () => {
    expect(desktopUpdateRefreshScope("store", "session-1", "request-1")).toBe(
      "storeUpdate",
    );
    expect(
      desktopUpdateRefreshScope("store", "session-1", "request-1", false, false),
    ).toBe("sessionDelta");
    expect(desktopUpdateRefreshScope("config", "session-1", "request-1")).toBe("full");
  });

  it("reads a store change for a session not shown yet at once", () => {
    expect(desktopUpdateRefreshScope("store", "session-1", null, true)).toBe("full");
  });

  it("re-reads a session waiting on its node when its pairing changes", () => {
    expect(desktopUpdateRefreshScope("health", "session-1", "request-1", true)).toBe(
      "full",
    );
    expect(desktopUpdateRefreshScope("health", "session-1", null, true)).toBe("full");
    expect(desktopUpdateRefreshScope("health", null, null, true)).toBe("snapshot");
  });
});

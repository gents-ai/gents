import { beforeAll, describe, expect, it, vi } from "vitest";

import type {
  DeploymentOperationalState,
  DesktopClientSnapshot,
  DesktopSessionSnapshot,
  OperationalStatus,
  SessionRowsView,
} from "@source-inc/gents-desktop-client";
import { BridgeInvokeError } from "@source-inc/gents-desktop-client";
import {
  UNREGISTERED_READ_MS,
  startClientObservation,
} from "../../src/hooks/clientObservation";
import { BURST_MS } from "../../src/hooks/projectionController";
import { waitingRereadDelay } from "../../src/hooks/sessionReads";
import { readSession, writeSession } from "../../src/hooks/sessionStore";
import { node, testApp } from "../app-fixture";
import { sessionSnapshot, userMessage } from "../timeline-fixture";
import {
  projectSessionLoadingStatus,
  selectionMatches,
  type SessionLoadState,
  type SessionLoadingStatus,
} from "../../src/lib/loadingStatus";
import { runLeanGeneratorJson } from "./leanGenerator";

type Blocker = {
  layer: OperationalStatus["layer"];
  kind: OperationalStatus["kind"];
  refused: boolean;
  label: string;
  detail: string;
  configureInference: boolean;
};

type StatusRow = {
  selected: boolean;
  sessionMatches: boolean;
  loadMatches: boolean;
  phase: SessionLoadState["phase"];
  error: string | null;
  found: boolean | null;
  reread: boolean;
  blocker: Blocker | null;
  expected: SessionLoadingStatus | null;
};

type Reply = "found" | "missing" | "pending" | "failed" | "refused" | "mismatch";
type RowsReply = "rows" | "failed" | "refused";

type Act =
  | { kind: "select"; drop: boolean }
  | { kind: "notice" | "fire" | "retry" | "drop" | "stop" | "restart" | "elapse" }
  | { kind: "complete"; reply: Reply }
  | { kind: "preview"; reply: RowsReply };

type Observation = {
  selected: number;
  status: Pick<SessionLoadingStatus, "layer" | "phase" | "title" | "action"> | null;
  loadPhase: SessionLoadState["phase"];
  load: number | null;
  reread: boolean | null;
  reading: boolean;
  shown: number | null;
  rows: number | null;
};

type Cases = {
  statuses: StatusRow[];
  operational: StatusRow[];
  matches: {
    sameSession: boolean;
    selectedNode: string | null;
    targetNode: string | null;
    expected: boolean;
  }[];
  rereadBudget: number;
  rereads: { used: number; armed: boolean }[];
  traces: { acts: Act[]; obs: Observation[] }[];
};

const SELECTED = "session-selected";
const OTHER = "session-other";
const NODE = "did:key:node-0";

function operational(blocker: Blocker | null): DeploymentOperationalState | null {
  if (!blocker) return null;
  const admissionBlocker: OperationalStatus = {
    kind: blocker.kind,
    layer: blocker.layer,
    reason: blocker.refused ? "refused" : "modeled",
    label: blocker.label,
    shortLabel: blocker.label,
    detail: blocker.detail,
    action: blocker.configureInference ? "configureInference" : null,
    animated: false,
  };
  return { admissionBlocker } as unknown as DeploymentOperationalState;
}

/* the modeled match facts become real ids, so the production match runs */
function project(row: StatusRow) {
  return projectSessionLoadingStatus({
    selectedSessionId: row.selected ? SELECTED : null,
    selectedNodeDid: NODE,
    session: { sessionId: row.sessionMatches ? SELECTED : OTHER, nodeDid: NODE },
    sessionLoad: {
      phase: row.phase,
      sessionId: row.loadMatches ? SELECTED : OTHER,
      nodeDid: NODE,
      found: row.found,
      error: row.error,
      reread: row.reread,
    },
    operationalState: operational(row.blocker),
  });
}

const sessionOf = (n: number) => `session-${n}`;
const numberOf = (id: string | null | undefined) =>
  id?.startsWith("session-") ? Number(id.slice("session-".length)) : null;

const RUNNING = {
  bootstrap: { clientStateExists: true, savedRuntimes: [] },
  client: {
    deployments: [
      node({
        nodeDid: NODE,
        sessions: [0, 1].map((n) => ({
          sessionId: sessionOf(n),
          nodeDid: NODE,
          requesterDid: null,
        })),
      }),
    ],
  },
} as unknown as DesktopClientSnapshot;
const STOPPED = { ...RUNNING, client: null } as unknown as DesktopClientSnapshot;

const REPLY_CODES: Partial<Record<Reply, string>> = {
  refused: "permissionDenied",
  pending: "projectionPending",
};

type Fetch<T = DesktopSessionSnapshot | null> = {
  sessionId: string;
  resolve: (value: T) => void;
  reject: (error: unknown) => void;
  settled: boolean;
};

function held<T>(fetches: Fetch<T>[], sessionId: string) {
  return new Promise<T>((resolve, reject) => {
    const fetch: Fetch<T> = {
      sessionId,
      settled: false,
      resolve: (value) => {
        fetch.settled = true;
        resolve(value);
      },
      reject: (error) => {
        fetch.settled = true;
        reject(error);
      },
    };
    fetches.push(fetch);
  });
}

const rowsOf = (sessionId: string): SessionRowsView => ({
  sessionId,
  nodeDid: NODE,
  rows: [userMessage({ itemKey: `${sessionId}-first`, content: "Hello" })],
  coveredFrom: null,
  coveredThrough: null,
  hasOlder: false,
  hasNewer: false,
  complete: true,
  unreadable: null,
  queryCount: 1,
});

/* The production observer, session reads and drain loop, driven through the
   bridge they read from: each session read waits for the trace to answer it,
   registration and store events are the trace's notices, and the fake clock
   moves only where the model's does: `elapse` passes the drain loop's burst
   window, `fire` reaches the next timer, `restart` the registration deadline. */
async function replay(acts: Act[]): Promise<Observation[]> {
  const fetches: Fetch[] = [];
  const previews: Fetch<SessionRowsView | null>[] = [];
  let client = RUNNING;
  const api = new Proxy(
    {
      fetchDesktopSnapshot: vi.fn(async () => client),
      fetchSessionSnapshot: vi.fn((sessionId: string) => held(fetches, sessionId)),
      fetchSessionRows: vi.fn(({ sessionId }: { sessionId: string }) =>
        held(previews, sessionId),
      ),
    } as Record<string, unknown>,
    {
      get: (target, key: string) =>
        target[key] ?? (target[key] = vi.fn(async () => null)),
    },
  );
  const app = testApp({
    api,
    snapshot: RUNNING,
    selection: { nodeDid: NODE, sessionId: sessionOf(0) },
  });
  /* assigned inside the listener callback, so declared without narrowing */
  let registration = null as (() => void) | null;
  let listener = null as ((event: { reason?: string }) => Promise<void>) | null;
  const stop = startClientObservation(app, async (handler) => {
    await new Promise<void>((resolve) => {
      registration = resolve;
    });
    registration = null;
    listener = handler as typeof listener;
    return () => {
      if (listener === handler) listener = null;
    };
  });
  const flush = () => vi.advanceTimersByTimeAsync(0);
  const observe = (): Observation => {
    const { sessionId, nodeDid } = app.stores.selection.getState();
    const { load, preview } = app.stores.session.getState();
    const session = readSession(app.stores.session);
    const status = projectSessionLoadingStatus({
      selectedSessionId: sessionId,
      selectedNodeDid: nodeDid,
      session,
      sessionLoad: load,
      operationalState: null,
    });
    const loadMatches = load.sessionId === sessionId;
    const latest = fetches.at(-1);
    return {
      selected: numberOf(sessionId)!,
      status: status && {
        layer: status.layer,
        phase: status.phase,
        title: status.title,
        action: status.action,
      },
      loadPhase: load.phase,
      load: numberOf(load.sessionId),
      reread: loadMatches ? load.reread : null,
      reading: !!latest && !latest.settled,
      shown: numberOf(session?.sessionId),
      rows: numberOf(preview?.sessionId),
    };
  };
  const observed: Observation[] = [];
  try {
    /* the observer's first read: the model owes it from the start, and the
       observer requests it by its deadline when the trace has not registered;
       the model starts the replay once that request's window has passed */
    await vi.advanceTimersByTimeAsync(UNREGISTERED_READ_MS);
    await vi.advanceTimersByTimeAsync(BURST_MS);
    observed.push(observe());
    for (const act of acts) {
      switch (act.kind) {
        case "select": {
          if (act.drop) writeSession(app.stores.session, null);
          const next =
            numberOf(app.stores.selection.getState().sessionId) === 0 ? 1 : 0;
          app.stores.selection.setState({ sessionId: sessionOf(next) });
          break;
        }
        case "notice":
          if (registration) registration();
          /* the handler resolves once its read does, which the trace answers */
          else void listener?.({ reason: "store" });
          break;
        case "complete": {
          const fetch = fetches.at(-1)!;
          const code = REPLY_CODES[act.reply];
          if (code)
            fetch.reject(
              new BridgeInvokeError({
                code: code as never,
                message: `the runtime reports ${act.reply}`,
                retryable: true,
                endpoint: null,
              }),
            );
          else if (act.reply === "failed") fetch.reject(new Error("read failed"));
          else if (act.reply === "missing") fetch.resolve(null);
          else
            fetch.resolve(
              sessionSnapshot({
                sessionId: act.reply === "mismatch" ? "session-9" : fetch.sessionId,
                nodeDid: NODE,
              }),
            );
          break;
        }
        case "fire":
          await vi.advanceTimersToNextTimerAsync();
          break;
        case "retry": {
          /* what the status card's action runs */
          const selected = app.stores.selection.getState().sessionId;
          void Promise.all([
            app.actions.refreshSnapshot(),
            app.actions.refreshSession(selected),
          ]).catch(() => {});
          break;
        }
        case "drop":
          writeSession(app.stores.session, null);
          break;
        case "stop":
          client = STOPPED;
          app.stores.client.setState({ snapshot: STOPPED });
          /* the stopped observer's reads are answered and dropped */
          for (const fetch of fetches) if (!fetch.settled) fetch.resolve(null);
          break;
        case "restart":
          client = RUNNING;
          app.stores.client.setState({ snapshot: RUNNING });
          await vi.advanceTimersByTimeAsync(UNREGISTERED_READ_MS);
          break;
        case "elapse":
          await vi.advanceTimersByTimeAsync(BURST_MS);
          break;
        case "preview": {
          const fetch = previews.at(-1)!;
          if (act.reply === "rows") fetch.resolve(rowsOf(fetch.sessionId));
          else if (act.reply === "refused")
            fetch.reject(
              new BridgeInvokeError({
                code: "permissionDenied",
                message: "the runtime refuses this session",
                retryable: false,
                endpoint: null,
              }),
            );
          else fetch.reject(new Error("rows read failed"));
          break;
        }
      }
      await flush();
      observed.push(observe());
    }
  } finally {
    stop();
  }
  return observed;
}

describe("generated selected-session load status", () => {
  let cases: Cases;
  beforeAll(async () => {
    cases = await runLeanGeneratorJson<Cases>(
      "Proofs.Conformance.ClientSessionLoad:olean",
      "Proofs/Conformance/ClientSessionLoad.lean",
    );
  }, 300_000);

  it("drives the production projection, match and re-read budget with every Lean row", () => {
    expect(cases.statuses).toHaveLength(2016);
    expect(cases.operational).toHaveLength(280);
    for (const row of [...cases.statuses, ...cases.operational]) {
      expect(project(row), JSON.stringify(row)).toEqual(row.expected);
    }

    expect(cases.matches).toHaveLength(18);
    for (const row of cases.matches) {
      expect(
        selectionMatches(SELECTED, row.selectedNode, {
          sessionId: row.sameSession ? SELECTED : OTHER,
          nodeDid: row.targetNode,
        }),
      ).toBe(row.expected);
    }

    expect(cases.rereads).toHaveLength(cases.rereadBudget + 2);
    for (const row of cases.rereads) {
      expect(waitingRereadDelay(row.used) !== null).toBe(row.armed);
    }
  });

  it("replays every Lean follow-up trace through the observer, drain loop and session reads", async () => {
    expect(cases.traces.length).toBeGreaterThan(900);
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    try {
      for (const trace of cases.traces) {
        expect(trace.obs).toHaveLength(trace.acts.length + 1);
        const observed = await replay(trace.acts);
        for (const [step, expected] of trace.obs.entries())
          expect(observed[step], JSON.stringify({ acts: trace.acts, step })).toEqual(
            expected,
          );
      }
    } finally {
      vi.useRealTimers();
    }
  }, 600_000);
});

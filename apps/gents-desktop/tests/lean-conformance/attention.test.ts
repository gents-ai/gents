import { beforeEach, describe, expect, it } from "vitest";
import type { SessionSummary } from "@source-inc/gents-desktop-client";

import { sessionKeyOf } from "../../src/hooks/fleetStore";
import { resetSessionViews, seenMarks } from "../../src/ui/app/sessionViews";
import { attentionCount, sessionWaits } from "../../src/ui/lib/attention";
import type { SessionState } from "../../src/ui/lib/live";
import { loadLeanFamilyCases } from "./leanGenerator";

const NODE = "did:key:node";
const SINCE = "2026-12-01T00:00:00.000Z";
const AFTER = "2026-12-02T00:00:00.000Z";

/* a turn state the desktop reads as each of the model's turns */
const TURN_STATE: Record<SessionState, string> = {
  working: "running",
  waiting: "waitingForClaim",
  failed: "failed",
  stopped: "interrupted",
  finished: "completed",
};

type SessionCase = {
  turn: SessionState;
  worker: boolean;
  archived: boolean;
  unseen: boolean;
};

/** a session as each case describes it, its seen mark kept */
function sessionOf(input: SessionCase, sessionId: string) {
  const session = {
    sessionId,
    nodeDid: NODE,
    requesterDid: null,
    startedBy: input.worker ? { sessionId: "starter", nodeDid: NODE } : null,
    archivedAt: input.archived ? AFTER : null,
    latestRequestId: "r2",
    turnState: TURN_STATE[input.turn],
    updatedAt: AFTER,
  } as unknown as SessionSummary;
  /* unseen: the mark is of an earlier request */
  seenMarks.set(sessionKeyOf(session), {
    request: input.unseen ? "r1" : "r2",
    done: true,
  });
  return session;
}

describe("generated menu bar attention", () => {
  beforeEach(resetSessionViews);

  it("drives sessionWaits with every Lean case", async () => {
    const cases = await loadLeanFamilyCases<{
      input: SessionCase;
      expected: boolean;
    }>("families::attention_session_waits::cases()");
    expect(cases).toHaveLength(40);
    for (const { input, expected } of cases) {
      resetSessionViews();
      seenMarks.start(SINCE);
      expect(sessionWaits(sessionOf(input, "s1")), JSON.stringify(input)).toBe(
        expected,
      );
    }
  }, 600_000);

  it("drives attentionCount with every Lean case", async () => {
    const cases = await loadLeanFamilyCases<{
      input: {
        name: string;
        sessions: SessionCase[];
      };
      expected: number;
    }>("families::attention_waiting::cases()");
    expect(cases).toHaveLength(6);
    for (const { input, expected } of cases) {
      resetSessionViews();
      seenMarks.start(SINCE);
      const sessions = input.sessions.map((session, at) =>
        sessionOf(session, `s${at}`),
      );
      const fleet = {
        sessions: Object.fromEntries(sessions.map((s) => [sessionKeyOf(s), s])),
      };
      expect(attentionCount(fleet), input.name).toBe(expected);
    }
  }, 600_000);
});

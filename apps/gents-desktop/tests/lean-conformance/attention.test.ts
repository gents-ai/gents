import { beforeEach, describe, expect, it } from "vitest";
import type { MailboxItemView, SessionSummary } from "@source-inc/gents-desktop-client";

import { sessionKeyOf } from "../../src/hooks/fleetStore";
import { mailboxSeen, resetMailboxSeen } from "../../src/ui/app/mailboxSeen";
import { resetSessionViews, seenMarks } from "../../src/ui/app/sessionViews";
import { itemWaits, sessionWaits } from "../../src/ui/lib/attention";
import type { SessionState } from "../../src/ui/lib/live";
import { loadLeanFamilyCases } from "./leanGenerator";

const SINCE = "2026-12-01T00:00:00.000Z";
const BEFORE = "2026-11-30T00:00:00.000Z";
const AFTER = "2026-12-02T00:00:00.000Z";

/* a turn state the desktop reads as each of the model's turns */
const TURN_STATE: Record<SessionState, string> = {
  working: "running",
  waiting: "waitingForClaim",
  failed: "failed",
  stopped: "interrupted",
  finished: "completed",
};

describe("generated menu bar attention", () => {
  beforeEach(resetSessionViews);

  it("drives sessionWaits with every Lean case", async () => {
    const cases = await loadLeanFamilyCases<{
      input: {
        turn: SessionState;
        worker: boolean;
        archived: boolean;
        unseen: boolean;
      };
      expected: boolean;
    }>("families::attention_session_waits::cases()");
    expect(cases).toHaveLength(40);
    for (const { input, expected } of cases) {
      resetSessionViews();
      seenMarks.start(SINCE);
      const session = {
        sessionId: "s1",
        nodeDid: "did:key:node",
        requesterDid: null,
        startedBy: input.worker
          ? { sessionId: "starter", nodeDid: "did:key:node" }
          : null,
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
      expect(sessionWaits(session), JSON.stringify(input)).toBe(expected);
    }
  }, 600_000);

  it("drives itemWaits with every Lean case", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { pending: boolean; notice: boolean; opened: boolean; fresh: boolean };
      expected: boolean;
    }>("families::attention_item_waits::cases()");
    expect(cases).toHaveLength(16);
    for (const { input, expected } of cases) {
      const item = {
        itemId: "i1",
        nodeDid: "did:key:node",
        /* a notice that work finished, or something worth a look */
        kind: input.notice ? "finished" : "flag",
        status: input.pending ? "open" : "acted",
        createdAt: input.fresh ? AFTER : BEFORE,
      } as MailboxItemView;
      resetMailboxSeen();
      mailboxSeen.start(SINCE);
      if (input.opened) mailboxSeen.open([item]);
      expect(itemWaits(item, mailboxSeen.state()), JSON.stringify(input)).toBe(
        expected,
      );
    }
  }, 600_000);
});

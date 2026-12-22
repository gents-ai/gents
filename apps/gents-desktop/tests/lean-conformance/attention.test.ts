import { beforeEach, describe, expect, it } from "vitest";
import type { MailboxItemView, SessionSummary } from "@source-inc/gents-desktop-client";

import { sessionKeyOf } from "../../src/hooks/fleetStore";
import { mailboxSeen, resetMailboxSeen } from "../../src/ui/app/mailboxSeen";
import { resetSessionViews, seenMarks } from "../../src/ui/app/sessionViews";
import { attentionCount, itemWaits, sessionWaits } from "../../src/ui/lib/attention";
import type { SessionState } from "../../src/ui/lib/live";
import { loadLeanFamilyCases } from "./leanGenerator";

const NODE = "did:key:node";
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

type SessionCase = {
  turn: SessionState;
  worker: boolean;
  archived: boolean;
  unseen: boolean;
};
type ItemCase = { pending: boolean; notice: boolean; opened: boolean; fresh: boolean };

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

/** a mailbox item as each case describes it, opened here if it says so;
    one a session owns is its notice that it finished or failed */
function itemOf(input: ItemCase, itemId: string, sessionId: string | null = null) {
  const item = {
    itemId,
    nodeDid: NODE,
    targetNodeDid: NODE,
    sessionId,
    /* a notice that work finished, or something that asks a look */
    kind: input.notice ? "finished" : sessionId ? "failed" : "flag",
    status: input.pending ? "open" : "acted",
    createdAt: input.fresh ? AFTER : BEFORE,
  } as MailboxItemView;
  if (input.opened) mailboxSeen.open([item]);
  return item;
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

  it("drives itemWaits with every Lean case", async () => {
    const cases = await loadLeanFamilyCases<{
      input: ItemCase;
      expected: boolean;
    }>("families::attention_item_waits::cases()");
    expect(cases).toHaveLength(16);
    for (const { input, expected } of cases) {
      resetMailboxSeen();
      mailboxSeen.start(SINCE);
      const item = itemOf(input, "i1");
      expect(itemWaits(item, mailboxSeen.state()), JSON.stringify(input)).toBe(
        expected,
      );
    }
  }, 600_000);

  it("drives attentionCount with every Lean case", async () => {
    const cases = await loadLeanFamilyCases<{
      input: {
        name: string;
        threads: { session: SessionCase; notices: ItemCase[] }[];
        loose: ItemCase[];
      };
      expected: number;
    }>("families::attention_waiting::cases()");
    expect(cases).toHaveLength(12);
    for (const { input, expected } of cases) {
      resetSessionViews();
      seenMarks.start(SINCE);
      resetMailboxSeen();
      mailboxSeen.start(SINCE);
      const sessions = input.threads.map(({ session }, at) =>
        sessionOf(session, `s${at}`),
      );
      const items = [
        ...input.threads.flatMap(({ notices }, at) =>
          notices.map((notice, n) => itemOf(notice, `n${at}-${n}`, `s${at}`)),
        ),
        ...input.loose.map((item, at) => itemOf(item, `i${at}`)),
      ];
      const fleet = {
        sessions: Object.fromEntries(sessions.map((s) => [sessionKeyOf(s), s])),
        mailboxOf: { [NODE]: items },
        questionsOf: {},
      };
      expect(attentionCount(fleet), input.name).toBe(expected);
    }
  }, 600_000);
});

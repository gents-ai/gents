import { beforeEach, describe, expect, it } from "vitest";

import type { SessionKey } from "../../src/hooks/fleetStore";
import { resetSessionViews, seenMarks } from "../../src/ui/app/sessionViews";
import {
  createWithdrawals,
  sessionSeen,
  withdrawalDefaults,
  type About,
  type Settled,
} from "../../src/ui/lib/notify/withdraw";
import { loadLeanFamilyCases } from "./leanGenerator";

const NODE = "did:key:node";

type SessionLook = {
  marked: boolean;
  same: boolean;
  done: boolean;
  moved: boolean;
  after: boolean;
};
type Post = {
  place: number;
  outcome: "taken" | "failed" | "unanswered";
  sessions: SessionLook[];
};

/* the mark a session look has when its notice is posted, and at the sweep:
   on the announced request "r1", one from before it ("r0"), or one after it
   ("r2") */
const marksOf = ({ marked, same, done, moved }: SessionLook) => {
  if (!marked) return { before: null, after: null };
  if (same)
    return {
      before: moved ? null : { request: "r1", done: false },
      after: { request: "r1", done },
    };
  return moved
    ? { before: null, after: { request: "r2", done } }
    : { before: { request: "r0", done }, after: { request: "r0", done } };
};

describe("generated notice withdrawal", () => {
  beforeEach(() => {
    resetSessionViews();
  });

  it("decides a session seen as the model does", async () => {
    const cases = await loadLeanFamilyCases<{ input: SessionLook; expected: boolean }>(
      "families::client_shell_notice_withdrawal_session_seen::cases()",
    );
    expect(cases).toHaveLength(32);
    for (const { input, expected } of cases)
      expect(
        sessionSeen(input.marked, input.same, input.done, input.moved, input.after),
        JSON.stringify(input),
      ).toBe(expected);
  }, 600_000);

  it("withdraws through the ledger the notices the model sweeps", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { name: string; posts: Post[] };
      expected: number[];
    }>("families::client_shell_notice_withdrawal_sweeps::cases()");
    expect(cases).toHaveLength(12);
    for (const { input, expected } of cases) {
      resetSessionViews();
      const withdrawals = createWithdrawals(withdrawalDefaults());
      const withdrawn: number[] = [];
      const looks: (() => void)[] = [];
      input.posts.forEach((post, n) => {
        const announces: About[] = post.sessions.map((look, at) => {
          const session: SessionKey = `${NODE}\u0000s${n}-${at}\u0000`;
          const { before, after } = marksOf(look);
          if (before) seenMarks.set(session, before);
          if (after) looks.push(() => seenMarks.set(session, after));
          return { session, request: "r1", after: look.after };
        });
        const outcome: Settled =
          post.outcome === "taken"
            ? {
                withdraw: async () => {
                  withdrawn.push(n);
                },
              }
            : post.outcome === "failed"
              ? false
              : "unanswered";
        withdrawals.posting(`p${post.place}`, announces)(outcome);
      });
      for (const look of looks) look();
      withdrawals.stop();
      expect(
        withdrawn.sort((a, b) => a - b),
        input.name,
      ).toEqual(expected);
    }
  }, 600_000);
});

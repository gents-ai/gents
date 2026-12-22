import { beforeEach, describe, expect, it } from "vitest";
import { createStore } from "zustand/vanilla";
import type {
  MailboxItemView,
  QuestionView,
  SessionSummary,
} from "@source-inc/gents-desktop-client";

import type {
  FleetState,
  FleetStore,
  NodeView,
  SessionKey,
} from "../../src/hooks/fleetStore";
import { mailboxSeen, resetMailboxSeen } from "../../src/ui/app/mailboxSeen";
import { resetSessionViews, seenMarks } from "../../src/ui/app/sessionViews";
import {
  asksNode,
  createWithdrawals,
  itemSeen,
  itemSettled,
  mailboxListed,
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
type ItemLook = {
  opened: boolean;
  node_listed: boolean;
  refused: boolean;
  shows_anything: boolean;
  still_open: boolean;
  terminal: boolean;
};
type Post = {
  place: number;
  outcome: "taken" | "failed" | "unanswered";
  sessions: SessionLook[];
  items: ItemLook[];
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

const itemOf = (nodeDid: string, itemId: string) =>
  ({ itemId, nodeDid, status: "open" }) as MailboxItemView;

const questionOf = (nodeDid: string, questionId: string) =>
  ({ questionId, nodeDid, status: "open", answered: false }) as QuestionView;

/* each item on a node of its own, which also lists a session, so changing
   the node touches only that item */
type Fleet = Pick<FleetState, "nodes" | "sessionsOf" | "mailboxOf" | "questionsOf">;

const withNode = (fleet: Fleet, nodeDid: string): Fleet => ({
  nodes: { ...fleet.nodes, [nodeDid]: { nodeDid } as NodeView },
  sessionsOf: { ...fleet.sessionsOf, [nodeDid]: [{ nodeDid } as SessionSummary] },
  mailboxOf: { ...fleet.mailboxOf, [nodeDid]: fleet.mailboxOf[nodeDid] ?? [] },
  questionsOf: { ...fleet.questionsOf, [nodeDid]: fleet.questionsOf[nodeDid] ?? [] },
});

const withoutNode = (fleet: Fleet, nodeDid: string): Fleet => {
  const { [nodeDid]: _node, ...nodes } = fleet.nodes;
  const { [nodeDid]: _sessions, ...sessionsOf } = fleet.sessionsOf;
  const { [nodeDid]: _items, ...mailboxOf } = fleet.mailboxOf;
  const { [nodeDid]: _questions, ...questionsOf } = fleet.questionsOf;
  return { nodes, sessionsOf, mailboxOf, questionsOf };
};

const refusedNode = (fleet: Fleet, nodeDid: string): Fleet => ({
  ...fleet,
  nodes: {
    ...fleet.nodes,
    [nodeDid]: { nodeDid, runtimeConnection: "refused" } as NodeView,
  },
});

const emptiedNode = (fleet: Fleet, nodeDid: string): Fleet => ({
  ...fleet,
  sessionsOf: { ...fleet.sessionsOf, [nodeDid]: [] },
  mailboxOf: { ...fleet.mailboxOf, [nodeDid]: [] },
  questionsOf: { ...fleet.questionsOf, [nodeDid]: [] },
});

/* an item listed open on its node, or no longer: a mailbox item, or a
   question put to this reader */
const withItem = (
  fleet: Fleet,
  nodeDid: string,
  itemId: string,
  open: boolean,
  question: boolean,
): Fleet => {
  if (question) {
    const others = (fleet.questionsOf[nodeDid] ?? []).filter(
      (q) => q.questionId !== itemId,
    );
    return {
      ...fleet,
      questionsOf: {
        ...fleet.questionsOf,
        [nodeDid]: open ? [...others, questionOf(nodeDid, itemId)] : others,
      },
    };
  }
  const others = (fleet.mailboxOf[nodeDid] ?? []).filter((m) => m.itemId !== itemId);
  return {
    ...fleet,
    mailboxOf: {
      ...fleet.mailboxOf,
      [nodeDid]: open ? [...others, itemOf(nodeDid, itemId)] : others,
    },
  };
};

/* the fleet a look leaves an item's node in */
const lookedAt = (
  fleet: Fleet,
  nodeDid: string,
  itemId: string,
  look: ItemLook,
  question: boolean,
) => {
  if (!look.shows_anything) {
    expect(look.still_open, "an empty mailbox lists no item").toBe(false);
    return emptiedNode(fleet, nodeDid);
  }
  const then = withItem(fleet, nodeDid, itemId, look.still_open, question);
  if (!look.node_listed) return withoutNode(then, nodeDid);
  return look.refused ? refusedNode(then, nodeDid) : then;
};

describe("generated notice withdrawal", () => {
  beforeEach(() => {
    resetSessionViews();
    resetMailboxSeen();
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

  it("decides a mailbox listed as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { node_listed: boolean; refused: boolean; shows_anything: boolean };
      expected: boolean;
    }>("families::client_shell_notice_withdrawal_mailbox_listed::cases()");
    expect(cases).toHaveLength(8);
    for (const { input, expected } of cases)
      expect(
        mailboxListed(input.node_listed, input.refused, input.shows_anything),
        JSON.stringify(input),
      ).toBe(expected);
  }, 600_000);

  it("decides when to ask the node as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { listed: boolean; still_open: boolean };
      expected: boolean;
    }>("families::client_shell_notice_withdrawal_asks_node::cases()");
    expect(cases).toHaveLength(4);
    for (const { input, expected } of cases)
      expect(asksNode(input.listed, input.still_open), JSON.stringify(input)).toBe(
        expected,
      );
  }, 600_000);

  it("decides an item settled as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { listed: boolean; still_open: boolean; terminal: boolean };
      expected: boolean;
    }>("families::client_shell_notice_withdrawal_item_settled::cases()");
    expect(cases).toHaveLength(8);
    for (const { input, expected } of cases)
      expect(
        itemSettled(input.listed, input.still_open, input.terminal),
        JSON.stringify(input),
      ).toBe(expected);
  }, 600_000);

  it("decides an item seen as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { opened: boolean; settled: boolean };
      expected: boolean;
    }>("families::client_shell_notice_withdrawal_item_seen::cases()");
    expect(cases).toHaveLength(4);
    for (const { input, expected } of cases)
      expect(itemSeen(input.opened, input.settled), JSON.stringify(input)).toBe(
        expected,
      );
  }, 600_000);

  it.each([
    ["mailbox items", false],
    ["questions", true],
  ])(
    "withdraws through the ledger the notices the model sweeps, for %s",
    async (_, question) => {
      const cases = await loadLeanFamilyCases<{
        input: { name: string; posts: Post[] };
        expected: number[];
      }>("families::client_shell_notice_withdrawal_sweeps::cases()");
      expect(cases).toHaveLength(17);
      for (const { input, expected } of cases) {
        resetSessionViews();
        resetMailboxSeen();
        const fleet: FleetStore = createStore(
          () =>
            ({
              nodes: {},
              sessionsOf: {},
              mailboxOf: {},
              questionsOf: {},
            }) as Fleet as unknown as FleetState,
        );
        const change = (to: (now: Fleet) => Fleet) =>
          fleet.setState(to(fleet.getState()));
        /* the items whose node reports them answered, dismissed or expired,
         and the answers on their way */
        const terminal = new Set<string>();
        const asks: Promise<boolean>[] = [];
        const withdrawals = createWithdrawals(
          withdrawalDefaults(fleet, (item) => {
            expect(item.question === true, "read as what it is").toBe(question);
            const answer = Promise.resolve(terminal.has(item.itemId));
            asks.push(answer);
            return answer;
          }),
        );
        const withdrawn: number[] = [];
        const looks: (() => void)[] = [];
        input.posts.forEach((post, n) => {
          const announces: About[] = [
            ...post.sessions.map((look, at) => {
              const session: SessionKey = `${NODE}\u0000s${n}-${at}\u0000`;
              const { before, after } = marksOf(look);
              if (before) seenMarks.set(session, before);
              if (after) looks.push(() => seenMarks.set(session, after));
              return { session, request: "r1", after: look.after };
            }),
            ...post.items.map((look, at) => {
              const nodeDid = `did:key:node-${n}-${at}`;
              const itemId = `i${n}-${at}`;
              if (look.terminal) terminal.add(itemId);
              /* listed open as its event is made, and as it stands at the
               sweep already before its post starts */
              change((now) =>
                withItem(withNode(now, nodeDid), nodeDid, itemId, true, question),
              );
              change((now) => lookedAt(now, nodeDid, itemId, look, question));
              if (look.opened)
                looks.push(() => mailboxSeen.open([itemOf(nodeDid, itemId)]));
              return {
                item: {
                  nodeDid,
                  itemId,
                  ...(question ? { question: true as const } : {}),
                },
              };
            }),
          ];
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
        while (asks.length > 0) await Promise.all(asks.splice(0));
        withdrawals.stop();
        expect(
          withdrawn.sort((a, b) => a - b),
          input.name,
        ).toEqual(expected);
      }
    },
    600_000,
  );
});

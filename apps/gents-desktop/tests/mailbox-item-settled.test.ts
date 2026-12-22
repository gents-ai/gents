import { describe, expect, it } from "vitest";
import type {
  MailboxItemObservation,
  QuestionObservation,
} from "@source-inc/gents-desktop-client";
import type { ClientStore } from "../src/hooks/clientStore";
import { settledAtNodeVia } from "../src/hooks/mailboxItemSettled";

const ITEM = { nodeDid: "did:key:node", itemId: "q" };

const clientOf = (state: {
  starting?: boolean;
  stopping?: boolean;
  clientDid?: string | null;
}) =>
  ({
    getState: () => ({
      starting: state.starting ?? false,
      stopping: state.stopping ?? false,
      snapshot:
        state.clientDid === undefined
          ? null
          : { client: { clientDid: state.clientDid } },
    }),
  }) as unknown as ClientStore;

const unasked = async (): Promise<QuestionObservation | null> => {
  throw new Error("a mailbox item is never read as a question");
};

const observed = (
  terminal: boolean,
  item: { nodeDid: string; itemId: string } = ITEM,
) => ({ terminal, item }) as unknown as MailboxItemObservation;

describe("asking a node whether an item was settled", () => {
  it("reads the item as this client, and settles it only on its own terminal state", async () => {
    const reads: unknown[] = [];
    const ask = (observation: MailboxItemObservation | null) =>
      settledAtNodeVia(
        {
          observeMailboxItem: async (read) => {
            reads.push(read);
            return observation;
          },
          observeQuestion: unasked,
        },
        clientOf({ clientDid: "did:key:client" }),
      )(ITEM);
    expect(await ask(observed(true))).toBe(true);
    expect(reads).toEqual([{ clientDid: "did:key:client", ...ITEM }]);
    expect(await ask(observed(false))).toBe(false);
    expect(await ask(null)).toBe(false);
    expect(await ask(observed(true, { ...ITEM, itemId: "other" }))).toBe(false);
    expect(await ask(observed(true, { ...ITEM, nodeDid: "did:key:other" }))).toBe(
      false,
    );
  });

  it("answers nothing while the client starts, stops or has no identity, or the read fails", async () => {
    let reads = 0;
    const api = {
      observeMailboxItem: async () => {
        reads += 1;
        return observed(true);
      },
      observeQuestion: async () => {
        reads += 1;
        return null;
      },
    };
    for (const client of [
      clientOf({ starting: true, clientDid: "did:key:client" }),
      clientOf({ stopping: true, clientDid: "did:key:client" }),
      clientOf({ clientDid: null }),
      clientOf({}),
    ])
      await expect(settledAtNodeVia(api, client)(ITEM)).rejects.toThrow();
    expect(reads).toBe(0);
    const failing = settledAtNodeVia(
      {
        observeMailboxItem: async () => {
          throw new Error("unreachable");
        },
        observeQuestion: unasked,
      },
      clientOf({ clientDid: "did:key:client" }),
    );
    await expect(failing(ITEM)).rejects.toThrow("unreachable");
  });

  it("reads a question as a question, settled once answered or withdrawn", async () => {
    const QUESTION = { ...ITEM, question: true as const };
    const reads: unknown[] = [];
    const ask = (observation: QuestionObservation | null) =>
      settledAtNodeVia(
        {
          observeMailboxItem: async () => {
            throw new Error("a question is never read as a mailbox item");
          },
          observeQuestion: async (read) => {
            reads.push(read);
            return observation;
          },
        },
        clientOf({ clientDid: "did:key:client" }),
      )(QUESTION);
    const question = (terminal: boolean, questionId = "q", nodeDid = ITEM.nodeDid) =>
      ({
        terminal,
        question: { questionId, nodeDid },
      }) as unknown as QuestionObservation;
    expect(await ask(question(true))).toBe(true);
    expect(reads).toEqual([
      { clientDid: "did:key:client", nodeDid: ITEM.nodeDid, questionId: "q" },
    ]);
    expect(await ask(question(false))).toBe(false);
    expect(await ask(null)).toBe(false);
    expect(await ask(question(true, "other"))).toBe(false);
    expect(await ask(question(true, "q", "did:key:other"))).toBe(false);
  });
});

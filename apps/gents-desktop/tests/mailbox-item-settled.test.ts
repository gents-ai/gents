import { describe, expect, it } from "vitest";
import type { MailboxItemObservation } from "@source-inc/gents-desktop-client";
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
      },
      clientOf({ clientDid: "did:key:client" }),
    );
    await expect(failing(ITEM)).rejects.toThrow("unreachable");
  });
});

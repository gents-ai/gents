import type { DesktopApiAdapter } from "@source-inc/gents-desktop-client";
import type { ClientStore } from "./clientStore";
import type { SettledAtNode } from "../ui/lib/notify/withdraw";

/** Asks the node that holds an item whether it was answered, dismissed or
    expired, or for a question whether it was answered or withdrawn, reading
    it as an answer's retirement does (`mailboxAnswerRetirement.ts`): only
    the item's own terminal state settles it, and an item the node no longer
    holds or lets this client read is not settled. A read that cannot be
    made, while the client starts, stops or has no identity, or that fails,
    answers nothing and rejects. */
export const settledAtNodeVia =
  (
    api: Pick<DesktopApiAdapter, "observeMailboxItem" | "observeQuestion">,
    client: ClientStore,
  ): SettledAtNode =>
  async (item) => {
    const state = client.getState();
    const clientDid =
      state.starting || state.stopping ? null : state.snapshot?.client?.clientDid;
    if (!clientDid) throw new Error("The client isn't running");
    if (item.question) {
      const observation = await api.observeQuestion({
        clientDid,
        nodeDid: item.nodeDid,
        questionId: item.itemId,
      });
      return (
        observation?.terminal === true &&
        observation.question.nodeDid === item.nodeDid &&
        observation.question.questionId === item.itemId
      );
    }
    const observation = await api.observeMailboxItem({
      clientDid,
      nodeDid: item.nodeDid,
      itemId: item.itemId,
    });
    return (
      observation?.terminal === true &&
      observation.item.nodeDid === item.nodeDid &&
      observation.item.itemId === item.itemId
    );
  };

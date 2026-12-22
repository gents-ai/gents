import type {
  DesktopApiAdapter,
  QuestionObservation,
} from "@source-inc/gents-desktop-client";
import { questionOpen } from "@source-inc/gents-desktop-client";
import {
  chatDraftKey,
  chatDraftRequest,
  loadChatDrafts,
  removeChatDraft,
  type ChatDraft,
} from "./chatDrafts";
import type { ShellStores } from "./shellProjection";

export type AnswerCacheBinding = {
  clientDid: string;
  nodeDid: string;
  agentDid: string;
  sessionId: string;
  itemId: string;
  sourceItemId: string;
  confirmed: boolean;
};
type AnswerObservation = Pick<QuestionObservation, "terminal"> & {
  question: Pick<
    QuestionObservation["question"],
    "questionId" | "nodeDid" | "askerDid" | "replyAgentDid" | "sessionId"
  >;
};

/** Lean `ClientOptimisticSend.answerRetires`: a confirmed answer this client
    sent, bound to the question it names, retires once that same question is
    observed settled. */
export const answerRetires = (
  confirmed: boolean,
  sameClient: boolean,
  bound: boolean,
  same: boolean,
  settled: boolean,
) => confirmed && sameClient && bound && same && settled;

/** Lean `ClientOptimisticSend.answerReleased`: a confirmed answer this client
    sent, bound to a question its node does not hold, is released: nothing
    there could ever settle it. */
export const answerReleased = (
  confirmed: boolean,
  sameClient: boolean,
  bound: boolean,
  absent: boolean,
) => confirmed && sameClient && bound && absent;

const bound = (binding: AnswerCacheBinding) =>
  binding.sourceItemId === binding.itemId &&
  [
    binding.clientDid,
    binding.nodeDid,
    binding.agentDid,
    binding.sessionId,
    binding.itemId,
  ].every((id) => id.length > 0);

/** Only an exact read of the answered question at its node, settled there
 * (answered or withdrawn), retires a confirmed answer. Absence from the open
 * list provides no authority. */
export function mayRetireAnswer(
  binding: AnswerCacheBinding,
  observation: AnswerObservation | null,
  currentClient: string | null,
): boolean {
  const question = observation?.question;
  return answerRetires(
    binding.confirmed,
    currentClient === binding.clientDid,
    bound(binding),
    Boolean(
      question &&
      question.nodeDid === binding.nodeDid &&
      (question.replyAgentDid ?? question.askerDid) === binding.agentDid &&
      question.sessionId === binding.sessionId &&
      question.questionId === binding.itemId,
    ),
    observation?.terminal === true,
  );
}

/** An exact read at the node that holds no such question releases the
 * answer: one confirmed before questions moved to core names a mailbox item,
 * which is never a question. A failed read is no observation. */
export function mayReleaseAnswer(
  binding: AnswerCacheBinding,
  observation: AnswerObservation | null,
  currentClient: string | null,
): boolean {
  return answerReleased(
    binding.confirmed,
    currentClient === binding.clientDid,
    bound(binding),
    observation === null,
  );
}

function bindingOf(draft: ChatDraft): AnswerCacheBinding | null {
  if (!draft.mailbox || !draft.confirmed) return null;
  try {
    const request = chatDraftRequest(draft);
    return {
      clientDid: draft.clientDid,
      nodeDid: draft.nodeDid,
      agentDid: request.agentDid ?? "",
      sessionId: draft.sessionId,
      itemId: draft.mailbox.itemId,
      sourceItemId: request.causedBySourceDocId ?? "",
      confirmed: true,
    };
  } catch {
    return null;
  }
}

export function observeAnswerRetirement({
  api,
  stores,
}: {
  api: DesktopApiAdapter;
  stores: Pick<ShellStores, "client" | "chat" | "fleet">;
}) {
  let disposed = false;
  let scheduled = false;
  let generation = 0;
  const pending = new Map<string, { dirty: boolean }>();
  const clientDid = () => {
    const state = stores.client.getState();
    return state.starting || state.stopping
      ? null
      : (state.snapshot?.client?.clientDid ?? null);
  };
  function schedule() {
    if (disposed || scheduled) return;
    scheduled = true;
    queueMicrotask(() => {
      scheduled = false;
      if (!disposed) sweep();
    });
  }
  function sweep() {
    if (!clientDid() || typeof api.observeQuestion !== "function") return;
    const state = stores.chat.getState();
    for (const draft of state.chatDrafts) {
      const binding = bindingOf(draft);
      if (!binding || binding.clientDid !== clientDid()) continue;
      if (
        stores.fleet
          .getState()
          .questionsOf[draft.mailbox!.nodeDid]?.some(
            (question) =>
              question.questionId === binding.itemId && questionOpen(question),
          )
      )
        continue;
      const key = chatDraftKey(draft);
      const previous = pending.get(key);
      if (previous) {
        previous.dirty = true;
        continue;
      }
      const run = { dirty: false };
      pending.set(key, run);
      void retire(draft, binding)
        .catch(() => {
          // Failed reads or acknowledgements leave the original resolver intact.
        })
        .finally(() => {
          pending.delete(key);
          if (run.dirty) schedule();
        });
    }
  }
  async function retire(draft: ChatDraft, binding: AnswerCacheBinding) {
    const epoch = generation;
    const serialized = JSON.stringify(draft);
    const current = () => {
      if (disposed || generation !== epoch || clientDid() !== binding.clientDid)
        return false;
      const state = stores.chat.getState();
      const matches = (row: ChatDraft) =>
        chatDraftKey(row) === chatDraftKey(draft) && JSON.stringify(row) === serialized;
      const saved = loadChatDrafts();
      return (
        !saved.chatDraftError &&
        state.chatDrafts.some(matches) &&
        saved.chatDrafts.some(matches)
      );
    };
    const observation = await api.observeQuestion({
      clientDid: binding.clientDid,
      nodeDid: draft.mailbox!.nodeDid,
      questionId: binding.itemId,
    });
    if (!current()) return;
    if (observation === null) {
      if (mayReleaseAnswer(binding, observation, clientDid()))
        removeChatDraft(stores.chat, draft);
      return;
    }
    if (
      observation?.question.nodeDid !== draft.mailbox!.nodeDid ||
      !mayRetireAnswer(binding, observation, clientDid())
    )
      return;
    removeChatDraft(stores.chat, draft);
  }
  const stop = [
    stores.client.subscribe((state, previous) => {
      if (
        state.snapshot?.client?.clientDid !== previous.snapshot?.client?.clientDid ||
        state.starting !== previous.starting ||
        state.stopping !== previous.stopping ||
        state.home.generation !== previous.home.generation
      ) {
        generation++;
        schedule();
      }
    }),
    stores.chat.subscribe((state, previous) => {
      if (state.chatDrafts !== previous.chatDrafts) schedule();
    }),
    stores.fleet.subscribe((state, previous) => {
      if (state.questionsOf !== previous.questionsOf) schedule();
    }),
  ];
  schedule();
  return () => {
    disposed = true;
    generation++;
    stop.forEach((unsubscribe) => unsubscribe());
  };
}

import { act, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type {
  ChatSendRequest,
  QuestionObservation,
  QuestionView,
} from "@source-inc/gents-desktop-client";
import { testApp, node, publish, publishSnapshot } from "./app-fixture";
import { goalDeliveryStorage } from "./goal-delivery-storage";
import { deferred } from "./deferred";
import { loadChatDrafts, chatDraftOf, saveChatDraft } from "../src/hooks/chatDrafts";
import { asked } from "./question-fixture";

beforeEach(() => vi.stubGlobal("localStorage", goalDeliveryStorage()));
afterEach(() => vi.unstubAllGlobals());
const NODE = "node";
const question: QuestionView = asked(
  "question",
  {},
  {
    nodeDid: NODE,
    askerDid: "agent",
    replyAgentDid: "agent",
    sessionId: "session",
    createdAt: "2026-10-28T00:00:00Z",
  },
);
const closed = (
  over: Partial<QuestionView> = { answered: true },
): QuestionObservation => ({
  question: { ...question, ...over },
  terminal: true,
});
function answer(requestId = "answer", sourceNodeDid = NODE) {
  const request: ChatSendRequest = {
    clientDid: "test-client",
    nodeDid: NODE,
    agentDid: "agent",
    sessionId: "session",
    requestId,
    causedBySourceDocId: "question",
    content: "",
    answer: { option_ids: ["yes"] },
  };
  return {
    ...chatDraftOf(request, "session", false, {
      nodeDid: sourceNodeDid,
      itemId: "question",
      summary: "Yes",
    }),
    confirmed: true as const,
  };
}
function fixture(questions: QuestionView[] = []) {
  const observe = vi.fn().mockResolvedValue(closed());
  const app = testApp({
    api: { observeQuestion: observe },
    deployments: [node({ nodeDid: NODE, questions })],
  });
  return { app, observe };
}
const flush = () => act(async () => {});

it("keeps an open answer latched and requires a positive exact read of the question after it leaves the list", async () => {
  const f = fixture([question]);
  saveChatDraft(f.app.stores.chat, answer());
  await flush();
  expect(f.observe).not.toHaveBeenCalled();
  f.observe.mockResolvedValueOnce({ question, terminal: false });
  publish(f.app, [node({ nodeDid: NODE })]);
  await flush();
  expect(f.observe).toHaveBeenCalledExactlyOnceWith({
    clientDid: "test-client",
    nodeDid: NODE,
    questionId: "question",
  });
  expect(loadChatDrafts().chatDrafts).toHaveLength(1);
  publish(f.app, [node({ nodeDid: NODE, questions: [question] })]);
  await flush();
  publish(f.app, [node({ nodeDid: NODE })]);
  await waitFor(() => expect(loadChatDrafts().chatDrafts).toHaveLength(0));
});

it("asks the node once the listed question shows its answer, before the next snapshot drops it", async () => {
  const f = fixture([question]);
  saveChatDraft(f.app.stores.chat, answer());
  await flush();
  expect(f.observe).not.toHaveBeenCalled();
  publish(f.app, [
    node({ nodeDid: NODE, questions: [{ ...question, answered: true }] }),
  ]);
  await waitFor(() => expect(loadChatDrafts().chatDrafts).toHaveLength(0));
});

it("releases an answer whose question its node does not hold, as one bound to a mailbox item before questions moved to core", async () => {
  const f = fixture();
  f.observe.mockResolvedValue(null);
  saveChatDraft(f.app.stores.chat, answer());
  await waitFor(() => expect(loadChatDrafts().chatDrafts).toHaveLength(0));
  expect(f.observe).toHaveBeenCalledExactlyOnceWith({
    clientDid: "test-client",
    nodeDid: NODE,
    questionId: "question",
  });
});

it("keeps an answer while its node cannot be read", async () => {
  const f = fixture();
  f.observe.mockRejectedValue(new Error("node unreachable"));
  saveChatDraft(f.app.stores.chat, answer());
  await waitFor(() => expect(f.observe).toHaveBeenCalled());
  await flush();
  expect(loadChatDrafts().chatDrafts).toHaveLength(1);
});

it("keeps an answer the node does not hold while another client reads", async () => {
  const f = fixture();
  const missing = deferred<QuestionObservation | null>();
  f.observe.mockReturnValue(missing.promise);
  saveChatDraft(f.app.stores.chat, answer());
  await waitFor(() => expect(f.observe).toHaveBeenCalledTimes(1));
  const snapshot = f.app.stores.client.getState().snapshot!;
  publishSnapshot(f.app, {
    ...snapshot,
    client: { ...snapshot.client!, clientDid: "other-client" },
  });
  await act(async () => missing.resolve(null));
  expect(loadChatDrafts().chatDrafts).toHaveLength(1);
});

it("retires an answer to a question its asker withdrew", async () => {
  const f = fixture();
  f.observe.mockResolvedValue(closed({ status: "withdrawn" }));
  saveChatDraft(f.app.stores.chat, answer());
  await waitFor(() => expect(loadChatDrafts().chatDrafts).toHaveLength(0));
});

it("keeps an answer while the read names another session or Agent", async () => {
  const f = fixture();
  f.observe.mockResolvedValue(closed({ answered: true, sessionId: "elsewhere" }));
  saveChatDraft(f.app.stores.chat, answer());
  await waitFor(() => expect(f.observe).toHaveBeenCalled());
  await flush();
  expect(loadChatDrafts().chatDrafts).toHaveLength(1);
  f.observe.mockResolvedValue(closed({ answered: true, replyAgentDid: "other" }));
  /* listed again and gone again: the node is asked again */
  publish(f.app, [node({ nodeDid: NODE, questions: [question] })]);
  await flush();
  publish(f.app, [node({ nodeDid: NODE })]);
  await waitFor(() => expect(f.observe).toHaveBeenCalledTimes(2));
  await flush();
  expect(loadChatDrafts().chatDrafts).toHaveLength(1);
});
it("coalesces updates into one closure observation", async () => {
  const f = fixture();
  const observed = deferred<QuestionObservation>();
  f.observe.mockReturnValue(observed.promise);
  saveChatDraft(f.app.stores.chat, answer());
  await flush();
  for (let i = 0; i < 10; i++)
    publish(f.app, [node({ nodeDid: NODE, label: String(i) })]);
  await flush();
  expect(f.observe).toHaveBeenCalledTimes(1);
  await act(async () => observed.resolve(closed()));
  expect(loadChatDrafts().chatDrafts).toHaveLength(0);
});

it("fences a client switch during observation", async () => {
  const f = fixture();
  const waiting = deferred<QuestionObservation>();
  f.observe.mockReturnValue(waiting.promise);
  saveChatDraft(f.app.stores.chat, answer());
  await flush();
  const snapshot = f.app.stores.client.getState().snapshot!;
  publishSnapshot(f.app, {
    ...snapshot,
    client: { ...snapshot.client!, clientDid: "other-client" },
  });
  await act(async () => waiting.resolve(closed()));
  expect(loadChatDrafts().chatDrafts).toHaveLength(1);
});

it("checks persisted data again after observation and preserves newer or changed answers", async () => {
  const f = fixture();
  const observed = deferred<QuestionObservation>();
  f.observe.mockReturnValue(observed.promise);
  saveChatDraft(f.app.stores.chat, answer());
  await waitFor(() => expect(f.observe).toHaveBeenCalledTimes(1));
  const { confirmed: _, ...changed } = answer();
  saveChatDraft(f.app.stores.chat, changed);
  const { confirmed: __, ...newer } = answer("newer");
  saveChatDraft(f.app.stores.chat, newer);
  await act(async () => observed.resolve(closed()));
  expect(loadChatDrafts().chatDrafts.map((row) => row.requestId)).toEqual([
    "answer",
    "newer",
  ]);
  expect(loadChatDrafts().chatDrafts[0].confirmed).toBeUndefined();
});

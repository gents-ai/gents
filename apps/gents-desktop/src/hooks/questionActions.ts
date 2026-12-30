import { createStore, type StoreApi } from "zustand/vanilla";
import {
  asBridgeErrorPayload,
  type ChatSendRequest,
  type DesktopApiAdapter,
  type DesktopSessionSnapshot,
  type QuestionObservationRequest,
  type QuestionResponse,
  type QuestionView,
} from "@source-inc/gents-desktop-client";
import { openQuestionsForSession } from "./fleetStore";
import type { ShellStores } from "./shellProjection";

export type QuestionReplyEntry =
  | { phase: "sending"; requestId: string; answerKey: string }
  | {
      phase: "sent";
      requestId: string;
      answerKey: string;
      publication: "delivered" | "retained";
    }
  | { phase: "failed"; requestId: string; answerKey: string; message: string };

export type QuestionReplyState = {
  entries: Readonly<Record<string, QuestionReplyEntry>>;
};

export type QuestionReplyStore = StoreApi<QuestionReplyState>;

export const questionReplyKey = (
  clientDid: string,
  nodeDid: string,
  questionId: string,
) => `${clientDid}\u0000${nodeDid}\u0000${questionId}`;

type QuestionActionParams = {
  api: DesktopApiAdapter;
  stores: ShellStores;
  refreshSession: (
    nextSessionId: string | null,
  ) => Promise<DesktopSessionSnapshot | null>;
  refreshSnapshot: () => Promise<void>;
};

function errorMessage(error: unknown): string {
  const payload = asBridgeErrorPayload(error);
  if (payload?.message) return payload.message;
  if (error instanceof Error && error.message) return error.message;
  return String(error);
}

export function createQuestionActions({
  api,
  stores,
  refreshSession,
  refreshSnapshot,
}: QuestionActionParams) {
  const questionReplies: QuestionReplyStore = createStore<QuestionReplyState>(() => ({
    entries: {},
  }));

  function setEntry(key: string, entry: QuestionReplyEntry | null) {
    questionReplies.setState((state) => {
      if (entry === null) {
        if (!(key in state.entries)) return state;
        const next = { ...state.entries };
        delete next[key];
        return { entries: next };
      }
      return { entries: { ...state.entries, [key]: entry } };
    });
  }

  function clearQuestionReply(clientDid: string, nodeDid: string, questionId: string) {
    setEntry(questionReplyKey(clientDid, nodeDid, questionId), null);
  }

  function triggerRefresh(question: QuestionView) {
    void Promise.resolve()
      .then(refreshSnapshot)
      .catch(() => {});
    if (
      question.sessionId &&
      stores.selection.getState().nodeDid === question.nodeDid &&
      stores.selection.getState().sessionId === question.sessionId
    ) {
      void Promise.resolve()
        .then(() => refreshSession(question.sessionId))
        .catch(() => {});
    }
  }

  async function settleQuestion(question: QuestionView): Promise<boolean> {
    const clientDid = stores.client.getState().snapshot?.client?.clientDid;
    if (!clientDid || !api.observeQuestion) return false;
    try {
      const observed = await api.observeQuestion({
        clientDid,
        nodeDid: question.nodeDid,
        questionId: question.questionId,
      });
      if (observed === null || observed.terminal) {
        clearQuestionReply(clientDid, question.nodeDid, question.questionId);
        triggerRefresh(question);
        return true;
      }
      return false;
    } catch {
      return false;
    }
  }

  stores.fleet.subscribe((fleet) => {
    const current = questionReplies.getState().entries;
    const keys = Object.keys(current);
    if (keys.length === 0) return;
    let changed = false;
    const next = { ...current };
    for (const key of keys) {
      const entry = current[key];
      if (!entry || entry.phase !== "sent") continue;
      const [, nodeDid, questionId] = key.split("\u0000");
      if (!nodeDid || !questionId) continue;
      const stillOpen = (fleet.questionsOf[nodeDid] ?? []).some(
        (item) =>
          item.questionId === questionId &&
          item.sessionId !== null &&
          openQuestionsForSession(fleet, nodeDid, item.sessionId).some(
            (open) => open.questionId === questionId,
          ),
      );
      if (!stillOpen) {
        delete next[key];
        changed = true;
      }
    }
    if (changed) questionReplies.setState({ entries: next });
  });

  async function answerQuestion(
    question: QuestionView,
    answer: QuestionResponse,
  ): Promise<boolean> {
    const clientDid = stores.client.getState().snapshot?.client?.clientDid;
    if (!clientDid) throw new Error("Connect this client before answering a question.");
    if (!question.sessionId)
      throw new Error(
        "This question has no destination session. Refresh before answering.",
      );
    const key = questionReplyKey(clientDid, question.nodeDid, question.questionId);
    const existing = questionReplies.getState().entries[key];
    if (existing && (existing.phase === "sending" || existing.phase === "sent")) {
      return false;
    }
    const answerKey = JSON.stringify(answer);
    const requestId =
      existing && existing.phase === "failed" && existing.answerKey === answerKey
        ? existing.requestId
        : crypto.randomUUID();

    setEntry(key, { phase: "sending", requestId, answerKey });
    try {
      const request: ChatSendRequest = {
        clientDid,
        nodeDid: question.nodeDid,
        agentDid: question.replyAgentDid ?? null,
        sessionId: question.sessionId,
        requestId,
        content: "",
        questionId: question.questionId,
        answer,
      };
      const result = await api.sendChatMessage(request);
      setEntry(key, {
        phase: "sent",
        requestId: result.requestId,
        answerKey,
        publication: result.publication,
      });
      triggerRefresh(question);
      if (result.publication === "delivered") {
        void settleQuestion(question);
      }
      return true;
    } catch (error) {
      const message = errorMessage(error);
      setEntry(key, { phase: "failed", requestId, answerKey, message });
      void settleQuestion(question);
      throw error;
    }
  }

  return {
    questionReplies,
    answerQuestion,
    settleQuestion,
    observeQuestion: (request: QuestionObservationRequest) =>
      api.observeQuestion(request),
  };
}

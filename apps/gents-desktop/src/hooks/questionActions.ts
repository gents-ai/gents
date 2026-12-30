import type {
  ChatSendRequest,
  DesktopApiAdapter,
  DesktopSessionSnapshot,
  QuestionObservationRequest,
  QuestionResponse,
  QuestionView,
} from "@source-inc/gents-desktop-client";
import { plainFailure, shownFailure, type ReportFailure } from "./actionFailure";
import { createChatDelivery } from "./chatDelivery";
import type { SendAttachmentStore } from "./sendAttachments";
import type { ShellStores } from "./shellProjection";

type QuestionActionParams = {
  api: DesktopApiAdapter;
  stores: ShellStores;
  refreshSession: (
    nextSessionId: string | null,
  ) => Promise<DesktopSessionSnapshot | null>;
  refreshSnapshot: () => Promise<void>;
  reportFailure: ReportFailure;
  sendAttachments: SendAttachmentStore;
};

export function createQuestionActions({
  api,
  stores,
  refreshSession,
  refreshSnapshot,
  reportFailure,
  sendAttachments,
}: QuestionActionParams) {
  const delivery = createChatDelivery(api, stores, sendAttachments);

  async function answerQuestion(
    question: QuestionView,
    answer: QuestionResponse,
  ): Promise<boolean> {
    const clientDid = stores.client.getState().snapshot?.client?.clientDid;
    try {
      if (!clientDid)
        throw new Error("Connect this client before answering a question.");
      if (!question.sessionId)
        throw new Error(
          "This question has no destination session. Refresh before answering.",
        );
      const request: ChatSendRequest = {
        clientDid,
        nodeDid: question.nodeDid,
        agentDid: question.replyAgentDid ?? null,
        sessionId: question.sessionId,
        content: "",
        questionId: question.questionId,
        answer,
      };
      await delivery.submit(request, question.sessionId, false, async () => false);
      void Promise.resolve()
        .then(refreshSnapshot)
        .catch(() => {});
      if (
        stores.selection.getState().nodeDid === question.nodeDid &&
        stores.selection.getState().sessionId === question.sessionId
      ) {
        void Promise.resolve()
          .then(() => refreshSession(question.sessionId))
          .catch(() => {});
      }
      return true;
    } catch (error) {
      reportFailure(...plainFailure("send the answer", error));
      throw shownFailure(error);
    }
  }

  return {
    answerQuestion,
    observeQuestion: (request: QuestionObservationRequest) =>
      api.observeQuestion(request),
  };
}

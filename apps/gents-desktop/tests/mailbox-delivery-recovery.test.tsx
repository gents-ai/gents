import { fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type {
  ChatSendRequest,
  ChatSendResult,
  MailboxItemView,
  QuestionView,
} from "@source-inc/gents-desktop-client";
import { testApp, node, withApp } from "./app-fixture";
import { acceptedChat } from "./chat-delivery-fixture";
import { goalDeliveryStorage } from "./goal-delivery-storage";
import { loadChatDrafts } from "../src/hooks/chatDrafts";
import { MailboxScreen } from "../src/ui/screens/MailboxScreen";
import { MailboxStack } from "../src/ui/screens/MailboxStack";
import { ChatDeliveryFeedback } from "../src/ui/screens/session/ChatDeliveryFeedback";
import { selection } from "../src/hooks/selectionStore";
import { deferred } from "./deferred";
import { asked } from "./question-fixture";
import { QuestionPanel } from "../src/ui/screens/session/QuestionPanel";
import { useUnansweredQuestions } from "../src/ui/hooks/useSessionQuestions";

const NODE = "did:key:node";
beforeEach(() => vi.stubGlobal("localStorage", goalDeliveryStorage()));
afterEach(() => vi.unstubAllGlobals());

const item = (id = "question"): QuestionView =>
  asked(
    id,
    {
      prompt: "Where should this run?",
      options: [
        { id: "local", label: "This computer" },
        { id: "remote", label: "Remote host" },
      ],
      multi_select: true,
    },
    {
      nodeDid: NODE,
      sessionId: "session",
      askerDid: "engineer",
      replyAgentDid: "engineer",
      title: `Question ${id}`,
      createdAt: "2026-10-27T10:00:00Z",
    },
  );

/* a question filed through the mailbox before questions moved to their
   sessions */
const storedAsk: MailboxItemView = {
  itemId: "stored",
  itemKey: "stored",
  requesterDid: "test-client",
  nodeDid: NODE,
  status: "open",
  kind: "ask",
  action: "start_request",
  title: "Stored question",
  summary: "Asked before questions moved to their sessions",
  payload: JSON.stringify({ version: 1, prompt: "Where?", allow_free_text: true }),
  sourceKind: "session",
  sourceId: "session",
  sessionId: "session",
  requestId: null,
  causeDocId: null,
  targetNodeDid: NODE,
  targetAgentDid: "engineer",
  expectedCollection: null,
  parentItemId: null,
  deadlineAt: null,
  createdAt: "2026-10-27T10:00:00Z",
};
const original = { option_ids: ["local"], free_text: "Keep the workspace local" };

/* the mailbox page with its app-wide dialog, and an item opened in it */
function Mailbox() {
  return (
    <>
      <MailboxScreen />
      <MailboxStack route={{ name: "mailbox" }} />
    </>
  );
}
const openItem = (title: string) => {
  const row = within(screen.getByTestId("mailbox-list"))
    .getByText(title)
    .closest('[data-testid="mailbox-item"]') as HTMLElement;
  fireEvent.click(within(row).getAllByRole("button")[0]!);
  return screen.getByTestId("mailbox-dialog");
};

function fixture(questions = [item()], mailboxItems: MailboxItemView[] = []) {
  const send = vi
    .fn<(request: ChatSendRequest) => Promise<ChatSendResult>>()
    .mockRejectedValue(new Error("Outer reply was lost"));
  const report = vi.fn();
  const refresh = vi.fn().mockRejectedValue(new Error("Snapshot unavailable"));
  const dismiss = vi.fn().mockResolvedValue(undefined);
  const app = testApp({
    api: {
      sendChatMessage: send,
      fetchDesktopSnapshot: refresh,
      dismissMailboxItem: dismiss,
    },
    deployments: [node({ nodeDid: NODE, questions, mailboxItems })],
    selection: { nodeDid: NODE, sessionId: "session" },
    reportFailure: report,
  });
  return { app, send, report, refresh, dismiss };
}

it("freezes the structured answer, question and caller identity before dispatch", async () => {
  const f = fixture();
  f.send.mockImplementationOnce(async (request) => {
    const draft = loadChatDrafts().chatDrafts[0];
    expect(JSON.parse(draft.requestJson)).toEqual(request);
    expect(draft.mailbox).toEqual({
      nodeDid: NODE,
      itemId: "question",
      summary: "This computer\nKeep the workspace local",
    });
    expect(request).toMatchObject({
      clientDid: "test-client",
      requestId: expect.any(String),
      nodeDid: NODE,
      sessionId: "session",
      agentDid: "engineer",
      causedBySourceDocId: "question",
      content: "",
      answer: original,
    });
    throw new Error("Lost reply");
  });
  await expect(f.app.actions.answerQuestion(item(), original)).rejects.toThrow(
    "Lost reply",
  );
  expect(f.send).toHaveBeenCalledTimes(1);
});

it("reloads a failed answer, blocks a second answer and retries the original choices", async () => {
  const f = fixture();
  await f.app.actions.answerQuestion(item(), original).catch(() => {});
  const request = f.send.mock.calls[0][0];
  const reloaded = fixture();
  reloaded.app.drafts.setState({ drafts: { newer: "Keep this newer input" } });
  await expect(
    reloaded.app.actions.answerQuestion(item(), {
      option_ids: ["remote"],
      free_text: null,
    }),
  ).rejects.toThrow("Retry or discard the saved answer");
  expect(reloaded.send).not.toHaveBeenCalled();
  reloaded.send.mockImplementationOnce(async (request) => acceptedChat(request));
  await reloaded.app.actions.retryMailboxAnswer("question", request.requestId!);
  expect(reloaded.send).toHaveBeenCalledExactlyOnceWith(request);
  expect(reloaded.app.drafts.getState().drafts.newer).toBe("Keep this newer input");
  expect(loadChatDrafts().chatDrafts[0].confirmed).toBe(true);
});

it("keeps Retry beside the session after reloading a failed answer", async () => {
  const f = fixture();
  await f.app.actions.answerQuestion(item(), original).catch(() => {});
  const request = f.send.mock.calls[0][0];
  const reloaded = fixture();
  reloaded.send.mockImplementationOnce(async (request) => acceptedChat(request));
  render(<ChatDeliveryFeedback />, { wrapper: withApp(reloaded.app) });
  const panel = screen.getByRole("status", { name: "Saved answer" });
  fireEvent.click(within(panel).getByText("Saved answer"));
  expect(within(panel).getByText("This computer", { exact: false })).toHaveTextContent(
    "Keep the workspace local",
  );
  fireEvent.click(within(panel).getByRole("button", { name: "Retry answer" }));
  await screen.findByText("Answer sent");
  expect(reloaded.send).toHaveBeenCalledExactlyOnceWith(request);
});

it("keeps an optional skip that failed, to retry as it was", async () => {
  /* a question of its own: the panel keeps an unsent answer per question */
  const question = {
    ...item("skip"),
    question: { ...item().question, optional: true },
  };
  const f = fixture([question]);
  render(
    <>
      <QuestionPanel items={[question]} />
      <ChatDeliveryFeedback />
    </>,
    { wrapper: withApp(f.app) },
  );
  fireEvent.click(screen.getByRole("button", { name: "Skip" }));
  expect(await screen.findByRole("button", { name: "Retry answer" })).toBeEnabled();
  expect(f.send.mock.calls[0][0].answer).toEqual({ option_ids: [], skip: true });
  expect(JSON.parse(loadChatDrafts().chatDrafts[0].requestJson).answer).toEqual(
    f.send.mock.calls[0][0].answer,
  );
});

function Unanswered() {
  const questions = useUnansweredQuestions({ nodeDid: NODE, sessionId: "session" });
  return <p data-testid="unanswered">{questions.map((q) => q.questionId).join(" ")}</p>;
}

it("retains confirmed acceptance across reload while the question is still open", async () => {
  const f = fixture();
  f.send.mockImplementationOnce(async (request) => acceptedChat(request));
  expect(await f.app.actions.answerQuestion(item(), original)).toBe(true);
  expect(loadChatDrafts().chatDrafts[0].confirmed).toBe(true);
  const reloaded = fixture();
  render(<Unanswered />, { wrapper: withApp(reloaded.app) });
  /* answered from here, it is not asked again */
  expect(screen.getByTestId("unanswered")).toHaveTextContent(/^$/);
  await expect(reloaded.app.actions.answerQuestion(item(), original)).rejects.toThrow(
    "Retry or discard the saved answer",
  );
  expect(reloaded.send).not.toHaveBeenCalled();
});

it("retries the answer from its chat even if the question card has disappeared", async () => {
  const f = fixture();
  await f.app.actions.answerQuestion(item(), original).catch(() => {});
  const request = f.send.mock.calls[0][0];
  const reloaded = fixture([]);
  reloaded.send.mockImplementationOnce(async (request) => acceptedChat(request));
  render(<ChatDeliveryFeedback />, { wrapper: withApp(reloaded.app) });
  fireEvent.click(screen.getByRole("button", { name: "Retry answer" }));
  await screen.findByText("Answer sent");
  expect(reloaded.send).toHaveBeenCalledExactlyOnceWith(request);
});

it("does not confuse two pending questions in the same session", async () => {
  const f = fixture([item("first"), item("second")]);
  const first = deferred<ChatSendResult>();
  f.send
    .mockReturnValueOnce(first.promise)
    .mockImplementationOnce(async (request) => acceptedChat(request));
  const pending = f.app.actions.answerQuestion(item("first"), original);
  expect(await f.app.actions.answerQuestion(item("second"), original)).toBe(true);
  expect(f.send).toHaveBeenCalledTimes(2);
  first.resolve(acceptedChat(f.send.mock.calls[0][0]));
  await pending;
  expect(f.send.mock.calls[0][0].requestId).not.toBe(f.send.mock.calls[1][0].requestId);
  expect(
    loadChatDrafts()
      .chatDrafts.map((draft) => draft.mailbox?.itemId)
      .sort(),
  ).toEqual(["first", "second"]);
});

it("does not let a late answer release a replacement compose route", async () => {
  const f = fixture();
  const reply = deferred<ChatSendResult>();
  f.send.mockReturnValueOnce(reply.promise);
  const pending = f.app.actions.answerQuestion(item(), original);
  await vi.waitFor(() => expect(f.send).toHaveBeenCalledTimes(1));
  const request = f.send.mock.calls[0][0];
  selection.advanceIntent(f.app.stores.selection);
  selection.openMailboxRoute(f.app.stores.selection, {
    itemId: "another-question",
    nodeDid: NODE,
    agentDid: "engineer",
    sessionId: "session",
  });
  reply.resolve(acceptedChat(request));
  expect(await pending).toBe(true);
  expect(f.app.stores.selection.getState().mailboxRoute?.itemId).toBe(
    "another-question",
  );
});

it("does not turn a failed snapshot refresh into a failed answer", async () => {
  const f = fixture();
  f.send.mockImplementationOnce(async (request) => acceptedChat(request));
  expect(await f.app.actions.answerQuestion(item(), original)).toBe(true);
  await vi.waitFor(() => expect(f.refresh).toHaveBeenCalled());
  expect(f.report).not.toHaveBeenCalled();
});

it("rejects a retry from another question without publishing", async () => {
  const f = fixture();
  await f.app.actions.answerQuestion(item(), original).catch(() => {});
  await expect(
    f.app.actions.retryMailboxAnswer(
      "other-question",
      f.send.mock.calls[0][0].requestId!,
    ),
  ).rejects.toThrow("another question");
  expect(f.send).toHaveBeenCalledTimes(1);
});

it("offers only Dismiss for a question stored in the mailbox", async () => {
  const f = fixture([], [storedAsk]);
  render(<Mailbox />, { wrapper: withApp(f.app) });
  const dialog = openItem("Stored question");
  expect(within(dialog).queryByTestId("question-panel")).toBeNull();
  expect(within(dialog).queryByRole("button", { name: /Reply/ })).toBeNull();
  expect(within(dialog).queryByRole("button", { name: "Send" })).toBeNull();
  expect(within(dialog).queryByTestId("mailbox-selection-open")).toBeNull();
  fireEvent.click(within(dialog).getByRole("button", { name: "Dismiss" }));
  await vi.waitFor(() => expect(f.dismiss).toHaveBeenCalledWith("stored", NODE));
  expect(f.send).not.toHaveBeenCalled();
});

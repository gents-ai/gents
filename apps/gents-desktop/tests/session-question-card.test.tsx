import { act, cleanup, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  ChatSendRequest,
  ChatSendResult,
  QuestionObservation,
  QuestionObservationRequest,
  QuestionView,
} from "@source-inc/gents-desktop-client";

import { openQuestionsForSession } from "@/hooks/fleetStore";
import { SessionQuestionCard } from "@/ui/screens/session/QuestionCard";
import { node, publish, renderIn, testApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";

const SESSION_ID = "session-q-1";
const CLIENT_DID = "test-client";

function makeQuestion(overrides: Partial<QuestionView> = {}): QuestionView {
  return {
    questionId: "q-doc-1",
    nodeDid: deployment.nodeDid,
    askerDid: "default",
    addresseeDid: CLIENT_DID,
    sessionId: SESSION_ID,
    requestId: "req-ask-1",
    replyAgentDid: "default",
    title: "Deployment strategy",
    question: {
      prompt: "Which strategy should we use?",
      options: [
        { id: "canary", label: "Canary", description: "Roll out gradually" },
        { id: "blue-green", label: "Blue/Green", description: "Switch atomically" },
      ],
      multi_select: false,
      allow_free_text: false,
      optional: false,
      recommended_order: null,
    },
    questionHash: "sha256:q-1",
    status: "open",
    answered: false,
    createdAt: "2026-12-29T12:00:00Z",
    ...overrides,
  };
}

function setupQuestionTest(
  questions: QuestionView[],
  options: {
    sendChatMessage?: (request: ChatSendRequest) => Promise<ChatSendResult>;
    observeQuestion?: (
      request: QuestionObservationRequest,
    ) => Promise<QuestionObservation | null>;
  } = {},
) {
  const sendChatMessage = vi.fn(
    options.sendChatMessage ??
      (async (request: ChatSendRequest): Promise<ChatSendResult> => ({
        publication: "delivered",
        nodeDid: request.nodeDid,
        sessionId: request.sessionId ?? SESSION_ID,
        requestId: request.requestId ?? "req-reply",
        agentDid: request.agentDid ?? "default",
      })),
  );
  const observeQuestion = vi.fn(
    options.observeQuestion ??
      (async (
        request: QuestionObservationRequest,
      ): Promise<QuestionObservation | null> => {
        const match = questions.find((q) => q.questionId === request.questionId);
        return match ? { question: match, terminal: false } : null;
      }),
  );
  const fetchDesktopSnapshot = vi.fn(
    async () => app.stores.client.getState().snapshot!,
  );
  const fetchSessionSnapshot = vi.fn(async () => null);
  const reportFailure = vi.fn();
  const app = testApp({
    api: {
      sendChatMessage,
      observeQuestion,
      fetchDesktopSnapshot,
      fetchSessionSnapshot,
    },
    reportFailure,
    deployments: [node({ questions })],
    selection: { nodeDid: deployment.nodeDid, sessionId: SESSION_ID },
  });
  const view = renderIn(
    app,
    <SessionQuestionCard nodeDid={deployment.nodeDid} sessionId={SESSION_ID} />,
  );
  return { app, sendChatMessage, observeQuestion, reportFailure, view };
}

afterEach(() => {
  cleanup();
  localStorage.clear();
});

describe("SessionQuestionCard", () => {
  it("renders an open question, submits a single-select answer without an empty chat draft, and locks in sent state", async () => {
    const user = userEvent.setup();
    const { app, sendChatMessage } = setupQuestionTest([makeQuestion()]);

    expect(screen.getByTestId("session-question-card")).toBeTruthy();
    expect(screen.getByText("Deployment strategy")).toBeTruthy();
    expect(screen.getByText("Which strategy should we use?")).toBeTruthy();
    expect(screen.getByText("Roll out gradually")).toBeTruthy();

    const submit = screen.getByRole("button", { name: "Send answer" });
    expect((submit as HTMLButtonElement).disabled).toBe(true);

    await user.click(screen.getByRole("radio", { name: /Canary/ }));
    expect((submit as HTMLButtonElement).disabled).toBe(false);
    await user.click(submit);

    await waitFor(() => expect(sendChatMessage).toHaveBeenCalledTimes(1));
    const sent = sendChatMessage.mock.calls[0]?.[0];
    expect(sent).toMatchObject({
      clientDid: CLIENT_DID,
      nodeDid: deployment.nodeDid,
      sessionId: SESSION_ID,
      agentDid: "default",
      content: "",
      questionId: "q-doc-1",
      answer: {
        option_ids: ["canary"],
        free_text: null,
      },
    });
    expect(sent?.requestId).toBeTruthy();
    expect(app.stores.chat.getState().chatDrafts).toHaveLength(0);
    expect(app.stores.chat.getState().optimisticPendingTurn).toBeNull();

    const status = await screen.findByTestId("session-question-sent-status");
    expect(status.textContent).toBe("Answer sent — waiting for agent…");
    expect(
      (screen.getByRole("button", { name: "Sent" }) as HTMLButtonElement).disabled,
    ).toBe(true);
  });

  it("shows retained confirmation status when the bridge saves the answer offline", async () => {
    const user = userEvent.setup();
    setupQuestionTest([makeQuestion()], {
      sendChatMessage: async (request) => ({
        publication: "retained",
        nodeDid: request.nodeDid,
        sessionId: request.sessionId ?? SESSION_ID,
        requestId: request.requestId ?? "req-retained",
        agentDid: request.agentDid ?? "default",
      }),
    });

    await user.click(screen.getByRole("radio", { name: /Canary/ }));
    await user.click(screen.getByRole("button", { name: "Send answer" }));

    const status = await screen.findByTestId("session-question-sent-status");
    expect(status.textContent).toBe("Answer saved — will send when connected");
    expect(
      (screen.getByRole("button", { name: "Saved" }) as HTMLButtonElement).disabled,
    ).toBe(true);
  });

  it("supports multi-select options with a free-text note", async () => {
    const user = userEvent.setup();
    const { sendChatMessage } = setupQuestionTest([
      makeQuestion({
        questionId: "q-multi",
        title: "Targets",
        question: {
          prompt: "Select all target platforms.",
          options: [
            { id: "mac", label: "macOS" },
            { id: "linux", label: "Linux" },
            { id: "ios", label: "iOS" },
          ],
          multi_select: true,
          allow_free_text: true,
          optional: false,
          recommended_order: ["linux", "mac", "ios"],
        },
      }),
    ]);

    const checkboxes = screen.getAllByRole("checkbox");
    expect(checkboxes.map((el) => el.textContent)).toEqual(["Linux", "macOS", "iOS"]);

    await user.click(screen.getByRole("checkbox", { name: "macOS" }));
    await user.click(screen.getByRole("checkbox", { name: "Linux" }));
    await user.type(screen.getByLabelText("Optional note"), "Prioritize ARM64");
    await user.click(screen.getByRole("button", { name: "Send answer" }));

    await waitFor(() => expect(sendChatMessage).toHaveBeenCalledTimes(1));
    expect(sendChatMessage.mock.calls[0]?.[0]).toMatchObject({
      questionId: "q-multi",
      content: "",
      answer: {
        option_ids: ["mac", "linux"],
        free_text: "Prioritize ARM64",
      },
    });
  });

  it("supports free-text-only questions", async () => {
    const user = userEvent.setup();
    const { sendChatMessage } = setupQuestionTest([
      makeQuestion({
        questionId: "q-text",
        title: "Release notes",
        question: {
          prompt: "What headline should we use?",
          options: [],
          multi_select: false,
          allow_free_text: true,
          optional: false,
          recommended_order: null,
        },
      }),
    ]);

    await user.type(screen.getByLabelText("Answer"), "Core Questions in Desktop");
    await user.click(screen.getByRole("button", { name: "Send answer" }));

    await waitFor(() => expect(sendChatMessage).toHaveBeenCalledTimes(1));
    expect(sendChatMessage.mock.calls[0]?.[0]).toMatchObject({
      questionId: "q-text",
      content: "",
      answer: {
        option_ids: [],
        free_text: "Core Questions in Desktop",
      },
    });
  });

  it("dispatches skip payload for optional questions", async () => {
    const user = userEvent.setup();
    const { sendChatMessage } = setupQuestionTest([
      makeQuestion({
        questionId: "q-opt",
        question: {
          prompt: "Want extra logging?",
          options: [
            { id: "yes", label: "Yes" },
            { id: "no", label: "No" },
          ],
          multi_select: false,
          allow_free_text: false,
          optional: true,
          recommended_order: null,
        },
      }),
    ]);

    await user.click(screen.getByRole("button", { name: "Skip" }));

    await waitFor(() => expect(sendChatMessage).toHaveBeenCalledTimes(1));
    expect(sendChatMessage.mock.calls[0]?.[0]).toMatchObject({
      questionId: "q-opt",
      content: "",
      answer: {
        option_ids: [],
        free_text: null,
        skip: true,
      },
    });
  });

  it("keeps showing the engaged question when a newer question prepends at index 0", async () => {
    const user = userEvent.setup();
    const older = makeQuestion({
      questionId: "q-older",
      title: "Older question",
      question: {
        prompt: "Answer the older one first?",
        options: [
          { id: "yes", label: "Yes" },
          { id: "no", label: "No" },
        ],
        multi_select: false,
        allow_free_text: false,
        optional: false,
        recommended_order: null,
      },
    });
    const newer = makeQuestion({
      questionId: "q-newer",
      title: "Newer question",
      question: {
        prompt: "Brand new question?",
        options: [
          { id: "a", label: "A" },
          { id: "b", label: "B" },
        ],
        multi_select: false,
        allow_free_text: false,
        optional: false,
        recommended_order: null,
      },
    });
    const { app } = setupQuestionTest([older]);

    await user.click(screen.getByRole("radio", { name: "Yes" }));
    expect(
      screen.getByTestId("session-question-card").getAttribute("data-question-id"),
    ).toBe("q-older");

    act(() => {
      publish(app, [node({ questions: [newer, older] })]);
    });

    expect(
      screen.getByTestId("session-question-card").getAttribute("data-question-id"),
    ).toBe("q-older");
    expect(screen.getByTestId("session-question-position").textContent).toBe("2 / 2");
    expect(
      screen.getByRole("radio", { name: "Yes" }).getAttribute("aria-checked"),
    ).toBe("true");
  });

  it("does not render answered, withdrawn, or other-session questions and clears when answered", () => {
    const { app } = setupQuestionTest([
      makeQuestion({ questionId: "q-answered", answered: true }),
      makeQuestion({ questionId: "q-withdrawn", status: "withdrawn" }),
      makeQuestion({ questionId: "q-other-session", sessionId: "other-session" }),
    ]);

    expect(screen.queryByTestId("session-question-card")).toBeNull();
    expect(
      openQuestionsForSession(
        app.stores.fleet.getState(),
        deployment.nodeDid,
        SESSION_ID,
      ),
    ).toHaveLength(0);

    act(() => {
      publish(app, [node({ questions: [makeQuestion({ questionId: "q-live" })] })]);
    });
    expect(
      openQuestionsForSession(
        app.stores.fleet.getState(),
        deployment.nodeDid,
        SESSION_ID,
      ),
    ).toHaveLength(1);
  });

  it("shows errors strictly in the card alert, leaves no chat draft, and reuses requestId on retry", async () => {
    const user = userEvent.setup();
    let attempt = 0;
    const { app, sendChatMessage, reportFailure } = setupQuestionTest(
      [makeQuestion()],
      {
        sendChatMessage: async (request) => {
          attempt += 1;
          if (attempt === 1) throw new Error("runtime unreachable");
          return {
            publication: "delivered",
            nodeDid: request.nodeDid,
            sessionId: request.sessionId ?? SESSION_ID,
            requestId: request.requestId ?? "req-retry",
            agentDid: request.agentDid ?? "default",
          };
        },
      },
    );

    await user.click(screen.getByRole("radio", { name: /Canary/ }));
    await user.click(screen.getByRole("button", { name: "Send answer" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("runtime unreachable");
    expect(reportFailure).not.toHaveBeenCalled();
    expect(app.stores.chat.getState().chatDrafts).toHaveLength(0);

    await user.click(screen.getByRole("button", { name: "Send answer" }));
    await waitFor(() => expect(sendChatMessage).toHaveBeenCalledTimes(2));
    expect(sendChatMessage.mock.calls[1]?.[0]?.requestId).toBe(
      sendChatMessage.mock.calls[0]?.[0]?.requestId,
    );
    expect(await screen.findByTestId("session-question-sent-status")).toBeTruthy();
  });
});

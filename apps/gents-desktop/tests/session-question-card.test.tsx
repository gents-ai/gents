import { cleanup, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  ChatSendRequest,
  ChatSendResult,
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
  sendChatMessageImpl?: (request: ChatSendRequest) => Promise<ChatSendResult>,
) {
  const sendChatMessage = vi.fn(
    sendChatMessageImpl ??
      (async (request: ChatSendRequest): Promise<ChatSendResult> => ({
        publication: "delivered",
        nodeDid: request.nodeDid,
        sessionId: request.sessionId ?? SESSION_ID,
        requestId: request.requestId ?? "req-reply",
        agentDid: request.agentDid ?? "default",
      })),
  );
  const fetchDesktopSnapshot = vi.fn(
    async () => app.stores.client.getState().snapshot!,
  );
  const fetchSessionSnapshot = vi.fn(async () => null);
  const app = testApp({
    api: {
      sendChatMessage,
      fetchDesktopSnapshot,
      fetchSessionSnapshot,
    },
    deployments: [node({ questions })],
    selection: { nodeDid: deployment.nodeDid, sessionId: SESSION_ID },
  });
  const view = renderIn(
    app,
    <SessionQuestionCard nodeDid={deployment.nodeDid} sessionId={SESSION_ID} />,
  );
  return { app, sendChatMessage, view };
}

afterEach(() => {
  cleanup();
  localStorage.clear();
});

describe("SessionQuestionCard", () => {
  it("renders an open question and submits a single-select answer payload", async () => {
    const user = userEvent.setup();
    const { sendChatMessage } = setupQuestionTest([makeQuestion()]);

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

    publish(app, [node({ questions: [makeQuestion({ questionId: "q-live" })] })]);
    expect(
      openQuestionsForSession(
        app.stores.fleet.getState(),
        deployment.nodeDid,
        SESSION_ID,
      ),
    ).toHaveLength(1);
  });

  it("keeps the question visible and shows an alert when sending fails", async () => {
    const user = userEvent.setup();
    setupQuestionTest([makeQuestion()], async () => {
      throw new Error("runtime unreachable");
    });

    await user.click(screen.getByRole("radio", { name: /Canary/ }));
    await user.click(screen.getByRole("button", { name: "Send answer" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("runtime unreachable");
    expect(screen.getByTestId("session-question-card")).toBeTruthy();
  });
});

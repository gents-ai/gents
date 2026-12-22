import { acceptedChatReply } from "./chat-delivery-fixture";
import { goalDeliveryStorage } from "./goal-delivery-storage";
import { beforeEach, afterEach, describe, expect, it, vi } from "vitest";

import type {
  DesktopApiAdapter,
  SessionSummary,
} from "@source-inc/gents-desktop-client";
import { createMailboxActions } from "../src/hooks/mailboxActions";
import { loadChatDrafts } from "../src/hooks/chatDrafts";
import { sessionKeyOf, type FleetState } from "../src/hooks/fleetStore";
import { changesBetween } from "../src/ui/lib/notify/events";
import { noticesFor } from "../src/ui/lib/notify/watch";
import { shellStores } from "./shell-fixture";
import { memorySendAttachments } from "./send-attachments-fixture";
import { asked } from "./question-fixture";

const NODE = "did:key:node";
const question = asked(
  "question-1",
  {},
  {
    nodeDid: NODE,
    askerDid: "engineer",
    replyAgentDid: "lead",
    sessionId: "session-1",
  },
);

const fleet = (
  questions: (typeof question)[],
  sessionIds: string[] = ["session-1"],
): Pick<FleetState, "sessions" | "mailboxOf" | "questionsOf"> => {
  const sessions = sessionIds.map(
    (sessionId) =>
      ({ sessionId, nodeDid: NODE, title: `Release ${sessionId}` }) as SessionSummary,
  );
  return {
    sessions: Object.fromEntries(sessions.map((s) => [sessionKeyOf(s), s])),
    mailboxOf: {},
    questionsOf: { [NODE]: questions },
  };
};

describe("a question's notification", () => {
  const since = new Date(Date.now() - 60_000).toISOString();

  it("opens its session", () => {
    const [notice] = noticesFor(changesBetween(fleet([]), fleet([question]), since));
    expect(notice).toMatchObject({
      body: "Release session-1",
      to: { name: "session", sessionId: "session-1", nodeDid: NODE },
      announces: [{ item: { nodeDid: NODE, itemId: "question-1", question: true } }],
    });
  });

  it("opens the sessions list for several questions at once", () => {
    const other = { ...question, questionId: "question-2", sessionId: "session-2" };
    const [notice] = noticesFor(
      changesBetween(
        fleet([], ["session-1", "session-2"]),
        fleet([question, other], ["session-1", "session-2"]),
        since,
      ),
    );
    expect(notice).toMatchObject({ many: true, to: { name: "sessions" } });
  });
});

describe("answering a question", () => {
  it("sends the answer to the Agent the question names, keeping the question's id", async () => {
    const sendChatMessage = vi.fn(acceptedChatReply);
    const stores = shellStores({ deployments: [] });
    const actions = createMailboxActions({
      api: { sendChatMessage } as unknown as DesktopApiAdapter,
      stores,
      refreshSnapshot: async () => {},
      reportFailure: () => {},
      sendAttachments: memorySendAttachments(),
    });
    const answer = { option_ids: ["claude"] };
    await actions.answerQuestion(question, answer);
    expect(sendChatMessage).toHaveBeenCalledWith(
      expect.objectContaining({
        nodeDid: NODE,
        agentDid: "lead",
        sessionId: "session-1",
        content: "",
        causedBySourceDocId: "question-1",
        answer,
      }),
    );
    expect(loadChatDrafts().chatDrafts[0]?.mailbox).toEqual({
      nodeDid: NODE,
      itemId: "question-1",
      summary: "Claude",
    });
  });
});

beforeEach(() => vi.stubGlobal("localStorage", goalDeliveryStorage()));
afterEach(() => vi.unstubAllGlobals());

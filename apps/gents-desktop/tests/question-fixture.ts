import type { Question, QuestionView } from "@source-inc/gents-desktop-client";

/** A question an Agent put to this reader in `session-1`, as a snapshot
    lists it. */
export const asked = (
  questionId: string,
  question: Partial<Question> = {},
  over: Partial<QuestionView> = {},
): QuestionView => ({
  questionId,
  nodeDid: "did:key:node",
  askerDid: "engineer",
  addresseeDid: "did:key:person",
  sessionId: "session-1",
  requestId: "request-1",
  replyAgentDid: "engineer",
  title: "Backend",
  question: {
    prompt: "Which backend should the crew use?",
    options: [
      { id: "local", label: "Local model", description: "Runs on this Mac" },
      { id: "claude", label: "Claude" },
    ],
    multi_select: false,
    allow_free_text: true,
    optional: false,
    ...question,
  },
  questionHash: `sha256:${questionId}`,
  status: "open",
  answered: false,
  createdAt: new Date().toISOString(),
  ...over,
});

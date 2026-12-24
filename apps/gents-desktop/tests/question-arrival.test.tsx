import { acceptedChatReply } from "./chat-delivery-fixture";
import { goalDeliveryStorage } from "./goal-delivery-storage";
import { act, fireEvent, render, renderHook, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  DesktopSessionSnapshot,
  MailboxItemView,
} from "@source-inc/gents-desktop-client";
import { MemoryNavProvider } from "@gents/shell";
import { SessionScreen } from "../src/ui/screens/SessionScreen";
import type { DesktopApp } from "../src/hooks/desktopApp";
import { focusDraft } from "../src/hooks/draftStore";
import { node, publish, testApp, withApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";
import { composerText, typeInComposer, typeText } from "./composer-field";
import { useSessionQuestions } from "../src/ui/hooks/useSessionQuestions";

vi.mock("../src/ui/screens/Markdown", () => ({
  CopyButton: () => null,
  Markdown: ({ children }: { children: string }) => <div>{children}</div>,
}));
vi.mock("../src/ui/screens/BehaviorPicker", () => ({
  AgentPicker: () => null,
}));

const NODE = deployment.nodeDid;

const session = {
  sessionId: "session",
  nodeDid: NODE,
  agentDid: "default",
  title: "Session",
  turnState: "interrupted",
  timelineItems: [],
  timelinePage: { hasOlder: false },
  latestRequestId: "request",
  latestRequestOutcome: null,
  goal: null,
  context: null,
  queuedTurns: [],
  foldedInputs: [],
} as unknown as DesktopSessionSnapshot;

const question: MailboxItemView = {
  itemId: "question",
  itemKey: "question",
  requesterDid: "did:key:person",
  nodeDid: NODE,
  status: "open",
  kind: "ask",
  action: "start_request",
  title: "Question",
  summary: null,
  payload: JSON.stringify({
    version: 1,
    prompt: "Which backend should the crew use?",
    options: [
      { id: "local", label: "Local model" },
      { id: "claude", label: "Claude" },
    ],
    multi_select: false,
    allow_free_text: true,
  }),
  sourceKind: "session",
  sourceId: "session",
  sessionId: "session",
  requestId: "request",
  causeDocId: null,
  targetNodeDid: NODE,
  targetAgentDid: "default",
  expectedCollection: null,
  parentItemId: null,
  deadlineAt: null,
  createdAt: new Date().toISOString(),
};

function renderSession() {
  const sendChatMessage = vi.fn(acceptedChatReply);
  const app = testApp({
    api: {
      sendChatMessage,
      sessionProvenance: vi.fn().mockResolvedValue(null),
      fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
    },
    deployments: [node()],
    session,
    selection: { nodeDid: NODE, sessionId: session.sessionId },
  });
  render(
    <MemoryNavProvider initial={{ name: "session", sessionId: session.sessionId }}>
      <SessionScreen />
    </MemoryNavProvider>,
    { wrapper: withApp(app) },
  );
  return { app, sendChatMessage, message: screen.getByLabelText("Message") };
}

const ask = (app: DesktopApp, item = question) =>
  act(() => publish(app, [node({ mailboxItems: [item] })]));

beforeEach(() => {
  vi.stubGlobal("localStorage", goalDeliveryStorage());
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
});
afterEach(() => vi.unstubAllGlobals());

describe("opening a session on a phone", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    const media = window.matchMedia;
    vi.spyOn(window, "matchMedia").mockImplementation((query) => ({
      ...media(query),
      matches: query.includes("(pointer: coarse)"),
    }));
  });
  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it("drops automatic focus but keeps a tap while the keyboard settles", () => {
    const { message } = renderSession();
    act(() => message.focus());
    act(() => void vi.advanceTimersToNextFrame());
    expect(message).not.toHaveFocus();

    fireEvent.pointerDown(message, { pointerType: "touch" });
    act(() => message.focus());
    fireEvent.pointerUp(message, { pointerType: "touch" });
    fireEvent.click(message);
    act(() => void vi.advanceTimersByTime(250));
    expect(message).toHaveFocus();
  });

  it("keeps focus explicitly requested for the draft before the first frame", () => {
    const { app, message } = renderSession();
    act(() => focusDraft(app.drafts, app.project().draftKey));
    expect(message).toHaveFocus();
    act(() => void vi.advanceTimersByTime(250));
    expect(message).toHaveFocus();
  });
});

describe("a question that arrives in an open session", () => {
  it.each([
    question,
    {
      ...question,
      payload: JSON.stringify({
        ...JSON.parse(question.payload!),
        version: 2,
        optional: true,
      }),
    },
  ])(
    "offers the open question beside the composer while preserving the draft and keys",
    async (item) => {
      const { app, sendChatMessage, message } = renderSession();
      await typeText(message, "half a thought");
      ask(app, item);
      expect(screen.queryByTestId("question-panel")).toBeNull();
      expect(screen.getByText(/has a question for you/)).toBeVisible();
      expect(screen.getByTestId("composer")).toBeVisible();
      expect(message).toHaveFocus();
      expect(composerText(message)).toBe("half a thought");
      fireEvent.keyDown(message, { key: "1" });
      expect(sendChatMessage).not.toHaveBeenCalled();
      fireEvent.click(screen.getByRole("button", { name: "Answer" }));
      expect(screen.getByTestId("question-panel")).toHaveFocus();
    },
  );

  it("does not revisit an unchanged mailbox while typing", () => {
    const { app, message } = renderSession();
    let reads = 0;
    const elsewhere = {
      ...question,
      sessionId: "other",
      get status() {
        reads++;
        return question.status;
      },
    };
    ask(app, elsewhere);
    reads = 0;
    for (const text of ["h", "he", "hey"]) typeInComposer(message, text);
    expect(composerText(message)).toBe("hey");
    expect(reads).toBe(0);
  });

  it("finds a question filed on another node only in its target session", () => {
    const filer = "did:key:filer";
    const filed = { ...question, nodeDid: filer };
    const app = testApp({
      deployments: [node(), node({ nodeDid: filer, mailboxItems: [filed] })],
    });
    const target = { nodeDid: NODE, sessionId: session.sessionId };
    const { result, rerender } = renderHook((scope) => useSessionQuestions(scope), {
      wrapper: withApp(app),
      initialProps: target,
    });
    expect(result.current).toEqual([filed]);
    rerender({ ...target, nodeDid: filer });
    expect(result.current).toEqual([]);
    rerender({ ...target, sessionId: "other" });
    expect(result.current).toEqual([]);
    rerender(target);
    expect(result.current).toEqual([filed]);
    act(() => publish(app, [node(), node({ nodeDid: filer })]));
    expect(result.current).toEqual([]);
  });

  it("takes the place of a composer no one is writing in", () => {
    const { app, message } = renderSession();
    act(() => message.blur());
    ask(app);
    expect(screen.getByTestId("question-panel")).toBeVisible();
    expect(screen.getByTestId("composer")).not.toBeVisible();
  });
});

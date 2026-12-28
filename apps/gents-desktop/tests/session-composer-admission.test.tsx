import pressAction from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopComposerPressAction.json";
import pressOwner from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopComposerPressOwner.json";
import pressRepeat from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopComposerPressRepeat.json";
import pressGreen from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopComposerPress.sample-1.json";
import { preferences } from "@/ui/preferences";
import traceSteerAfterStop from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptSteerAfterStop.json";
import traceUnfenced from "../../../crates/gents/proofs/tla/generated/traces/MCConversationVisibilityUnfenced.json";
import traceHandoff from "../../../crates/gents/proofs/tla/generated/traces/MCConversationVisibilityHandoff.json";
import { chat } from "@/hooks/chatStore";
import traceBlink from "../../../crates/gents/proofs/tla/generated/traces/MCInterruptDeliveryBlink.json";
import traceReopen from "../../../crates/gents/proofs/tla/generated/traces/MCInterruptDeliveryReopen.json";
import traceClaim from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptClaim.json";
import traceDraft from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptDraft.json";
import traceDuplicate from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptDuplicate.json";
import traceForget from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptForget.json";
import traceLateAck from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptLateAck.json";
import traceLateFailure from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptLateFailure.json";
import traceNavigation from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptNavigation.json";
import traceObserved from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptObserved.json";
import traceQueue from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptQueue.json";
import traceReceipt from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptReceipt.json";
import traceRepeat from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptRepeat.json";
import traceSubmit from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptSubmit.json";
import traceUnseen from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptUnseen.json";
import traceWaiting from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterruptWaiting.json";
import traceGreen1 from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterrupt.sample-1.json";
import traceGreen2 from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterrupt.sample-2.json";
import traceGreen3 from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterrupt.sample-3.json";
import traceGreen4 from "../../../crates/gents/proofs/tla/generated/traces/MCDesktopInterrupt.sample-4.json";
import { acceptedChat, acceptedChatReply } from "./chat-delivery-fixture";
import { deferred } from "./deferred";
import { goalDeliveryStorage } from "./goal-delivery-storage";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { SessionScreen } from "@/ui/screens/SessionScreen";
import { SETTLE_MS } from "@/ui/screens/stream-reveal";
import {
  type ChatSendRequest,
  type DesktopSessionSnapshot,
  projectDeploymentOperationalState,
  type DeploymentView,
} from "@source-inc/gents-desktop-client";
import { projectChatShell } from "@source-inc/gents-desktop-chat";
import type { DesktopApp } from "@/hooks/desktopApp";
import { node, testApp, withApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";
import { MemoryNavProvider } from "@gents/shell";
import { writeSession } from "@/hooks/sessionStore";
import { composerText, typeInComposer, typeText } from "./composer-field";
import { CHAT_SEND_DEADLINE_MS } from "@/hooks/chatDelivery";
import { loadChatDrafts } from "@/hooks/chatDrafts";
import { goalControl, observedGoal } from "./goal-state-fixture";
import { liveAssistant, pendingUserTurn } from "./timeline-fixture";

const navigate = vi.hoisted(() => vi.fn());
const markdownRender = vi.hoisted(() => vi.fn());
vi.mock("@/ui/screens/Markdown", () => ({
  CopyButton: () => null,
  Markdown: ({ children }: { children: string }) => {
    markdownRender(children);
    return <div>{children}</div>;
  },
}));
vi.mock("@/ui/lib/router", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/ui/lib/router")>()),
  navigate,
}));

beforeEach(() => {
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
});

vi.mock("@/ui/screens/BehaviorPicker", () => ({
  AgentPicker: () => null,
}));

const NODE = deployment.nodeDid;

function heldSession(over: Partial<DesktopSessionSnapshot> = {}) {
  return {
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
    ...over,
  } as unknown as DesktopSessionSnapshot;
}

function screenApp({
  session = null,
  nodeOverrides = {},
  sendChatMessage = vi.fn(acceptedChatReply),
  api = {},
}: {
  session?: DesktopSessionSnapshot | null;
  nodeOverrides?: Record<string, unknown>;
  sendChatMessage?: ReturnType<typeof vi.fn>;
  api?: Record<string, unknown>;
} = {}) {
  const app = testApp({
    api: {
      sendChatMessage,
      sessionProvenance: vi.fn().mockResolvedValue(null),
      fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
      ...api,
    },
    deployments: [node(nodeOverrides)],
    session,
    selection: { nodeDid: NODE, sessionId: session?.sessionId ?? null },
  });
  return { app, sendChatMessage };
}

function renderScreen(app: DesktopApp) {
  return render(
    <MemoryNavProvider
      initial={{
        name: "session",
        sessionId: app.stores.selection.getState().sessionId,
      }}
    >
      <SessionScreen />
    </MemoryNavProvider>,
    { wrapper: withApp(app) },
  );
}

function hold(app: DesktopApp, session: DesktopSessionSnapshot) {
  act(() => {
    app.stores.selection.setState({ sessionId: session.sessionId });
    writeSession(app.stores.session, session);
  });
}

describe("SessionScreen canonical composer admission", () => {
  it("keeps transcript markdown out of real context-owned draft updates", async () => {
    const { app } = screenApp({
      session: heldSession({
        timelineItems: [
          {
            kind: "assistantMessage",
            itemKey: "assistant-stable",
            sequence: 1,
            content: "Stable transcript",
            reasoning: null,
            timestamp: null,
            reconstruction: { state: "ready" },
          },
        ] satisfies DesktopSessionSnapshot["timelineItems"],
      }),
    });
    markdownRender.mockClear();
    renderScreen(app);
    expect(markdownRender).toHaveBeenCalledTimes(1);
    await typeText(screen.getByLabelText("Message"), "a real draft");
    expect(composerText(screen.getByLabelText("Message"))).toBe("a real draft");
    expect(markdownRender).toHaveBeenCalledTimes(1);
  });

  it("does not erase text edited while the prior draft is being accepted", async () => {
    let resolve!: (result: { sessionId: string; requestId: string }) => void;
    const pending = new Promise<{ sessionId: string; requestId: string }>((done) => {
      resolve = done;
    });
    const { app } = screenApp({
      session: heldSession(),
      sendChatMessage: vi.fn(async (request) => {
        await pending;
        return acceptedChat(request);
      }),
    });
    renderScreen(app);
    typeInComposer(screen.getByLabelText("Message"), "send this");
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    typeInComposer(screen.getByLabelText("Message"), "keep this next message");
    await act(async () => {
      resolve({ sessionId: "session", requestId: "accepted" });
      await pending;
    });
    expect(composerText(screen.getByLabelText("Message"))).toBe(
      "keep this next message",
    );
  });

  it("restores each session draft without carrying text into another session", () => {
    const first = heldSession();
    const second = heldSession({ sessionId: "second" });
    const { app } = screenApp({ session: first });
    renderScreen(app);
    typeInComposer(screen.getByLabelText("Message"), "first draft");
    hold(app, second);
    expect(composerText(screen.getByLabelText("Message"))).toBe("");
    typeInComposer(screen.getByLabelText("Message"), "second draft");
    hold(app, first);
    expect(composerText(screen.getByLabelText("Message"))).toBe("first draft");
    hold(app, second);
    expect(composerText(screen.getByLabelText("Message"))).toBe("second draft");
  });
  it("uses the selected non-default agent decision, never the default or retry path", () => {
    const selected = (defaultReady: boolean, selectedReady: boolean) => {
      const deployment = {
        nodeDid: "did:key:agent",
        dialSucceeded: true,
        runtimeConnection: "connected",
        chatSafe: true,
        node: { nodeDid: "did:key:agent", defaultAgentDid: "default" },
        agents: [
          {
            agentDid: "default",
            displayName: "Default",
            enabled: true,
            isDefault: true,
          },
          {
            agentDid: "selected",
            displayName: "Selected",
            enabled: true,
            isDefault: false,
          },
        ],
        nodeReadiness: {
          source: { state: "current" },
          activeGeneration: 1,
          routerGeneration: 1,
          updatedAt: "2026-09-15T00:00:00Z",
          agents: [
            defaultReady
              ? { state: "ready", agentDid: "default" }
              : {
                  state: "unavailable",
                  agentDid: "default",
                  reason: "backend_disabled",
                },
            selectedReady
              ? { state: "ready", agentDid: "selected" }
              : {
                  state: "unavailable",
                  agentDid: "selected",
                  reason: "backend_disabled",
                },
          ],
        },
        sessions: [],
      } as unknown as DeploymentView;
      return projectChatShell({
        clientAvailable: true,
        selectedNodeDid: deployment.nodeDid,
        selectedSessionId: null,
        sending: false,
        session: null,
        selectedSessionSummary: null,
        localWorkflow: { kind: "ready" },
        operationalState: projectDeploymentOperationalState(
          deployment,
          "selected",
          null,
        ),
      }).nonEmptyContentSendStatus;
    };

    expect(selected(false, true)).toEqual({ kind: "ready" });
    expect(selected(true, false)).toMatchObject({
      kind: "disabled",
      reason: "agentUnavailable",
    });
  });

  it("keeps an empty composer editable, then submits when canonical admission is ready", async () => {
    const user = userEvent.setup();
    const { app, sendChatMessage } = screenApp();
    renderScreen(app);

    const message = screen.getByRole("textbox", { name: "Message" });
    const send = screen.getByRole("button", { name: "Send" });
    expect(message).not.toHaveAttribute("aria-disabled");
    expect(send).toBeDisabled();
    await typeText(message, "hello");
    expect(send).toBeEnabled();
    await user.click(send);
    expect(sendChatMessage).toHaveBeenCalledWith(
      expect.objectContaining({
        content: "hello",
        agentDid: "default",
        sessionId: expect.any(String),
      }),
    );
  });

  it("clears accepted text only in its origin after navigating away", async () => {
    navigate.mockClear();
    let resolve!: (value: { sessionId: string; requestId: string }) => void;
    const sendChatMessage = vi.fn(async (request) => {
      await new Promise<{ sessionId: string; requestId: string }>((next) => {
        resolve = next;
      });
      return acceptedChat(request);
    });
    const { app } = screenApp({ sendChatMessage });
    renderScreen(app);
    typeInComposer(screen.getByLabelText("Message"), "keep this draft");
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    act(() => app.actions.selectNode("did:key:other-agent"));
    typeInComposer(screen.getByLabelText("Message"), "unrelated draft");
    await act(async () => {
      resolve({ sessionId: "old-session", requestId: "old-request" });
      await Promise.resolve();
    });

    expect(sendChatMessage).toHaveBeenCalledOnce();
    expect(composerText(screen.getByLabelText("Message"))).toBe("unrelated draft");
    expect(navigate).not.toHaveBeenCalled();
    act(() => app.actions.selectNode(NODE));
    expect(composerText(screen.getByLabelText("Message"))).toBe("");
  });

  it("preserves a canonical refusal for a non-empty local draft", () => {
    const { app, sendChatMessage } = screenApp({
      nodeOverrides: { runtimeConnection: "refused" },
    });
    renderScreen(app);
    const status = app.view.getState().shellProjection.nonEmptyContentSendStatus;
    expect(status).toMatchObject({ kind: "disabled", reason: "runtimeNotConnected" });

    typeInComposer(screen.getByLabelText("Message"), "hello");
    const send = screen.getByRole("button", { name: "Send" });
    expect(screen.getByRole("textbox", { name: "Message" })).toHaveAttribute(
      "aria-disabled",
      "true",
    );
    expect(send).toBeDisabled();
    expect(screen.getByLabelText("Message")).toHaveAttribute(
      "aria-placeholder",
      status.kind === "disabled" ? status.hint : "",
    );
    fireEvent.click(send);
    expect(sendChatMessage).not.toHaveBeenCalled();
  });

  it("says a session this app can't send into is read-only before anything is typed", () => {
    const reason = "Read-only. Message the session that started it.";
    const { app, sendChatMessage } = screenApp({
      session: heldSession({ sessionId: "worker", turnState: "completed" }),
      nodeOverrides: {
        sessions: [
          {
            sessionId: "worker",
            nodeDid: NODE,
            requesterDid: NODE,
            turnState: "completed",
            latestRequestId: "request",
            unsendableReason: reason,
          },
        ],
      },
    });
    renderScreen(app);
    expect(app.view.getState().shellProjection.nonEmptyContentSendStatus).toMatchObject(
      {
        kind: "disabled",
        reason: "sessionNotOwned",
      },
    );
    const message = screen.getByRole("textbox", { name: "Message" });
    expect(message).toHaveAttribute("aria-disabled", "true");
    expect(message).toHaveAttribute("aria-placeholder", reason);
    expect(sendChatMessage).not.toHaveBeenCalled();
  });

  it.each([
    ["a new session", null],
    ["an open session", heldSession()],
  ])("asks the system not to correct or predict text in %s", (_, session) => {
    renderScreen(screenApp({ session }).app);
    const field = screen.getByRole("textbox", { name: "Message" });
    expect(field).toHaveAttribute("autocorrect", "off");
    expect(field).toHaveAttribute("autocapitalize", "off");
    expect(field).toHaveAttribute("writingsuggestions", "false");
  });

  it("steers a follow-up by default, and queues one sent with the modified Enter", async () => {
    for (const [modifier, delivery] of [
      [{}, "steer"],
      [{ metaKey: true }, "queue"],
      [{ ctrlKey: true }, "queue"],
    ] as const) {
      let release!: () => void;
      const pending = new Promise<void>((resolve) => (release = resolve));
      const sendChatMessage = vi.fn(async (request: ChatSendRequest) => {
        await pending;
        return acceptedChat(request);
      });
      const { app } = screenApp({
        session: heldSession({ turnState: "running" }),
        sendChatMessage,
      });
      const view = renderScreen(app);
      const message = screen.getByLabelText("Message");
      typeInComposer(message, "and this");
      await act(async () => {
        fireEvent.keyDown(message, { key: "Enter", ...modifier });
      });
      await waitFor(() => expect(loadChatDrafts().chatDrafts).toHaveLength(1));
      expect(JSON.parse(loadChatDrafts().chatDrafts[0]!.requestJson)).toMatchObject({
        content: "and this",
        delivery,
      });
      await act(async () => release());
      await waitFor(() => expect(loadChatDrafts().chatDrafts).toHaveLength(0));
      view.unmount();
    }
  });

  it("re-enables the rendered existing-session composer after terminal interruption", () => {
    const { app } = screenApp({ session: heldSession({ turnState: "running" }) });
    renderScreen(app);
    expect(screen.getByRole("button", { name: "Stop" })).toBeEnabled();
    typeInComposer(screen.getByLabelText("Message"), "follow up");
    expect(screen.getByRole("button", { name: "Steer" })).toBeEnabled();
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();

    hold(app, heldSession({ turnState: "interrupted" }));
    expect(screen.getByRole("button", { name: "Send" })).toBeEnabled();
    expect(composerText(screen.getByLabelText("Message"))).toBe("follow up");
  });
});

const queuedTurn = (requestId: string, content: string) => ({
  requestId,
  content,
  selectedSkillIds: [],
  lifecycleState: "pending" as const,
  foldedIntoRequestId: null,
  origin: null,
  createdAt: "2026-10-07T12:00:00Z",
});

const userEntry = (
  itemKey: string,
  sequence: number,
  content: string,
  input: string,
) => ({
  kind: "userMessage" as const,
  itemKey,
  requestId: "doc-request",
  inputRequestId: input,
  ownsTurn: itemKey === "authored:doc-request:prompt",
  sequence,
  content,
  timestamp: null,
  reconstruction: { state: "ready" as const },
});

describe("SessionScreen messages queued behind a running turn", () => {
  it.each([
    traceClaim,
    traceSteerAfterStop,
    traceDraft,
    traceDuplicate,
    traceForget,
    traceLateAck,
    traceLateFailure,
    traceNavigation,
    traceObserved,
    traceQueue,
    traceReceipt,
    traceRepeat,
    traceSubmit,
    traceUnseen,
    traceWaiting,
    traceGreen1,
    traceGreen2,
    traceGreen3,
    traceGreen4,
  ])("replays $config through the session composer", async (trace) => {
    expect(trace.spec).toBe("DesktopInterrupt");
    const replies = new Map<string, ReturnType<typeof deferred<void>>>();
    const interruptRequest = vi.fn(({ requestId }: { requestId: string }) => {
      const reply = deferred();
      replies.set(requestId, reply);
      return reply.promise;
    });
    const accepted = deferred();
    const sendChatMessage = vi.fn(async (request: ChatSendRequest) => {
      await accepted.promise;
      return acceptedChat(request);
    });
    const message = "one follow-up";
    type Snapshot = (typeof trace.steps)[number]["after"];
    const id = (actor: string) =>
      actor === "U" ? sendChatMessage.mock.calls[0]![0].requestId! : actor;
    const owner = (s: Snapshot) => (s.away ? "X" : s.turn);
    const snapshot = (s: Snapshot) => {
      const turn = owner(s);
      const requestId = sendChatMessage.mock.calls[0]?.[0].requestId;
      const queued = s.input === "queued";
      const published = s.input === "published";
      const folded = s.input === "folded";
      const claimed = s.input === "claimed";
      const observed = (s.observed as string[]).includes(turn);
      return heldSession({
        sessionId: s.away ? "other" : "session",
        turnState: s.away
          ? "running"
          : s.life === "waiting_for_claim"
            ? "waitingForClaim"
            : s.life,
        latestRequestId: id(turn),
        latestRequestOutcome: observed
          ? {
              failureReason: null,
              cancelCause: {
                cause: "userCancelled",
                source: "requestInterrupt",
                confidence: "direct",
                at: null,
                evidence: [],
              },
            }
          : null,
        queuedTurns: queued && turn === "A" ? [queuedTurn(requestId!, message)] : [],
        pendingQueue:
          queued || published
            ? [
                {
                  requestId: requestId!,
                  requestDocId: "doc-U",
                  editable: true,
                  steerable: true,
                  content: message,
                  editGroup: "group",
                },
              ]
            : null,
        foldedInputs: folded
          ? [{ requestId: requestId!, foldedIntoRequestId: "A" }]
          : [],
        timelineItems:
          folded || claimed
            ? [userEntry("authored:doc-U:prompt", 1, message, requestId!)]
            : published
              ? [
                  {
                    ...queuedTurn(requestId!, message),
                    kind: "pendingUserTurn",
                    itemKey: "pending:doc-U",
                  },
                ]
              : [],
      });
    };
    const { app } = screenApp({
      session: snapshot(trace.steps[0]!.before),
      api: { interruptRequest },
      sendChatMessage,
    });
    renderScreen(app);
    const field = () => screen.getByLabelText("Message");
    const button = (name: string) => screen.getByRole("button", { name });
    for (const { action, actor, before, after } of trace.steps) {
      switch (action) {
        case "Write":
          typeInComposer(field(), message);
          break;
        case "Send":
          await act(async () => {
            fireEvent.keyDown(field(), {
              key: "Enter",
              metaKey: after.delivery === "queue",
            });
          });
          await waitFor(() => expect(sendChatMessage).toHaveBeenCalledTimes(1));
          expect(sendChatMessage.mock.calls[0]![0].delivery).toBe(after.delivery);
          break;
        case "Click":
        case "Escape": {
          const calls = interruptRequest.mock.calls.length;
          if (action === "Click" && before.draft) {
            await userEvent.click(button("Add to message"));
            await userEvent.click(
              await screen.findByRole("menuitem", { name: "Stop current turn" }),
            );
          } else if (action === "Click") fireEvent.click(button("Stop"));
          else fireEvent.keyDown(field(), { key: "Escape", repeat: before.held });
          if (action === "Escape" && before.held)
            expect(interruptRequest).toHaveBeenCalledTimes(calls);
          else {
            expect(interruptRequest).toHaveBeenCalledTimes(calls + 1);
            expect(interruptRequest).toHaveBeenLastCalledWith({
              nodeDid: NODE,
              requestId: id(owner(before)),
              cause: "userCancelled",
            });
          }
          break;
        }
        case "KeyUp":
          fireEvent.keyUp(field(), { key: "Escape" });
          break;
        case "Accept":
        case "Reject": {
          const request = id(String(actor));
          const reply = replies.get(request)!;
          replies.delete(request);
          await act(async () => {
            if (action === "Accept") reply.resolve();
            else reply.reject(new Error("interrupt refused"));
          });
          break;
        }
        case "Navigate":
        case "Start":
        case "Handoff":
        case "ObserveStop":
        case "ObserveQueue":
        case "Publish":
        case "Claim":
        case "Fold":
          hold(app, snapshot(after));
          break;
        case "Acknowledge":
          await act(async () => accepted.resolve());
          break;
        default:
          throw new Error("Unmapped DesktopInterrupt step " + action);
      }
      const current = owner(after);
      // The fault traces corrupt requested. The model's independent obligation
      // survives the reply. A held key must never create a new obligation.
      const owed: readonly string[] = after.repeatedStop ? before.owed : after.owed;
      const chat = app.stores.chat.getState();
      expect(chat.stoppingTurns).toHaveLength(owed.length);
      for (const turn of owed)
        expect(chat.stoppingTurns).toContainEqual({
          nodeDid: NODE,
          sessionId: turn === "X" ? "other" : "session",
          requestId: id(turn),
        });
      if (!after.away && after.life === "completed") {
        expect(screen.queryByRole("button", { name: /^Stop(ping…)?$/ })).toBeNull();
        const calls = interruptRequest.mock.calls.length;
        fireEvent.keyDown(field(), { key: "Escape" });
        expect(interruptRequest).toHaveBeenCalledTimes(calls);
      } else {
        const stopping =
          owed.includes(current) || (after.observed as string[]).includes(current);
        if (after.draft) {
          expect(
            button(!stopping && after.life === "running" ? "Steer" : "Queue"),
          ).toBeEnabled();
        } else if (stopping) expect(button("Stopping…")).toBeDisabled();
        else expect(button("Stop")).toBeEnabled();
      }
      if (after.draft) expect(composerText(field())).toBe(message);
      if (after.input === "queued" || (after.input === "sent" && after.ack)) {
        expect(screen.getAllByTestId("queued-input")).toHaveLength(1);
        expect(screen.getByTestId("queued-input")).toHaveTextContent(message);
        expect(screen.getByTestId("transcript-panel")).not.toHaveTextContent(message);
      }
      if (["published", "folded", "claimed"].includes(after.input)) {
        expect(chat.optimisticPendingTurn).toBeNull();
        expect(screen.queryByTestId("queued-input")).toBeNull();
        expect(screen.getByTestId("transcript-panel")).toHaveTextContent(message);
      }
    }
    await act(async () => accepted.resolve());
  });

  it.each([pressAction, pressOwner, pressRepeat, pressGreen])(
    "replays $config through the shared action button",
    async (trace) => {
      const interruptRequest = vi.fn(() => new Promise<void>(() => {}));
      const first = trace.steps[0]!.before;
      const session = heldSession({
        turnState: "running",
        latestRequestId: first.owner,
      });
      const { app, sendChatMessage } = screenApp({
        session,
        api: { interruptRequest },
      });
      renderScreen(app);
      const field = screen.getByLabelText("Message");
      if (first.draft) typeInComposer(field, "one more thing");
      const primary = () =>
        within(screen.getByTestId("composer")).getByRole("button", {
          name: /^(Stop|Steer)$/,
        });
      for (const { action, after } of trace.steps) {
        switch (action) {
          case "Press":
            fireEvent.pointerDown(primary());
            break;
          case "Handoff":
            hold(app, { ...session, latestRequestId: after.owner });
            break;
          case "Clear":
            typeInComposer(field, "");
            break;
          case "Release":
            fireEvent.pointerUp(primary());
            await act(async () => {
              fireEvent.click(primary());
            });
            break;
          case "Repeat":
            expect(fireEvent.keyDown(primary(), { key: "Enter", repeat: true })).toBe(
              false,
            );
            break;
          default:
            throw new Error("Unmapped button step " + action);
        }
        expect(interruptRequest).toHaveBeenCalledTimes(
          after.result === "ok" && !first.draft ? 1 : 0,
        );
        expect(sendChatMessage).toHaveBeenCalledTimes(
          after.result === "ok" && first.draft ? 1 : 0,
        );
      }
    },
  );

  it("blocks held Enter and a Space press crossing a handoff", async () => {
    const interruptRequest = vi.fn(() => new Promise<void>(() => {}));
    const session = heldSession({ turnState: "running", latestRequestId: "A" });
    const { app } = screenApp({ session, api: { interruptRequest } });
    renderScreen(app);
    const user = userEvent.setup();
    const stop = screen.getByRole("button", { name: "Stop" });
    stop.focus();
    await user.keyboard("[Space>]");
    hold(app, { ...session, latestRequestId: "B" });
    await user.keyboard("[/Space]");
    expect(fireEvent.keyDown(stop, { key: "Enter", repeat: true })).toBe(false);
    expect(interruptRequest).not.toHaveBeenCalled();
    await user.keyboard("[Enter]");
    expect(interruptRequest).toHaveBeenCalledWith(
      expect.objectContaining({ requestId: "B" }),
    );
  });

  it("ignores a held Stop across handoff and accepts a fresh press", async () => {
    const interruptRequest = vi.fn(() => new Promise<void>(() => {}));
    const session = heldSession({ turnState: "running", latestRequestId: "A" });
    const { app } = screenApp({ session, api: { interruptRequest } });
    renderScreen(app);
    const stop = () => screen.getByRole("button", { name: "Stop" });
    const user = userEvent.setup();
    await user.pointer({ target: stop(), keys: "[MouseLeft>]" });
    hold(app, { ...session, latestRequestId: "B" });
    await user.pointer({ target: stop(), keys: "[/MouseLeft]" });
    expect(interruptRequest).not.toHaveBeenCalled();
    await user.click(stop());
    expect(interruptRequest).toHaveBeenCalledWith(
      expect.objectContaining({ requestId: "B" }),
    );
  });

  it("says on Stop that waiting messages are still sent, only while some wait", () => {
    const entry = (name: string) => ({
      requestId: name,
      requestDocId: `doc-${name}`,
      editable: true,
      steerable: true,
      content: name,
      editGroup: "group",
    });
    const session = heldSession({ turnState: "running", latestRequestId: "A" });
    const { app } = screenApp({ session });
    renderScreen(app);
    const note = () => screen.queryByText(/Stop ends this turn/)?.textContent;
    expect(note()).toBeUndefined();
    act(() => hold(app, { ...session, pendingQueue: [entry("one")] }));
    expect(note()).toBe(
      "Stop ends this turn. Your waiting message will still be sent.",
    );
    act(() => hold(app, { ...session, pendingQueue: [entry("one"), entry("two")] }));
    expect(note()).toBe(
      "Stop ends this turn. Your waiting messages will still be sent.",
    );
    typeInComposer(screen.getByLabelText("Message"), "another");
    expect(note()).toBeUndefined();
  });

  it("closes the draft action menu when its turn changes", async () => {
    const interruptRequest = vi.fn(() => new Promise<void>(() => {}));
    const session = heldSession({ turnState: "running", latestRequestId: "A" });
    const { app, sendChatMessage } = screenApp({ session, api: { interruptRequest } });
    renderScreen(app);
    typeInComposer(screen.getByLabelText("Message"), "keep this");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Add to message" }));
    const item = await screen.findByRole("menuitem", { name: "Stop current turn" });
    await user.pointer({ target: item, keys: "[MouseLeft>]" });
    hold(app, { ...session, latestRequestId: "B" });
    expect(item).not.toBeInTheDocument();
    await user.pointer({ target: document.body, keys: "[/MouseLeft]" });
    expect(interruptRequest).not.toHaveBeenCalled();
    expect(sendChatMessage).not.toHaveBeenCalled();
    expect(composerText(screen.getByLabelText("Message"))).toBe("keep this");
  });

  it("does not offer chat delivery for a pasted goal while busy", async () => {
    const { app, sendChatMessage } = screenApp({
      session: heldSession({ turnState: "running" }),
    });
    renderScreen(app);
    const field = screen.getByLabelText("Message");
    typeInComposer(field, "/goal Write docs");
    expect(screen.getByRole("button", { name: "Set Goal" })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Steer" })).toBeNull();
    expect(screen.getByRole("button", { name: "Stop" })).toBeEnabled();
    fireEvent.keyDown(field, { key: "Enter", ctrlKey: true });
    expect(sendChatMessage).not.toHaveBeenCalled();
    expect(composerText(field)).toBe("/goal Write docs");
    await userEvent.click(screen.getByRole("button", { name: "Add to message" }));
    expect(screen.queryByRole("menuitem", { name: "Queue for later" })).toBeNull();
  });

  it("offers the alternate delivery from the menu for either preference", async () => {
    for (const setting of ["steer", "queue"] as const) {
      preferences.setFollowUp(setting);
      const { app, sendChatMessage } = screenApp({
        session: heldSession({ turnState: "running" }),
      });
      const view = renderScreen(app);
      try {
        typeInComposer(screen.getByLabelText("Message"), "later");
        expect(
          screen.getByRole("button", { name: setting === "steer" ? "Steer" : "Queue" }),
        ).toBeEnabled();
        expect(screen.queryByRole("button", { name: "Send" })).toBeNull();
        await userEvent.click(screen.getByRole("button", { name: "Add to message" }));
        const alternate = setting === "steer" ? "Queue for later" : "Steer this turn";
        await userEvent.click(await screen.findByRole("menuitem", { name: alternate }));
        await waitFor(() => expect(sendChatMessage).toHaveBeenCalledTimes(1));
        expect(sendChatMessage.mock.calls[0]![0].delivery).toBe(
          setting === "steer" ? "queue" : "steer",
        );
      } finally {
        view.unmount();
        preferences.setFollowUp("steer");
      }
    }
  });

  it("keeps Stop reachable with a draft and never steers into a stopping turn", async () => {
    const interruptRequest = vi.fn(() => new Promise<void>(() => {}));
    const { app, sendChatMessage } = screenApp({
      session: heldSession({ turnState: "running" }),
      api: { interruptRequest },
    });
    renderScreen(app);
    const field = screen.getByLabelText("Message");
    fireEvent.keyDown(field, { key: "Enter" });
    expect(interruptRequest).not.toHaveBeenCalled();
    typeInComposer(field, "save this");
    await userEvent.click(screen.getByRole("button", { name: "Add to message" }));
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Stop current turn" }),
    );
    expect(interruptRequest).toHaveBeenCalledTimes(1);
    expect(composerText(field)).toBe("save this");
    expect(screen.getByRole("button", { name: "Queue" })).toBeEnabled();
    fireEvent.keyDown(field, { key: "Enter", ctrlKey: true });
    await waitFor(() => expect(sendChatMessage).toHaveBeenCalledTimes(1));
    expect(sendChatMessage.mock.calls[0]![0].delivery).toBe("queue");
  });

  it("sends a direct steer from the composer without needing a keyboard shortcut", async () => {
    const { app, sendChatMessage } = screenApp({
      session: heldSession({ turnState: "running" }),
    });
    renderScreen(app);
    typeInComposer(screen.getByLabelText("Message"), "use the other file");
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Steer" }));
    });
    await waitFor(() => expect(sendChatMessage).toHaveBeenCalledTimes(1));
    expect(sendChatMessage.mock.calls[0]![0]).toMatchObject({
      delivery: "steer",
      content: "use the other file",
    });
  });

  it.each([traceUnfenced, traceHandoff])(
    "resolves the physical queue before steering in $config",
    async (trace) => {
      const running = heldSession({
        turnState: "running",
        latestRequestId: "A",
        latestRequestDocId: "doc-A",
      });
      const follow = queuedTurn("user", "one follow-up");
      const delivered = deferred();
      const steerPendingMessage = vi.fn(
        async (request: { expectedTurnDocId?: string }) => {
          await delivered.promise;
          if (request.expectedTurnDocId !== current.latestRequestDocId)
            throw new Error("Turn changed");
          return { requestIds: [], requestDocIds: [] };
        },
      );
      const read = deferred<DesktopSessionSnapshot>();
      const fetchSessionSnapshot = vi.fn(() => read.promise);
      const { app } = screenApp({
        session: running,
        api: { steerPendingMessage, fetchSessionSnapshot },
      });
      renderScreen(app);
      const listed = {
        ...running,
        queuedTurns: [follow],
        pendingQueue: [
          {
            requestId: "user",
            requestDocId: "doc",
            editable: true,
            steerable: true,
            editGroup: "group",
            content: follow.content,
          },
        ],
      };
      let current = running;
      for (const step of trace.steps) {
        switch (step.action) {
          case "Send":
            act(() =>
              chat.showPendingTurn(
                app.stores.chat,
                {
                  ...follow,
                  nodeDid: NODE,
                  sessionId: running.sessionId,
                  queuedBehind: "A",
                },
                true,
              ),
            );
            expect(screen.getByRole("button", { name: "Steer" })).toBeEnabled();
            break;
          case "Click":
            fireEvent.click(screen.getByRole("button", { name: "Steer" }));
            expect(screen.getByRole("button", { name: "Steering…" })).toBeDisabled();
            if (!step.before.listed) expect(steerPendingMessage).not.toHaveBeenCalled();
            break;
          case "QueueRead":
            hold(app, listed);
            break;
          case "Handoff":
            current = { ...listed, latestRequestId: "B", latestRequestDocId: "doc-B" };
            hold(app, current);
            break;
          case "Deliver":
            expect(steerPendingMessage).toHaveBeenCalledWith(
              expect.objectContaining({ expectedTurnDocId: "doc-A" }),
            );
            await act(async () => {
              delivered.resolve();
              read.resolve(current);
            });
            expect(steerPendingMessage.mock.results[0]?.value).toBeDefined();
            await expect(steerPendingMessage.mock.results[0]!.value).rejects.toThrow(
              "Turn changed",
            );
            break;
          default:
            throw new Error(step.action);
        }
      }
      await act(async () => {
        read.resolve(listed);
        delivered.resolve();
      });
      if (current === running) {
        expect(steerPendingMessage).toHaveBeenCalledTimes(1);
        expect(steerPendingMessage).toHaveBeenCalledWith({
          sessionId: "session",
          nodeDid: NODE,
          requestDocId: "doc",
          expectedTurnDocId: "doc-A",
          expectedRequestDocIds: ["doc"],
        });
      } else expect(steerPendingMessage).toHaveBeenCalledTimes(1);
    },
  );

  it("isolates queued receipts and terminal output by node and physical owner", () => {
    const session = heldSession({ turnState: "running", latestRequestDocId: "one" });
    const { app } = screenApp({ session });
    renderScreen(app);
    act(() =>
      chat.showPendingTurn(
        app.stores.chat,
        { ...queuedTurn("q", "local only"), nodeDid: NODE, sessionId: "session" },
        true,
      ),
    );
    expect(screen.getByTestId("queued-input")).toHaveTextContent("local only");
    act(() => app.stores.selection.setState({ nodeDid: "another" }));
    hold(app, { ...session, nodeDid: "another", latestRequestId: "q" });
    expect(screen.queryByText("local only")).toBeNull();
    expect(app.stores.chat.getState().optimisticPendingTurn?.requestId).toBe("q");
    act(() => app.stores.selection.setState({ nodeDid: NODE }));
    hold(app, {
      ...session,
      turnState: "completed",
      timelineItems: [
        {
          kind: "assistantMessage",
          itemKey: "partial",
          requestId: "request",
          sequence: 1,
          content: "saved output",
          reasoning: null,
          timestamp: null,
          reconstruction: { state: "ready" },
        },
      ],
    });
    hold(app, session);
    expect(app.stores.session.getState().session?.timelineItems[0]?.itemKey).toBe(
      "partial",
    );
    hold(app, { ...session, latestRequestDocId: "two" });
    expect(app.stores.session.getState().session?.turnState).toBe("running");
  });

  it.each([traceBlink, traceReopen])(
    "keeps interrupt feedback stable through $config",
    (trace) => {
      const running = heldSession({ latestRequestId: "A", turnState: "running" });
      const { app } = screenApp({ session: running });
      renderScreen(app);
      const cancelled = {
        failureReason: null,
        cancelCause: {
          cause: "userCancelled",
          source: "requestInterrupt",
          confidence: "direct",
          at: null,
          evidence: [],
        },
      } as const;
      for (const { action, before } of trace.steps) {
        switch (action) {
          case "Commit":
          case "FinishWrite":
          case "Read":
            break; // Internal runtime steps have no projection yet.
          case "Notice":
          case "Settle":
            hold(app, {
              ...running,
              turnState: action === "Settle" ? "interrupted" : "running",
              latestRequestOutcome: {
                ...cancelled,
                cancelCause: { ...cancelled.cancelCause, evidence: [] },
              },
            });
            break;
          case "Refresh":
            hold(app, { ...running, queuedTurns: [queuedTurn("B", "later input")] });
            expect(screen.getByTestId("queued-input")).toHaveTextContent("later input");
            expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
            if (before.seen === "interrupted")
              expect(screen.getByTestId("stopped-notice")).toBeVisible();
            else
              expect(screen.getByRole("button", { name: "Stopping…" })).toBeDisabled();
            break;
          default:
            throw new Error("Unexpected interrupt delivery action " + action);
        }
      }
      hold(app, { ...running, latestRequestId: "B" });
      expect(screen.getByRole("button", { name: "Stop" })).toBeEnabled();
    },
  );

  it.each(["running", "waitingForClaim"])(
    "interrupts the %s owner during a follow-up submission",
    async (turnState) => {
      const held = deferred();
      const interruptRequest = vi.fn().mockResolvedValue({});
      const sendChatMessage = vi.fn(async (request: ChatSendRequest) => {
        await held.promise;
        return acceptedChat(request);
      });
      const { app } = screenApp({
        session: heldSession({ turnState, latestRequestId: "A" }),
        api: { interruptRequest },
        sendChatMessage,
      });
      renderScreen(app);
      const field = screen.getByLabelText("Message");
      typeInComposer(field, "follow up");
      await act(async () => {
        fireEvent.keyDown(field, { key: "Enter" });
      });
      await waitFor(() => expect(sendChatMessage).toHaveBeenCalledTimes(1));
      const button = screen.getByRole("button", { name: "Stop" });
      act(() => {
        field.dispatchEvent(
          new KeyboardEvent("keydown", {
            key: "Escape",
            bubbles: true,
            cancelable: true,
          }),
        );
        button.click();
      });
      expect(interruptRequest).toHaveBeenCalledExactlyOnceWith({
        nodeDid: NODE,
        requestId: "A",
        cause: "userCancelled",
      });
      await act(async () => held.resolve());
      expect(screen.getByRole("button", { name: "Stopping…" })).toBeDisabled();
    },
  );

  it("says once that a turn waits for the node, until the node claims it", () => {
    const live = liveAssistant({ itemKey: "live", content: "A reply" });
    const pending = pendingUserTurn({
      itemKey: "sent",
      requestId: "request",
      content: "again",
    });
    const waiting = heldSession({
      turnState: "waitingForClaim",
      timelineItems: [pending, live],
    });
    const { app } = screenApp({ session: waiting });
    renderScreen(app);
    const status = () => screen.getByTestId("activity-status");
    expect(screen.getAllByText("Waiting for the node…")).toHaveLength(1);
    expect(status()).toHaveTextContent("Waiting for the node…");
    hold(app, {
      ...waiting,
      turnState: "running",
      timelineItems: [userEntry("sent", 1, "again", "request"), live],
    });
    expect(status()).toHaveTextContent("Generating response…");
    expect(status()).not.toHaveTextContent("Thinking");
    expect(screen.queryByText("Waiting for the node…")).toBeNull();
  });

  it("offers queued Steer only from claim until Stop starts", async () => {
    const session = heldSession({
      turnState: "waitingForClaim",
      latestRequestId: "A",
      queuedTurns: [queuedTurn("q", "do this later")],
      pendingQueue: [
        {
          requestId: "q",
          requestDocId: "q-doc",
          editable: true,
          steerable: true,
          editGroup: "same",
          content: "do this later",
        },
      ],
    });
    const { app } = screenApp({
      session,
      api: { interruptRequest: vi.fn().mockResolvedValue({ accepted: true }) },
    });
    renderScreen(app);
    expect(screen.queryByRole("button", { name: "Steer" })).toBeNull();
    expect(screen.getByRole("button", { name: "Stop" })).toBeEnabled();
    hold(app, { ...session, turnState: "running" });
    expect(screen.getByRole("button", { name: "Steer" })).toBeEnabled();
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    });
    expect(screen.getByRole("button", { name: "Stopping…" })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Steer" })).toBeNull();
    expect(screen.getByTestId("queued-input")).toHaveTextContent("do this later");
  });

  it("does not steer a late send receipt into the next owner", async () => {
    const accepted = deferred();
    const sendChatMessage = vi.fn(async (request: ChatSendRequest) => {
      await accepted.promise;
      return acceptedChat(request);
    });
    const first = heldSession({
      turnState: "running",
      latestRequestId: "A",
      latestRequestDocId: "doc-A",
    });
    const { app } = screenApp({ session: first, sendChatMessage });
    renderScreen(app);
    const field = screen.getByLabelText("Message");
    typeInComposer(field, "for A");
    fireEvent.keyDown(field, { key: "Enter", ctrlKey: true });
    await waitFor(() => expect(sendChatMessage).toHaveBeenCalledTimes(1));
    hold(app, { ...first, latestRequestId: "B", latestRequestDocId: "doc-B" });
    await act(async () => accepted.resolve());
    expect(screen.getByTestId("queued-input")).toHaveTextContent("for A");
    expect(screen.queryByRole("button", { name: "Steer" })).toBeNull();
    expect(app.stores.chat.getState().sentTurns.at(-1)).toMatchObject({
      queuedBehind: "A",
      queuedBehindDoc: "doc-A",
    });
  });

  it("stops the physical request shown by the bridge", async () => {
    const interruptRequest = vi.fn().mockResolvedValue({
      requestId: "A",
      accepted: true,
      interruptedAt: "2026-12-20T00:00:00Z",
    });
    const session = heldSession({
      turnState: "running",
      latestRequestId: "A",
      latestRequestDocId: "doc-A",
    });
    const { app } = screenApp({ session, api: { interruptRequest } });
    renderScreen(app);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    });
    expect(interruptRequest).toHaveBeenCalledExactlyOnceWith({
      nodeDid: NODE,
      requestId: "A",
      requestDocId: "doc-A",
      cause: "userCancelled",
    });
    expect(
      app.stores.session.getState().session?.latestRequestOutcome?.cancelCause?.source,
    ).toBe("requestInterrupt");
    hold(app, { ...session, latestRequestDocId: "doc-B" });
    expect(screen.getByRole("button", { name: "Stop" })).toBeEnabled();
  });

  it("leaves modified Escape and composition to the editor", () => {
    const interruptRequest = vi.fn();
    const { app } = screenApp({
      session: heldSession({ turnState: "running" }),
      api: { interruptRequest },
    });
    renderScreen(app);
    for (const options of [
      { isComposing: true },
      { ctrlKey: true },
      { shiftKey: true },
      { metaKey: true },
      { altKey: true },
    ]) {
      fireEvent.keyDown(screen.getByLabelText("Message"), {
        key: "Escape",
        ...options,
      });
    }
    expect(interruptRequest).not.toHaveBeenCalled();
  });

  it("keeps pending user input visible once across a background handoff", () => {
    const queue = [
      {
        requestId: "wake",
        requestDocId: "doc-wake",
        content: "internal wake",
        editable: false,
        steerable: false,
        editGroup: null,
      },
      {
        requestId: "user",
        requestDocId: "doc-user",
        content: "answer me",
        editable: true,
        steerable: true,
        editGroup: "group",
      },
    ];
    const before = heldSession({
      turnState: "running",
      latestRequestId: "background",
      pendingQueue: queue,
      queuedTurns: [queuedTurn("user", "answer me")],
    });
    const { app } = screenApp({ session: before });
    renderScreen(app);
    for (const snapshot of [
      before,
      heldSession({
        turnState: "interrupted",
        latestRequestId: "background",
        pendingQueue: queue,
      }),
      heldSession({
        turnState: "running",
        latestRequestId: "scheduled",
        pendingQueue: queue,
      }),
    ]) {
      hold(app, snapshot);
      expect(screen.getAllByTestId("queued-input")).toHaveLength(1);
      expect(screen.getByTestId("queued-inputs")).toHaveTextContent("1 queued");
      expect(screen.getByTestId("queued-input")).toHaveTextContent("answer me");
      expect(screen.queryByText("internal wake")).toBeNull();
    }
    hold(
      app,
      heldSession({ turnState: "running", latestRequestId: "user", pendingQueue: [] }),
    );
    expect(screen.queryByTestId("queued-input")).toBeNull();
  });

  it("stops the background request while retaining queued user messages", async () => {
    const interruptRequest = vi.fn().mockResolvedValue({});
    const { app } = screenApp({
      session: heldSession({
        turnState: "running",
        latestRequestId: "background-completion-wake",
        pendingTurn: null,
        queuedTurns: [queuedTurn("queued-user", "send this next")],
      }),
      api: { interruptRequest },
    });
    renderScreen(app);
    expect(screen.getByTestId("queued-inputs")).toHaveTextContent("send this next");
    await userEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(interruptRequest).toHaveBeenCalledWith({
      requestId: "background-completion-wake",
      nodeDid: NODE,
      cause: "userCancelled",
    });
    expect(screen.getByTestId("queued-inputs")).toHaveTextContent("send this next");
  });

  it("keeps the composer usable and admits a message while the turn runs", async () => {
    const user = userEvent.setup();
    const { app, sendChatMessage } = screenApp({
      session: heldSession({
        turnState: "running",
        timelineItems: [
          userEntry("authored:doc-request:prompt", 1, "how are we looking", "request"),
        ],
      }),
    });
    renderScreen(app);
    const message = screen.getByRole("textbox", { name: "Message" });
    expect(message).not.toHaveAttribute("aria-disabled");
    expect(screen.getByRole("button", { name: "Stop" })).toBeEnabled();
    await typeText(message, "one more thing");
    await user.click(screen.getByRole("button", { name: "Steer" }));
    expect(sendChatMessage).toHaveBeenCalledWith(
      expect.objectContaining({ content: "one more thing", sessionId: "session" }),
    );
  });

  it("stacks queued messages on the composer, after the running turn, in queue order", () => {
    const { app } = screenApp({
      session: heldSession({
        turnState: "running",
        timelineItems: [
          userEntry("authored:doc-request:prompt", 1, "how are we looking", "request"),
        ],
        queuedTurns: [
          queuedTurn("first", "we should move faster"),
          queuedTurn("second", "and check the tests"),
        ],
      }),
    });
    renderScreen(app);
    expect(screen.getAllByTestId("queued-input").map((row) => row.textContent)).toEqual(
      ["we should move faster", "and check the tests"],
    );
    const transcript = screen.getByTestId("transcript-panel");
    const tray = screen.getByTestId("queued-inputs");
    expect(transcript.contains(tray)).toBe(false);
    expect(
      transcript.compareDocumentPosition(tray) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("renders folded messages once, as the claimed turn's own input", () => {
    const { app } = screenApp({
      session: heldSession({
        turnState: "running",
        timelineItems: [
          userEntry("authored:doc-request:prompt", 1, "how are we looking", "request"),
          userEntry(
            "authored:doc-request:folded:doc-first",
            2,
            "we should move faster",
            "first",
          ),
          userEntry(
            "authored:doc-request:folded:doc-second",
            3,
            "and check the tests",
            "second",
          ),
        ],
        foldedInputs: [
          { requestId: "first", foldedIntoRequestId: "request" },
          { requestId: "second", foldedIntoRequestId: "request" },
        ],
      }),
    });
    renderScreen(app);
    expect(screen.queryAllByTestId("queued-input")).toHaveLength(0);
    expect(screen.getAllByText("we should move faster")).toHaveLength(1);
    expect(screen.getAllByText("and check the tests")).toHaveLength(1);
    expect(screen.queryByText("Queued")).not.toBeInTheDocument();
  });

  it("shows a queued message the runtime ended before sending", () => {
    const { app } = screenApp({
      session: heldSession({
        timelineItems: [
          {
            kind: "pendingUserTurn",
            itemKey: "pending-dropped",
            requestId: "dropped",
            content: "never sent",
            selectedSkillIds: [],
            lifecycleState: "interrupted",
            foldedIntoRequestId: null,
            origin: null,
            createdAt: null,
          },
        ] as DesktopSessionSnapshot["timelineItems"],
      }),
    });
    renderScreen(app);
    expect(screen.getByText("Not sent · interrupted")).toBeInTheDocument();
  });
});

describe("SessionScreen automated inputs", () => {
  const durable = (itemKey: string, sequence: number) => ({
    itemKey,
    requestId: `doc-${itemKey}`,
    sequence,
    timestamp: null,
    reconstruction: { state: "ready" as const },
  });

  it("shows agent and event bodies in order and keeps internal inputs inspectable", async () => {
    const user = userEvent.setup();
    const { app } = screenApp({
      session: heldSession({
        timelineItems: [
          { kind: "userMessage", content: "start the review", ...durable("person", 1) },
          {
            kind: "assistantMessage",
            content: "started",
            reasoning: null,
            ...durable("answer", 2),
          },
          {
            kind: "automatedInput",
            origin: {
              kind: "sessionMessage",
              senderNodeDid: NODE,
              senderSessionId: "sender-session",
              senderRequestId: "sender-request",
              displayBody: "please review the diff\nit is in src/",
            },
            content:
              "[message source envelope]\n\nplease review the diff\nit is in src/",
            ...durable("message", 3),
          },
          {
            kind: "automatedInput",
            origin: {
              kind: "trigger",
              displayBody: "write the nightly report",
              triggerId: "nightly",
              triggerKind: "schedule",
            },
            content: "write the nightly report",
            ...durable("trigger", 4),
          },
          {
            kind: "automatedInput",
            origin: {
              kind: "backgroundCompletion",
              toolCallId: null,
              reason: null,
              resultRange: null,
              notification: true,
            },
            content: "<agent-notification>done</agent-notification>",
            ...durable("background", 5),
          },
          {
            kind: "automatedInput",
            origin: {
              kind: "goalContinuation",
              retry: null,
              goalId: "goal-1",
              sequence: 2,
            },
            content: "You are running under the durable goal controller",
            ...durable("goal", 6),
          },
        ] as DesktopSessionSnapshot["timelineItems"],
      }),
    });
    renderScreen(app);
    const items = screen.getAllByTestId("automated-input");
    expect(items.map((item) => item.textContent)).toEqual([
      expect.stringContaining("From another session"),
      expect.stringContaining("Schedule · nightly"),
      expect.stringContaining("Background result"),
      expect.stringContaining("Goal continuation · 2"),
    ]);
    const text = screen.getByTestId("transcript-panel").textContent ?? "";
    expect(text.indexOf("started")).toBeLessThan(text.indexOf("From another"));
    expect(
      within(items[0]!).getByRole("link", { name: "another session" }),
    ).toHaveAttribute("href", expect.stringContaining("sender-session"));
    expect(within(items[0]!).getByTestId("automated-input-body")).toHaveTextContent(
      "please review the diff",
    );
    expect(within(items[0]!).getByTestId("automated-input-body")).not.toHaveTextContent(
      "[message source envelope]",
    );
    expect(within(items[1]!).getByTestId("automated-input-body")).toHaveTextContent(
      "write the nightly report",
    );
    expect(within(items[2]!).queryByTestId("automated-input-body")).toBeNull();
    expect(within(items[3]!).queryByTestId("automated-input-body")).toBeNull();
    expect(within(items[0]!).queryByTestId("automated-input-content")).toBeNull();
    const show = within(items[0]!).getByRole("button", { name: "Show model input" });
    expect(show).toHaveAttribute("aria-expanded", "false");
    await user.click(show);
    expect(
      within(items[0]!).getByRole("button", { name: "Hide model input" }),
    ).toHaveAttribute("aria-expanded", "true");
    expect(within(items[0]!).getByTestId("automated-input-content")).toBeVisible();
    expect(within(items[0]!).getByTestId("automated-input-content").textContent).toBe(
      "[message source envelope]\n\nplease review the diff\nit is in src/",
    );
    await user.click(
      within(items[2]!).getByRole("button", {
        name: "Show model input: Background result",
      }),
    );
    expect(within(items[2]!).getByTestId("automated-input-content")).toBeVisible();
    expect(within(items[2]!).getByTestId("automated-input-content").textContent).toBe(
      "<agent-notification>done</agent-notification>",
    );
    await user.click(
      within(items[3]!).getByRole("button", { name: /^Show model input/ }),
    );
    expect(within(items[3]!).getByTestId("automated-input-content")).toBeVisible();
  });

  it("does not infer a display body from a routing line", () => {
    const routed =
      "[message agent:default session:5c1d node:did:key:z6Mk · at:2026-11-01T13:53:39Z · cause:9a7e]\n\nthe build is green";
    const { app } = screenApp({
      session: heldSession({
        timelineItems: [
          {
            kind: "automatedInput",
            origin: {
              kind: "sessionMessage",
              senderNodeDid: "did:key:elsewhere",
              senderSessionId: null,
              senderRequestId: null,
            },
            content: routed,
            ...durable("routed", 1),
          },
        ] as DesktopSessionSnapshot["timelineItems"],
      }),
    });
    renderScreen(app);
    const item = screen.getByTestId("automated-input");
    expect(item).toHaveTextContent("From another node");
    expect(within(item).queryByRole("link")).toBeNull();
    expect(within(item).getByTestId("automated-input-body").textContent?.trim()).toBe(
      "Message contents unavailable",
    );
  });

  it("folds background results that arrive together into one line", async () => {
    const user = userEvent.setup();
    const completion = (id: string, status: string) =>
      `<tool-completion tool_call_id="${id}" tool_name="bash" status="${status}">\n  <result>ok</result>\n</tool-completion>`;
    const { app } = screenApp({
      session: heldSession({
        timelineItems: [
          {
            kind: "toolGroup",
            itemKey: "tools",
            messageSequence: 1,
            tools: [
              {
                itemKey: "tool-test",
                toolName: "bash",
                toolCallId: "call-test",
                toolCallDocId: "doc-call-test",
                statusKind: "success",
                awaitMode: "background",
                reconstruction: { state: "ready" },
                presentation: {
                  kind: "command",
                  command: "cargo test -p gents",
                  exitCode: 0,
                  timedOut: false,
                  failed: false,
                  durationMs: 1,
                  cwd: null,
                  executionMode: "read_only",
                  networkMode: "disabled",
                  stdout: "",
                  stderr: "",
                  fallbackOutput: null,
                },
              },
              {
                itemKey: "tool-worker",
                toolName: "agent",
                toolCallId: "call-worker",
                toolCallDocId: "doc-call-worker",
                statusKind: "success",
                awaitMode: "background",
                reconstruction: { state: "ready" },
                presentation: {
                  kind: "agent",
                  action: "start",
                  name: "engineer",
                  sessionId: "session-worker",
                  description: null,
                  output: null,
                },
              },
            ],
          },
          {
            kind: "automatedInput",
            origin: {
              kind: "backgroundCompletion",
              toolCallId: "call-test",
              toolCallDocId: "doc-call-test",
              toolName: "bash",
              statusKind: "completed",
              reason: null,
              resultRange: null,
              notification: true,
            },
            content: completion("call-test", "completed"),
            ...durable("first", 2),
          },
          {
            kind: "automatedInput",
            origin: {
              kind: "backgroundCompletion",
              toolCallId: "call-worker",
              toolCallDocId: "doc-call-worker",
              toolName: "agent",
              statusKind: "completed",
              reason: null,
              resultRange: null,
              notification: true,
            },
            content: completion("call-worker", "completed"),
            ...durable("worker", 3),
          },
          {
            kind: "automatedInput",
            origin: {
              kind: "backgroundCompletion",
              toolCallId: "call-elsewhere",
              toolCallDocId: "doc-call-elsewhere",
              toolName: "bash",
              statusKind: "failed",
              reason: null,
              resultRange: null,
              notification: true,
            },
            content: completion("call-elsewhere", "failed"),
            ...durable("second", 4),
          },
        ] as DesktopSessionSnapshot["timelineItems"],
      }),
    });
    renderScreen(app);
    const run = screen.getByTestId("background-results");
    const fold = within(run).getByRole("button", { name: "3 background results" });
    expect(fold).toHaveAttribute("aria-expanded", "false");
    expect(within(run).queryAllByTestId("automated-input")).toHaveLength(0);
    await user.click(fold);
    const items = within(run).getAllByTestId("automated-input");
    expect(items.map((item) => item.getAttribute("aria-label"))).toEqual([
      "cargo test -p gents finished",
      "engineer finished",
      "bash failed",
    ]);
    expect(items[0]!.querySelector(".lucide-terminal")).not.toBeNull();
    expect(items[2]!.querySelector(".lucide-clock")).not.toBeNull();
    const worker = within(items[1]!).getByRole("link", { name: "engineer" });
    expect(worker).toHaveAttribute("href", expect.stringContaining("session-worker"));
    const stay = (event: Event) => event.preventDefault();
    document.addEventListener("click", stay);
    await user.click(worker);
    document.removeEventListener("click", stay);
    expect(
      within(items[1]!).getByRole("button", {
        name: "Show model input: engineer finished",
      }),
    ).toHaveAttribute("aria-expanded", "false");
    await user.click(within(items[2]!).getByText("failed"));
    expect(
      within(items[2]!).getByRole("button", { name: "Hide model input: bash failed" }),
    ).toHaveAttribute("aria-expanded", "true");
    expect(within(items[2]!).getByTestId("automated-input-content").textContent).toBe(
      completion("call-elsewhere", "failed"),
    );
  });

  it("reads the wake prompt with the result it follows, and alone as a request to review", async () => {
    const user = userEvent.setup();
    const wake =
      "Review the new background completion results and continue the task if needed.";
    const completion = `<tool-completion tool_call_id="call-x" tool_name="bash" status="completed">\n  <result>ok</result>\n</tool-completion>`;
    const background = (key: string, sequence: number, content: string) => ({
      kind: "automatedInput",
      origin: {
        kind: "backgroundCompletion",
        toolCallId: null,
        reason: null,
        resultRange: null,
        notification: content !== wake,
        toolName: "bash",
        statusKind: "completed",
      },
      content,
      ...durable(key, sequence),
    });
    const { app } = screenApp({
      session: heldSession({
        timelineItems: [
          background("result", 1, completion),
          background("wake", 2, wake),
          {
            kind: "assistantMessage",
            content: "ok",
            reasoning: null,
            ...durable("a", 3),
          },
          background("alone", 4, wake),
        ] as DesktopSessionSnapshot["timelineItems"],
      }),
    });
    renderScreen(app);
    expect(screen.queryByTestId("background-results")).toBeNull();
    const [result, alone] = screen.getAllByTestId("automated-input");
    expect(screen.getAllByTestId("automated-input")).toHaveLength(2);
    expect(result).toHaveAccessibleName("bash finished");
    await user.click(
      within(result!).getByRole("button", { name: "Show model input: bash finished" }),
    );
    expect(within(result!).getByTestId("automated-input-content").textContent).toBe(
      `${completion}\n\n${wake}`,
    );
    expect(alone).toHaveAccessibleName("Asked to review background results");
    expect(alone!.querySelector(".lucide-clock")).not.toBeNull();
    await user.click(
      within(alone!).getByRole("button", {
        name: "Show model input: Asked to review background results",
      }),
    );
    expect(within(alone!).getByTestId("automated-input-content").textContent).toBe(
      wake,
    );
  });

  it("draws the sender's session from its native origin", () => {
    const shortNode =
      NODE.length > 20 ? `${NODE.slice(0, 16)}..${NODE.slice(-4)}` : NODE;
    const message = (itemKey: string, sequence: number, session: string) => ({
      kind: "automatedInput",
      origin: {
        kind: "sessionMessage",
        senderNodeDid: NODE,
        senderSessionId: session,
        senderRequestId: `cause-${itemKey}`,
      },
      content: `[message agent:default session:${session} node:${shortNode} · at:2026-11-01T13:53:39Z · cause:cause-${itemKey}]\n\nthe build is green`,
      ...durable(itemKey, sequence),
    });
    const { app } = screenApp({
      nodeOverrides: {
        sessions: [
          {
            sessionId: "session-reviewer",
            nodeDid: NODE,
            title: "Review the parser change",
            agentDid: "default",
            tags: [],
          },
        ],
      },
      session: heldSession({
        timelineItems: [
          message("known", 1, "session-reviewer"),
          {
            kind: "assistantMessage",
            content: "ok",
            reasoning: null,
            ...durable("a", 2),
          },
          message("unknown", 3, "session-unlisted"),
        ] as DesktopSessionSnapshot["timelineItems"],
      }),
    });
    renderScreen(app);
    const [known, unknown] = screen.getAllByTestId("automated-input");
    expect(known).toHaveAccessibleName("From Review the parser change");
    expect(
      within(known!).getByRole("link", { name: "Review the parser change" }),
    ).toHaveAttribute("href", expect.stringContaining("session-reviewer"));
    expect(known!.querySelector(".lucide-bot")).toBeNull();
    expect(unknown).toHaveAccessibleName("From another session");
    expect(
      within(unknown!).getByRole("link", { name: "another session" }),
    ).toHaveAttribute("href", expect.stringContaining("session-unlisted"));
    expect(unknown!.querySelector(".lucide-bot")).not.toBeNull();
  });

  it("says why an input is unavailable instead of expanding to nothing", async () => {
    const { app } = screenApp({
      session: heldSession({
        timelineItems: [
          {
            kind: "automatedInput",
            itemKey: "authored:doc-trigger:prompt",
            requestId: "doc-trigger",
            sequence: 1,
            origin: {
              kind: "trigger",
              displayBody: null,
              triggerId: "nightly",
              triggerKind: "event",
            },
            content: null,
            timestamp: null,
            reconstruction: { state: "denied", deniedDependencyDocId: "segment" },
          },
        ] as DesktopSessionSnapshot["timelineItems"],
      }),
    });
    renderScreen(app);
    expect(screen.getByTestId("automated-input-unavailable")).toHaveTextContent(
      "This input is not shared with this device.",
    );
    expect(screen.queryByRole("button", { name: /model input/ })).toBeNull();
  });

  it("says why a person's message is unavailable instead of drawing it empty", () => {
    const unavailable = (state: "loading" | "denied" | "invalid", n: number) => ({
      kind: "userMessage",
      itemKey: `authored:doc-${n}:prompt`,
      requestId: `doc-${n}`,
      ownsTurn: true,
      sequence: n,
      content: null,
      timestamp: null,
      reconstruction: { state },
    });
    const { app } = screenApp({
      session: heldSession({
        timelineItems: [
          unavailable("loading", 1),
          unavailable("denied", 2),
          unavailable("invalid", 3),
        ] as DesktopSessionSnapshot["timelineItems"],
      }),
    });
    /* an input still loading is held back up to SETTLE_MS before it says so */
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    try {
      renderScreen(app);
      act(() => vi.advanceTimersByTime(SETTLE_MS));
    } finally {
      vi.useRealTimers();
    }
    expect(
      screen
        .getAllByTestId("user-input-unavailable")
        .map((reason) => reason.textContent),
    ).toEqual([
      "Still syncing this input.",
      "This input is not shared with this device.",
      "This input could not be read.",
    ]);
  });

  it("draws a message of only captured context or only attachments without an empty bubble", () => {
    const { app } = screenApp({
      session: heldSession({
        timelineItems: [
          {
            kind: "userMessage",
            itemKey: "authored:doc-context:prompt",
            requestId: "doc-context",
            ownsTurn: true,
            sequence: 1,
            content: null,
            timestamp: null,
            capturedContext: [
              {
                kind: "selection",
                source: "editor",
                capturedAt: "2026-10-30T00:00:00Z",
                uri: "file:///work/src/main.rs",
                terminalName: null,
                workspaceUri: null,
                version: null,
                unsaved: false,
                range: {
                  start: { line: 11, character: 0 },
                  end: { line: 19, character: 4 },
                },
                content: "fn main() {}",
              },
            ],
            reconstruction: { state: "ready" },
          },
          {
            kind: "userMessage",
            itemKey: "authored:doc-file:prompt",
            requestId: "doc-file",
            ownsTurn: true,
            sequence: 2,
            content: null,
            timestamp: null,
            attachments: [
              { name: "notes.txt", mediaType: "text/plain", digest: "hash", size: 2 },
            ],
            reconstruction: { state: "ready" },
          },
        ] as DesktopSessionSnapshot["timelineItems"],
      }),
    });
    renderScreen(app);
    const bubbles = document.querySelectorAll('[data-slot="user-message"]');
    expect(bubbles).toHaveLength(1);
    expect(
      within(bubbles[0] as HTMLElement).getByTestId("sent-context"),
    ).toHaveTextContent("main.rs:12–20");
    expect(screen.getByText("notes.txt")).toBeVisible();
  });
});

describe("SessionScreen goal label", () => {
  const goal = (status: string, wrapupCompleted: boolean) =>
    observedGoal(
      goalControl(status, {
        objective: "Unfinished work",
        wrapupRequested: true,
        wrapupCompleted,
        tokensUsed: "1000",
        tokenBudget: "1000",
        activeTimeSeconds: "12",
        continuationSequence: "1",
      }),
    );

  it("does not report a wrapped-up budget-limited goal as met", () => {
    const { app } = screenApp({
      session: heldSession({ goal: goal("budget_limited", true) } as never),
    });
    renderScreen(app);
    expect(screen.queryByText("Goal met")).not.toBeInTheDocument();
    expect(screen.getByText("Goal · budget reached")).toBeInTheDocument();
  });

  it("reports a complete goal as met", () => {
    const { app } = screenApp({
      session: heldSession({ goal: goal("complete", true) } as never),
    });
    renderScreen(app);
    expect(screen.getByText("Goal met")).toBeInTheDocument();
  });
});

describe("renaming a session", () => {
  it("asks the node holding it while a read does not list that node", async () => {
    const renameSession = vi.fn().mockResolvedValue(undefined);
    const app = testApp({
      api: {
        renameSession,
        fetchSessionSnapshot: vi.fn().mockResolvedValue(null),
        fetchDesktopSnapshot: vi
          .fn()
          .mockResolvedValue({ bootstrap: {}, client: null }),
      },
      deployments: [],
      session: heldSession(),
    });
    await app.actions.renameSession("session", "Renamed");
    expect(renameSession).toHaveBeenCalledWith({
      nodeDid: NODE,
      sessionId: "session",
      title: "Renamed",
    });
  });

  it("fails, and says so, when no node holds the session", async () => {
    const renameSession = vi.fn();
    const reportFailure = vi.fn();
    const app = testApp({ api: { renameSession }, deployments: [], reportFailure });
    await expect(app.actions.renameSession("session", "Renamed")).rejects.toBeDefined();
    expect(renameSession).not.toHaveBeenCalled();
    expect(reportFailure).toHaveBeenCalledOnce();
  });

  it("renames through its action, then reads the session again", async () => {
    const renameSession = vi.fn().mockResolvedValue(undefined);
    const fetchSessionSnapshot = vi.fn().mockResolvedValue(null);
    const { app } = screenApp({
      session: heldSession(),
      api: {
        renameSession,
        fetchSessionSnapshot,
        fetchDesktopSnapshot: vi
          .fn()
          .mockResolvedValue({ bootstrap: {}, client: null }),
      },
    });
    renderScreen(app);
    const user = userEvent.setup();
    await user.click(screen.getAllByRole("button", { name: "Rename Session" })[0]!);
    const input = screen.getByRole("textbox", { name: "Rename Session" });
    await user.clear(input);
    await user.type(input, "Renamed session{Enter}");
    await vi.waitFor(() =>
      expect(renameSession).toHaveBeenCalledWith({
        nodeDid: NODE,
        sessionId: "session",
        title: "Renamed session",
      }),
    );
    await vi.waitFor(() =>
      expect(fetchSessionSnapshot).toHaveBeenCalledWith(
        "session",
        NODE,
        null,
        expect.objectContaining({ limit: expect.any(Number) }),
      ),
    );
  });
});

beforeEach(() => vi.stubGlobal("localStorage", goalDeliveryStorage()));
afterEach(() => vi.unstubAllGlobals());

it("does not clear the replacement history draft when an earlier client's reply arrives", async () => {
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const sendChatMessage = vi.fn(async (request) => {
    await pending;
    return acceptedChat(request);
  });
  const { app } = screenApp({ session: heldSession(), sendChatMessage });
  renderScreen(app);
  typeInComposer(screen.getByLabelText("Message"), "same text in another history");
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  expect(sendChatMessage).toHaveBeenCalledTimes(1);
  expect(composerText(screen.getByLabelText("Message"))).toBe("");
  act(() =>
    app.stores.client.setState((state) => ({
      snapshot: {
        ...state.snapshot!,
        client: { ...state.snapshot!.client!, clientDid: "replacement-client" },
      },
    })),
  );
  typeInComposer(screen.getByLabelText("Message"), "same text in another history");
  await act(async () => {
    finish();
    await pending;
  });
  await waitFor(() => expect(app.stores.chat.getState().chatDrafts).toEqual([]));
  expect(composerText(screen.getByLabelText("Message"))).toBe(
    "same text in another history",
  );
  // Confirmed under its original client: the runtime holds it, so the
  // payload is released (Lean `ClientOptimisticSend`).
  expect(app.stores.chat.getState().chatDrafts).toEqual([]);
});

it("moves a sent message out of the composer, so Enter after a slow send's deadline sends nothing new", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  try {
    let finish!: () => void;
    const sendChatMessage = vi.fn(
      (request) =>
        new Promise((resolve) => {
          finish = () => resolve(acceptedChat(request));
        }),
    );
    const { app } = screenApp({ session: heldSession(), sendChatMessage });
    renderScreen(app);
    const field = screen.getByLabelText("Message");
    await typeText(field, "Only once{Enter}");
    expect(sendChatMessage).toHaveBeenCalledTimes(1);
    expect(composerText(field)).toBe("");
    const sent = screen
      .getByText("Only once")
      .closest<HTMLElement>("[data-timeline-key]")!;
    expect(within(sent).getByRole("status")).toHaveTextContent("Sending…");
    await act(() => vi.advanceTimersByTimeAsync(CHAT_SEND_DEADLINE_MS));
    await screen.findByText("The message wasn't sent");
    within(screen.getByRole("status", { name: "Saved message" })).getByRole("button", {
      name: "Retry message",
    });
    await screen.findByText(/No reply arrived within/);
    await typeText(field, "{Enter}");
    expect(sendChatMessage).toHaveBeenCalledTimes(1);
    await act(async () => finish());
    await waitFor(() =>
      expect(screen.queryByRole("status", { name: "Saved message" })).toBeNull(),
    );
    expect(screen.queryByText(/No reply arrived within/)).toBeNull();
    expect(sendChatMessage).toHaveBeenCalledTimes(1);
  } finally {
    vi.useRealTimers();
  }
});

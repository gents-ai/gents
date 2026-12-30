import { StrictMode } from "react";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { MemoryNavProvider } from "@gents/shell";
import type {
  ChatSendRequest,
  DesktopSessionSnapshot,
} from "@source-inc/gents-desktop-client";

import type { DesktopApp } from "@/hooks/desktopApp";
import { writeAttachments } from "@/hooks/draftStore";
import { writeSession } from "@/hooks/sessionStore";
import { SessionScreen } from "@/ui/screens/SessionScreen";
import { node, testApp, withApp } from "./app-fixture";
import { acceptedChat } from "./chat-delivery-fixture";
import { composerText, typeInComposer, typeText } from "./composer-field";
import { deferred } from "./deferred";
import { memorySendAttachments } from "./send-attachments-fixture";
import { deployment } from "./config-panel-wiring/fixtures";

vi.mock("@/ui/screens/BehaviorPicker", () => ({ AgentPicker: () => null }));
vi.mock("@/ui/lib/router", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/ui/lib/router")>()),
  navigate: vi.fn(),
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

const NODE = deployment.nodeDid;

const snapshot = (over: Partial<DesktopSessionSnapshot> = {}) =>
  ({
    sessionId: "session",
    nodeDid: NODE,
    agentDid: "default",
    title: "Session",
    turnState: "completed",
    timelineItems: [],
    timelinePage: { hasOlder: false },
    latestRequestId: "request",
    latestRequestOutcome: null,
    goal: null,
    context: null,
    queuedTurns: [],
    foldedInputs: [],
    ...over,
  }) as unknown as DesktopSessionSnapshot;

/** Every send waits for `land` or `fail`, the oldest first. */
function open(sessionId: string | null, sendAttachments = memorySendAttachments()) {
  const held: { request: ChatSendRequest; land(): void; fail(): void }[] = [];
  const sent: ChatSendRequest[] = [];
  const app = testApp({
    sendAttachments,
    api: {
      sendChatMessage: (request: ChatSendRequest) => {
        sent.push(request);
        return new Promise((resolve, reject) => {
          held.push({
            request,
            land: () => resolve(acceptedChat(request)),
            fail: () => reject(new Error("no route to the node")),
          });
        });
      },
      sessionProvenance: vi.fn().mockResolvedValue(null),
      fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
    },
    deployments: [node()],
    session: sessionId ? snapshot({ sessionId }) : null,
    selection: { nodeDid: NODE, sessionId },
  });
  /* as the app does, which runs every effect twice in development */
  const show = () =>
    render(
      <StrictMode>
        <MemoryNavProvider initial={{ name: "session", sessionId }}>
          <SessionScreen />
        </MemoryNavProvider>
      </StrictMode>,
      { wrapper: withApp(app) },
    );
  return { app, held, sent, show, ...show() };
}

/** The first message is accepted, and its turn shows up in its session. */
async function landed(
  app: DesktopApp,
  held: ReturnType<typeof open>["held"],
  turnState: DesktopSessionSnapshot["turnState"] = "running",
) {
  const { request, land } = held.shift()!;
  await act(async () => land());
  await act(async () =>
    writeSession(
      app.stores.session,
      snapshot({
        sessionId: request.sessionId!,
        latestRequestId: request.requestId,
        turnState,
      }),
    ),
  );
}

const box = () => screen.getByLabelText("Message");
const enter = (text: string) => typeText(box(), `${text}{Enter}`);
const waiting = () => screen.queryAllByTestId("queued-input").map((r) => r.textContent);
const pickedUp = () => screen.queryByText("Picked up");
const contents = (sent: ChatSendRequest[]) => sent.map((request) => request.content);

describe("Enter while a message is on its way", () => {
  it("lines the next messages up and sends them in order, one at a time", async () => {
    const { app, held, sent } = open("session");
    await enter("first");
    expect(box()).toHaveAttribute("contenteditable", "true");
    await enter("second");
    await enter("third");
    expect(composerText(box())).toBe("");
    expect(waiting()).toEqual(["second", "third"]);
    typeInComposer(box(), "a fourth, not sent yet");
    expect(contents(sent)).toEqual(["first"]);

    await landed(app, held);
    expect(contents(sent)).toEqual(["first", "second"]);
    /* the agent has not taken it up: it is only on its way now */
    expect(pickedUp()).toBeNull();
    await landed(app, held);
    expect(contents(sent)).toEqual(["first", "second", "third"]);
    expect(composerText(box())).toBe("a fourth, not sent yet");
  });

  it("follows up the way that was asked for", async () => {
    const { app, held, sent } = open("session");
    await enter("first");
    await enter("steers, as the setting says");
    typeInComposer(box(), "queues");
    await act(
      async () => void fireEvent.keyDown(box(), { key: "Enter", metaKey: true }),
    );
    await landed(app, held);
    await landed(app, held);
    expect(sent.map((request) => request.delivery ?? null)).toEqual([
      null,
      "steer",
      "queue",
    ]);
  });

  it("gives the messages back when the first one fails", async () => {
    const { held, sent } = open("session");
    await enter("first");
    await enter("second");
    typeInComposer(box(), "third, half");
    await act(async () => held.shift()!.fail());
    expect(contents(sent)).toEqual(["first"]);
    expect(waiting()).toEqual([]);
    expect(pickedUp()).toBeNull();
    expect(composerText(box())).toBe("second\n\nthird, half");
  });

  it("sends nothing from a session that was left, and gives the message back there", async () => {
    const { app, held, sent } = open("session");
    await enter("first");
    await enter("second");
    const other = snapshot({ sessionId: "other" });
    act(() => {
      app.actions.selectSession("other");
      writeSession(app.stores.session, other);
    });
    expect(composerText(box())).toBe("");
    await act(async () => held.shift()!.land());
    expect(contents(sent)).toEqual(["first"]);
    act(() => {
      app.actions.selectSession("session");
      writeSession(app.stores.session, snapshot());
    });
    expect(composerText(box())).toBe("second");
    expect(contents(sent)).toEqual(["first"]);
  });

  it("sends nothing while another page is open, even when the first one failed there", async () => {
    const { held, sent, unmount, show } = open("session");
    await enter("first");
    await enter("second");
    await act(async () => unmount());
    await act(async () => held.shift()!.fail());
    await act(async () => void show());
    expect(composerText(box())).toBe("second");
    expect(waiting()).toEqual([]);
    expect(contents(sent)).toEqual(["first"]);
  });

  it("does not also give back a message whose files are being stored", async () => {
    const stored = deferred();
    const store = memorySendAttachments();
    const { app, held, sent } = open("session", {
      ...store,
      put: async (...entry) => {
        await stored.promise;
        await store.put(...entry);
      },
    });
    const key = app.project().draftKey;
    await enter("first");
    const content = { name: "notes.txt", mediaType: "text/plain", data: "aGVsbG8=" };
    act(() =>
      writeAttachments(app.drafts, key, () => [
        { id: "file", name: content.name, content },
      ]),
    );
    await enter("second");
    await landed(app, held);
    act(() => app.actions.selectSession("other"));
    expect(app.drafts.getState().drafts[key]).toBeUndefined();
    await act(async () => stored.resolve());
    await waitFor(() => expect(contents(sent)).toEqual(["first", "second"]));
    expect(sent[1]?.sessionId).toBe("session");
    expect(app.drafts.getState().drafts[key]).toBeUndefined();
    expect(app.drafts.getState().attachments[key] ?? []).toEqual([]);
  });

  it("starts a session with a message sent while another session's was on its way", async () => {
    const { app, held, sent } = open("session");
    await enter("first");
    act(() => app.actions.startNewSession());
    await enter("something new");
    expect(waiting()).toEqual(["something new"]);
    await act(async () => held.shift()!.land());
    expect(contents(sent)).toEqual(["first", "something new"]);
    expect(sent[1]?.sessionId).not.toBe("session");
  });

  it("takes the files along", async () => {
    const { app, held, sent } = open("session");
    await enter("first");
    const content = { name: "notes.txt", mediaType: "text/plain", data: "aGVsbG8=" };
    act(() =>
      writeAttachments(app.drafts, app.project().draftKey, () => [
        { id: "file", name: content.name, content },
      ]),
    );
    await enter("second");
    expect(app.drafts.getState().attachments[app.project().draftKey]).toEqual([]);
    await landed(app, held);
    await waitFor(() => expect(sent[1]?.attachments).toEqual([content]));
  });

  it("gives a message back on New session too, when the first one fails", async () => {
    const { held } = open(null);
    await enter("first");
    await enter("second");
    await act(async () => held.shift()!.fail());
    expect(waiting()).toEqual([]);
    expect(pickedUp()).toBeNull();
    expect(composerText(box())).toBe("second");
  });

  it("goes along to the session that a first message creates", async () => {
    const { app, held, sent } = open(null);
    await enter("first");
    await enter("second");
    expect(waiting()).toEqual(["second"]);
    typeInComposer(box(), "third, half");
    await landed(app, held);
    expect(contents(sent)).toEqual(["first", "second"]);
    expect(sent[1]?.sessionId).toBe(sent[0]?.sessionId);
    expect(composerText(box())).toBe("third, half");
    expect(box()).toHaveFocus();
    expect(Object.keys(app.drafts.getState().drafts)).toEqual([app.project().draftKey]);
  });

  it("finishes reading a file whose draft moved to the new session", async () => {
    const { app, held } = open(null);
    await enter("first");
    const bytes = deferred<ArrayBuffer>();
    const file = new File(["x"], "notes.txt", { type: "text/plain" });
    Object.defineProperty(file, "arrayBuffer", { value: () => bytes.promise });
    fireEvent.change(screen.getByLabelText("Choose attachments"), {
      target: { files: [file] },
    });
    await landed(app, held);
    await act(async () => bytes.resolve(new TextEncoder().encode("hello").buffer));
    expect(
      app.drafts.getState().attachments[app.project().draftKey]?.[0]?.content,
    ).toEqual({ name: "notes.txt", mediaType: "text/plain", data: "aGVsbG8=" });
  });
});

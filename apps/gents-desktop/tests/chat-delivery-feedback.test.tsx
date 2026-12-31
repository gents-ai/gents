import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type {
  ChatSendRequest,
  RequestAttachment,
} from "@source-inc/gents-desktop-client";
import { ChatDeliveryFeedback } from "@/ui/screens/session/ChatDeliveryFeedback";
import { attachmentMetadata } from "@/hooks/attachmentMetadata";
import {
  chatDraftKey,
  chatDraftOf,
  saveChatDraft,
  type ChatDraft,
} from "@/hooks/chatDrafts";
type ChatDraftFailure = NonNullable<ChatDraft["failure"]>;
import { acceptedChat } from "./chat-delivery-fixture";
import { goalDeliveryStorage } from "./goal-delivery-storage";
import { loadChatDrafts } from "@/hooks/chatDrafts";
import { navigate } from "@/ui/lib/router";
import { CHAT_SEND_DEADLINE_MS } from "@/hooks/chatDelivery";
import { SLOW_SEND_NOTICE_MS } from "@/hooks/chatDeliveryQuiet";
import { node, testApp, withApp } from "./app-fixture";
import { writeSession } from "@/hooks/sessionStore";
import { sessionDraftKey } from "@/hooks/shellView";
import { deferred } from "./deferred";
import { memorySendAttachments } from "./send-attachments-fixture";
import type { DesktopSessionSnapshot } from "@source-inc/gents-desktop-client";
import type { SubmissionWithdrawal } from "@source-inc/gents-desktop-client";
import { toast } from "sonner";
import type { DesktopClientSnapshot } from "@source-inc/gents-desktop-client";
import type { DesktopApp } from "@/hooks/desktopApp";
import { publishSnapshot } from "./app-fixture";

vi.mock("sonner", () => ({ toast: { info: vi.fn() } }));
vi.mock("@/ui/lib/router", async (original) => ({
  ...(await original<typeof import("@/ui/lib/router")>()),
  navigate: vi.fn(),
}));
beforeEach(() => {
  vi.mocked(navigate).mockClear();
  vi.mocked(toast.info).mockClear();
  vi.stubGlobal("localStorage", goalDeliveryStorage());
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const lost = { message: "The runtime connection was lost", error: null };
async function fixture(
  sending = false,
  sentFrom: string | null = null,
  attachments: RequestAttachment[] = [],
  failure: ChatDraftFailure = lost,
) {
  const nodeDid = node().nodeDid;
  const request: ChatSendRequest = {
    clientDid: "client",
    nodeDid,
    requestId: "original-request",
    sessionId: sentFrom ?? "original-session",
    agentDid: "default",
    content: "Original message",
    cwd: "/original",
    ...(attachments.length ? { attachments } : {}),
  };
  const control = vi.fn(async (request: ChatSendRequest) => acceptedChat(request));
  const withdraw = vi.fn(async (): Promise<SubmissionWithdrawal> => "withdrawn");
  const kept = memorySendAttachments();
  const app = testApp({
    sendAttachments: kept,
    api: {
      sendChatMessage: control,
      withdrawSubmission: withdraw,
      fetchSessionSnapshot: vi.fn().mockResolvedValue(null),
    },
    deployments: [node()],
    selection: { nodeDid, sessionId: sentFrom },
  });
  app.stores.client.setState((state) => ({
    snapshot: {
      ...state.snapshot!,
      client: { ...state.snapshot!.client!, clientDid: "client" },
    },
  }));
  app.drafts.setState({ drafts: { newer: "Keep this newer draft" } });
  const draft = chatDraftOf(
    request,
    sentFrom,
    false,
    await Promise.all(attachments.map(attachmentMetadata)),
  );
  saveChatDraft(
    app.stores.chat,
    sending
      ? { ...draft, pendingUntil: Date.now() + CHAT_SEND_DEADLINE_MS }
      : { ...draft, failure },
  );
  if (attachments.length)
    await kept.put(
      chatDraftKey(draft),
      attachments.map((attachment) => attachment.data),
    );
  const view = render(<ChatDeliveryFeedback />, { wrapper: withApp(app) });
  return { app, request, control, withdraw, view };
}

const notes: RequestAttachment = {
  name: "notes.txt",
  mediaType: "text/plain",
  data: btoa("notes"),
};
const refusal =
  "Studio runs an older version of Gents that cannot take files from this app. Update Gents there, then retry.";
const studio = (app: DesktopApp, runtimeConnection: string) => {
  const snapshot = app.stores.client.getState().snapshot!;
  act(() =>
    publishSnapshot(app, {
      ...snapshot,
      client: {
        ...snapshot.client!,
        deployments: [{ ...node(), label: "Studio", runtimeConnection }],
      },
    } as unknown as DesktopClientSnapshot),
  );
};

it("draws nothing for a message in flight until the send is slow", async () => {
  vi.useFakeTimers();
  const f = await fixture(true);
  expect(f.view.container.textContent).toBe("");
  act(() => void vi.advanceTimersByTime(SLOW_SEND_NOTICE_MS - 1));
  expect(f.view.container.textContent).toBe("");
});

it("shows a slow send with its saved text and no actions", async () => {
  vi.useFakeTimers();
  await fixture(true);
  act(() => void vi.advanceTimersByTime(SLOW_SEND_NOTICE_MS));
  const shown = screen.getByRole("status", { name: "Saved message" });
  expect(shown.textContent).toContain("Sending the message…");
  expect(shown.textContent).toContain("Original message");
  expect(screen.queryByRole("button", { name: "Retry message" })).toBeNull();
  expect(screen.queryByRole("button", { name: "Discard message" })).toBeNull();
});

it("shows a failed message at once, with Retry and Discard", async () => {
  await fixture();
  const shown = screen.getByRole("status", { name: "Saved message" });
  expect(shown.textContent).toContain("The message wasn't sent");
  expect(shown.textContent).toContain("Original message");
  screen.getByRole("button", { name: "Retry message" });
  screen.getByRole("button", { name: "Discard message" });
});

it("shows a failed message with its cause, and Retry resends the original while preserving newer text", async () => {
  const f = await fixture();
  await screen.findByText("The message wasn't sent");
  screen.getByText(/The runtime connection was lost/);
  const retry = screen.getByRole("button", { name: "Retry message" });
  retry.focus();
  expect(retry).toHaveFocus();
  fireEvent.click(retry);
  await waitFor(() =>
    expect(screen.queryByRole("status", { name: "Saved message" })).toBeNull(),
  );
  expect(f.control).toHaveBeenCalledTimes(1);
  expect(f.control).toHaveBeenCalledWith(f.request);
  expect(loadChatDrafts().chatDrafts).toEqual([]);
  expect(f.app.drafts.getState().drafts.newer).toBe("Keep this newer draft");
});

it("keeps a message sent again in view, though its send isn't slow yet", async () => {
  const f = await fixture();
  f.control.mockReturnValue(new Promise(() => {}));
  fireEvent.click(await screen.findByRole("button", { name: "Retry message" }));
  await waitFor(() => expect(f.control).toHaveBeenCalledTimes(1));
  expect(loadChatDrafts().chatDrafts[0]!.pendingUntil).toBeGreaterThan(Date.now());
  const shown = screen.getByRole("status", { name: "Saved message" });
  expect(shown.textContent).toContain("Sending the message…");
});

it("offers no Retry for a send this account isn't allowed to make", async () => {
  await fixture(false, null, [], {
    message:
      "Access was denied. Check this client's permissions with the runtime owner.",
    error: {
      code: "permissionDenied",
      message:
        "Access was denied. Check this client's permissions with the runtime owner.",
      retryable: false,
      endpoint: null,
    },
  });
  await screen.findByText("The message wasn't sent");
  screen.getByText(/This account can't post in this session/);
  expect(screen.queryByText(/Retry sends it again/)).toBeNull();
  expect(screen.queryByRole("button", { name: "Retry message" })).toBeNull();
  screen.getByRole("button", { name: "Discard message" });
});

it("discards a failed message without sending it", async () => {
  const f = await fixture();
  fireEvent.click(await screen.findByRole("button", { name: "Discard message" }));
  await waitFor(() =>
    expect(screen.queryByRole("status", { name: "Saved message" })).toBeNull(),
  );
  expect(f.control).not.toHaveBeenCalled();
  expect(loadChatDrafts().chatDrafts).toEqual([]);
  expect(f.app.drafts.getState().drafts.newer).toBe("Keep this newer draft");
});

it("hands a discarded message's text back to an empty composer", async () => {
  const f = await fixture();
  const key = f.app.view.getState().draftKey;
  fireEvent.click(await screen.findByRole("button", { name: "Discard message" }));
  await waitFor(() =>
    expect(f.app.drafts.getState().drafts[key]).toBe("Original message"),
  );
});

it("leaves text typed since the send in the composer when the message is discarded", async () => {
  const f = await fixture();
  const key = f.app.view.getState().draftKey;
  act(() => f.app.drafts.setState({ drafts: { [key]: "Something new" } }));
  fireEvent.click(await screen.findByRole("button", { name: "Discard message" }));
  await waitFor(() =>
    expect(screen.queryByRole("status", { name: "Saved message" })).toBeNull(),
  );
  expect(f.app.drafts.getState().drafts[key]).toBe("Something new");
});

it("hands a discarded message and its attachments back to its own session while another is shown", async () => {
  const f = await fixture(false, "original-session", [notes]);
  const own = sessionDraftKey(f.request.nodeDid, "original-session");
  const discarding = deferred();
  const discard = f.app.actions.discardChatMessage;
  vi.spyOn(f.app.actions, "discardChatMessage").mockImplementation(
    async (requestId) => {
      await discarding.promise;
      return discard(requestId);
    },
  );
  fireEvent.click(await screen.findByRole("button", { name: "Discard message" }));
  act(() => f.app.stores.selection.setState({ sessionId: "another-session" }));
  const shown = f.app.view.getState().draftKey;
  expect(shown).not.toBe(own);
  await act(async () => discarding.resolve());
  await waitFor(() =>
    expect(f.app.drafts.getState().drafts[own]).toBe("Original message"),
  );
  expect(f.app.drafts.getState().attachments[own]).toEqual([
    expect.objectContaining({ name: "notes.txt", content: notes }),
  ]);
  expect(f.app.drafts.getState().drafts[shown]).toBeUndefined();
  expect(f.app.drafts.getState().attachments[shown]).toBeUndefined();
});

it("says why a saved file waits once its runtime returns, and takes it back", async () => {
  const f = await fixture(true, null, [notes]);
  const key = f.app.view.getState().draftKey;
  studio(f.app, "disconnected");
  const [draft] = loadChatDrafts().chatDrafts;
  act(() =>
    saveChatDraft(f.app.stores.chat, {
      ...draft,
      locallyRetained: true,
      pendingUntil: undefined,
    }),
  );
  screen.getByText("Sending the message…");
  expect(f.control).not.toHaveBeenCalled();

  f.control.mockRejectedValueOnce(new Error(refusal));
  studio(f.app, "connected");
  await screen.findByText("The message wasn't sent");
  screen.getByText(new RegExp(refusal));
  screen.getByRole("button", { name: "Retry message" });
  expect(f.control).toHaveBeenCalledTimes(1);
  expect(f.control).toHaveBeenCalledWith(f.request);

  const withdrawing = deferred();
  f.withdraw.mockImplementationOnce(async () => {
    await withdrawing.promise;
    return "withdrawn";
  });
  fireEvent.click(screen.getByRole("button", { name: "Discard message" }));
  await waitFor(() =>
    expect(f.withdraw).toHaveBeenCalledWith({
      clientDid: "client",
      nodeDid: f.request.nodeDid,
      sessionId: "original-session",
      submissionId: "original-request",
    }),
  );
  screen.getByText("The message wasn't sent");
  expect(screen.getByRole("button", { name: "Taking back…" })).toBeDisabled();
  expect(loadChatDrafts().chatDrafts).toHaveLength(1);
  await act(async () => withdrawing.resolve());
  await waitFor(() =>
    expect(screen.queryByRole("status", { name: "Saved message" })).toBeNull(),
  );
  expect(f.app.drafts.getState().drafts[key]).toBe("Original message");
  expect(f.app.drafts.getState().attachments[key]).toEqual([
    expect.objectContaining({ name: "notes.txt", content: notes }),
  ]);
  expect(toast.info).not.toHaveBeenCalled();
});

it("asks once per connection for a file the runtime still keeps waiting", async () => {
  const f = await fixture(true, null, [notes]);
  studio(f.app, "disconnected");
  const [draft] = loadChatDrafts().chatDrafts;
  act(() =>
    saveChatDraft(f.app.stores.chat, {
      ...draft,
      locallyRetained: true,
      pendingUntil: undefined,
    }),
  );
  f.control.mockImplementation(async (request) => ({
    ...acceptedChat(request),
    publication: "retained",
  }));
  studio(f.app, "connected");
  await waitFor(() => expect(f.control).toHaveBeenCalledTimes(1));
  await act(async () => {});
  studio(f.app, "connected");
  await act(async () => {});
  expect(f.control).toHaveBeenCalledTimes(1);
  screen.getByText("Sending the message…");
});

it("does not claim a message was never delivered when its runtime could not be asked", async () => {
  const f = await fixture();
  studio(f.app, "disconnected");
  f.withdraw.mockResolvedValueOnce("withdrawnUnasked");
  fireEvent.click(await screen.findByRole("button", { name: "Discard message" }));
  await waitFor(() =>
    expect(toast.info).toHaveBeenCalledWith(
      "Taken back. If it had already reached Studio, it will still show in its session there.",
    ),
  );
  expect(screen.queryByRole("status", { name: "Saved message" })).toBeNull();
});

it("keeps a message its runtime already has when the person takes it back", async () => {
  const f = await fixture();
  studio(f.app, "connected");
  const key = f.app.view.getState().draftKey;
  f.withdraw.mockResolvedValueOnce("delivered");
  fireEvent.click(await screen.findByRole("button", { name: "Discard message" }));
  await screen.findByText(
    "This message already reached Studio, so it was not taken back.",
  );
  expect(loadChatDrafts().chatDrafts).toHaveLength(1);
  expect(f.app.drafts.getState().drafts[key]).toBeUndefined();
});

it("keeps a failed retry saved with its new cause", async () => {
  const f = await fixture();
  f.control.mockRejectedValueOnce(new Error("The selected agent was removed"));
  fireEvent.click(await screen.findByRole("button", { name: "Retry message" }));
  await screen.findAllByText(/The selected agent was removed/);
  expect(loadChatDrafts().chatDrafts[0].failure?.message).toBe(
    "The selected agent was removed",
  );
  expect(screen.getByRole("button", { name: "Retry message" })).toBeEnabled();
});

it("retries without navigating once its view closes", async () => {
  const f = await fixture();
  let finish!: () => void;
  f.control.mockImplementationOnce(
    (request) =>
      new Promise((resolve) => {
        finish = () => resolve(acceptedChat(request));
      }),
  );
  fireEvent.click(await screen.findByRole("button", { name: "Retry message" }));
  await waitFor(() => expect(f.control).toHaveBeenCalledTimes(1));
  f.view.unmount();
  finish();
  await waitFor(() => expect(loadChatDrafts().chatDrafts).toEqual([]));
  expect(f.app.stores.selection.getState().sessionId).toBeNull();
  expect(navigate).not.toHaveBeenCalled();
});

it("stops showing a failed message as unsent once its session shows it", async () => {
  const f = await fixture();
  await screen.findByText("The message wasn't sent");
  act(() =>
    writeSession(f.app.stores.session, {
      sessionId: f.request.sessionId!,
      nodeDid: f.request.nodeDid,
      latestRequestId: f.request.requestId!,
      pendingTurn: null,
      queuedTurns: [],
      foldedInputs: [],
      timelineItems: [],
    } as unknown as DesktopSessionSnapshot),
  );
  await waitFor(() =>
    expect(screen.queryByRole("status", { name: "Saved message" })).toBeNull(),
  );
  expect(f.control).not.toHaveBeenCalled();
  expect(loadChatDrafts().chatDrafts).toEqual([]);
});

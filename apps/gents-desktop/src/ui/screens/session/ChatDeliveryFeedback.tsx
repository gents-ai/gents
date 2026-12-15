import type {
  ChatSendRequest,
  MailboxItemView,
} from "@source-inc/gents-desktop-client";
import { useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { useStore } from "zustand";
import { Button } from "@gents/ui/components/button";
import { errorWords } from "../../../lib/reasonText";
import { Notice } from "../../components/Notice";
import { useApp } from "@/app/AppContext";
import {
  writeAttachments,
  writeDraft,
  type DraftStore,
} from "../../../hooks/draftStore";
import { newSessionDraftKey, sessionDraftKey } from "../../../hooks/shellView";
import { restoredAttachment } from "../../../hooks/useAttachments";
import { workspace } from "@/app/workspace";
import { StorageFullRecovery } from "./StorageFullRecovery";
import { navigate } from "@/lib/router";
import {
  chatDraftRequest,
  chatDraftsFor,
  loadChatDrafts,
  type ChatDraft,
} from "../../../hooks/chatDrafts";
import {
  deliveryAffordances,
  resendRefused,
  drawnInTranscript,
  sendStatus,
  transcriptSends,
  type SendStatus,
  type TranscriptSend,
} from "../../../hooks/chatDeliveryView";
import { runtimeName } from "../../../hooks/chatDelivery";
import { useSendDeadlineClock } from "../../../hooks/sendDeadlineClock";
import {
  heldFor,
  sessionHoldsRequest,
  useSessionValue,
} from "../../../hooks/sessionStore";

function description(draft: ChatDraft) {
  if (draft.mailbox) return draft.mailbox.summary;
  try {
    const request = chatDraftRequest(draft);
    return [
      request.content,
      ...(request.attachments ?? []).map((attachment) => attachment.name),
    ]
      .filter(Boolean)
      .join("\n");
  } catch {
    return "The original input is unavailable.";
  }
}

function keepsFiles(draft: ChatDraft) {
  try {
    return Boolean(chatDraftRequest(draft).attachments?.length);
  } catch {
    return false;
  }
}

export function ChatDeliveryFeedback({
  mailboxItem,
}: {
  mailboxItem?: MailboxItemView;
}) {
  const { actions, stores } = useApp();
  const clientDid = useStore(
    stores.client,
    (state) => state.snapshot?.client?.clientDid ?? null,
  );
  const selectedNode = stores.selection.use.nodeDid();
  const selectedSession = stores.selection.use.sessionId();
  const nodeDid = mailboxItem?.targetNodeDid ?? selectedNode;
  const sessionId = mailboxItem ? mailboxItem.sessionId : selectedSession;
  const entries = stores.chat.use.chatDrafts();
  const readError = stores.chat.use.chatDraftError();
  const sending = stores.chat.use.sending();
  const now = useSendDeadlineClock(stores.chat);
  const draws = stores.chat.use.transcriptDraws();
  const storing = stores.chat.use.storingSend();
  const kept = chatDraftsFor(
    entries,
    clientDid,
    nodeDid,
    sessionId,
    mailboxItem?.itemId ?? null,
  );
  const connected = useStore(
    stores.client,
    (state) =>
      state.snapshot?.client?.deployments?.find((node) => node.nodeDid === nodeDid)
        ?.runtimeConnection === "connected",
  );
  const waiting = kept
    .filter((draft) => draft.locallyRetained && keepsFiles(draft))
    .map((draft) => draft.requestId)
    .join("\n");
  const itemId = mailboxItem?.itemId;
  // A runtime can refuse the files of a message this device kept for it. Only
  // sending it again says so, once each time the runtime connects.
  useEffect(() => {
    if (!connected || !waiting) return;
    for (const requestId of waiting.split("\n"))
      void (
        itemId
          ? actions.retryMailboxAnswer(itemId, requestId)
          : actions.retryChatMessage(requestId)
      ).catch(() => {});
  }, [actions, connected, waiting, itemId]);
  const held = useSessionValue(stores.session, (state) =>
    !mailboxItem && heldFor(state.session, sessionId, nodeDid)
      ? kept
          .filter((draft) => sessionHoldsRequest(state, draft.requestId))
          .map((draft) => draft.requestId)
          .join("\n")
      : "",
  );

  const shownElsewhere = (draft: ChatDraft, status: SendStatus) => {
    if (mailboxItem || draft.mailbox) return false;
    if (
      drawnInTranscript(draft, nodeDid, sessionId) &&
      (draft.requestId === storing ||
        (draws !== null &&
          draws.nodeDid === nodeDid &&
          draws.sessionId === sessionId &&
          draws.requestIds.includes(draft.requestId)))
    )
      return true;
    return (
      status === "pending" &&
      (draft.queued || held.split("\n").includes(draft.requestId))
    );
  };
  useEffect(() => {
    const reload = () => stores.chat.setState(loadChatDrafts());
    window.addEventListener("storage", reload);
    return () => window.removeEventListener("storage", reload);
  }, [stores.chat]);
  return (
    <>
      {readError && (
        <p role="alert" className="mt-2 text-xs text-destructive">
          {readError}
        </p>
      )}
      {/* every kept message is in view from the moment it is sent: pending
          while its send is in flight, failed with Retry and Discard, or a
          confirmed answer waiting for its question to close */}
      {kept.map((draft) => {
        const status = sendStatus(draft, now);
        if (shownElsewhere(draft, status)) return null;
        return (
          <SavedMessage
            key={draft.requestId}
            draft={draft}
            status={status}
            disabled={sending || status === "pending"}
          />
        );
      })}
    </>
  );
}

export function useTranscriptSends(
  nodeDid: string | null,
  sessionId: string | null,
): readonly TranscriptSend[] {
  const { stores } = useApp();
  const clientDid = useStore(
    stores.client,
    (state) => state.snapshot?.client?.clientDid ?? null,
  );
  const drafts = stores.chat.use.chatDrafts();
  const storing = stores.chat.use.storingSend();
  const now = useSendDeadlineClock(stores.chat);
  const observed = useSessionValue(stores.session, (state) =>
    heldFor(state.session, sessionId, nodeDid)
      ? drafts
          .filter(
            (draft) =>
              drawnInTranscript(draft, nodeDid, sessionId) &&
              sessionHoldsRequest(state, draft.requestId),
          )
          .map((draft) => draft.requestId)
          .join("\n")
      : "",
  );
  const sends = transcriptSends(
    drafts,
    clientDid,
    nodeDid,
    sessionId,
    now,
    (requestId) => observed.split("\n").includes(requestId),
    storing,
  );
  const kept = useRef<readonly TranscriptSend[]>(NO_SENDS);
  if (!sameSends(kept.current, sends)) kept.current = sends.length ? sends : NO_SENDS;
  return kept.current;
}

const NO_SENDS: readonly TranscriptSend[] = [];

const sameSends = (a: readonly TranscriptSend[], b: readonly TranscriptSend[]) =>
  a.length === b.length &&
  a.every(
    (send, index) =>
      send.row === b[index]!.row &&
      JSON.stringify(send.draft) === JSON.stringify(b[index]!.draft),
  );

export function TranscriptSendFailure({ draft }: { draft: ChatDraft }) {
  const sending = useApp().stores.chat.use.sending();
  const readable = useMemo(() => {
    try {
      chatDraftRequest(draft);
      return true;
    } catch {
      return false;
    }
  }, [draft]);
  return (
    <SavedMessage
      draft={draft}
      status="failed"
      disabled={sending}
      details={!readable}
    />
  );
}

function handBack(drafts: DraftStore, draft: ChatDraft, request: ChatSendRequest) {
  const key = draft.selectedSessionId
    ? sessionDraftKey(draft.nodeDid, draft.selectedSessionId)
    : newSessionDraftKey(draft.nodeDid, request.agentDid ?? null);
  const state = drafts.getState();
  if (state.drafts[key] || state.attachments[key]?.length) return;
  if (request.content) writeDraft(drafts, key, request.content);
  const attachments = request.attachments ?? [];
  if (attachments.length)
    writeAttachments(drafts, key, () => attachments.map(restoredAttachment));
}

function SavedMessage({
  draft,
  status,
  disabled,
  details = true,
}: {
  draft: ChatDraft;
  status: SendStatus;
  disabled: boolean;

  details?: boolean;
}) {
  const { actions, stores, drafts } = useApp();
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const [busy, setBusy] = useState<"retry" | "discard" | null>(null);
  const [error, setError] = useState("");
  const noun = draft.mailbox ? "answer" : "message";
  const shown = deliveryAffordances(
    status,
    draft.mailbox !== undefined,
    resendRefused(draft),
  );
  async function retry() {
    if (busy || disabled) return;
    const intent = actions.captureComposeIntent();
    setBusy("retry");
    setError("");
    try {
      const result = draft.mailbox
        ? await actions.retryMailboxAnswer(
            draft.mailbox.itemId,
            draft.requestId,
            () => mounted.current,
          )
        : await actions.retryChatMessage(draft.requestId, () => mounted.current);
      if (
        mounted.current &&
        actions.acceptsComposeIntent(intent) &&
        stores.selection.getState().sessionId === result.sessionId &&
        draft.selectedSessionId === null
      ) {
        workspace.adoptNewSessionDock(result.sessionId);
        navigate({ name: "session", sessionId: result.sessionId });
      }
    } catch (error) {
      if (mounted.current)
        setError(error instanceof Error ? error.message : String(error));
    } finally {
      if (mounted.current) setBusy(null);
    }
  }
  async function discard() {
    if (busy || disabled) return;
    setBusy("discard");
    setError("");
    try {
      const { handed, unasked } = draft.mailbox
        ? await actions.discardMailboxAnswer(draft.mailbox.itemId, draft.requestId)
        : await actions.discardChatMessage(draft.requestId);
      if (handed && !draft.mailbox) handBack(drafts, draft, handed);
      if (unasked)
        toast.info(
          `Taken back. If it had already reached ${runtimeName(stores, draft.nodeDid)}, it will still show in its session there.`,
        );
    } catch (error) {
      if (mounted.current)
        setError(error instanceof Error ? error.message : String(error));
    } finally {
      if (mounted.current) setBusy(null);
    }
  }
  const failed = shown.view === "failed";
  return (
    <Notice
      tone={failed ? "destructive" : "info"}
      role="status"
      aria-label={draft.mailbox ? "Saved answer" : "Saved message"}
      className="my-2"
      title={
        shown.view === "sending" || busy === "retry"
          ? `Sending the ${noun}…`
          : shown.view === "delivered"
            ? draft.mailbox
              ? "Answer sent"
              : "Message sent"
            : draft.mailbox
              ? "The answer wasn't sent"
              : "The message wasn't sent"
      }
      details={details ? description(draft) : undefined}
      detailsText={details}
      detailsLabel={details ? `Saved ${noun}` : undefined}
      actions={
        <>
          {shown.retry && (
            <Button
              variant="outline"
              size="sm"
              disabled={busy !== null || disabled}
              onClick={() => void retry()}
            >
              {busy === "retry" ? "Sending…" : `Retry ${noun}`}
            </Button>
          )}
          {shown.discard && (
            <Button
              variant="ghost"
              size="sm"
              disabled={busy !== null || disabled}
              onClick={() => void discard()}
            >
              {busy === "discard" ? "Taking back…" : `Discard ${noun}`}
            </Button>
          )}
        </>
      }
    >
      {failed && !shown.retry && (
        <p>
          {`This account can't post in this session. Ask the node's owner for access, or discard the ${noun}.`}
        </p>
      )}
      {failed && shown.retry && (
        <p>
          {draft.failure
            ? errorWords(draft.failure.message)
            : `No reply arrived for this ${noun}.`}{" "}
          Retry sends it again; it is never sent twice.
        </p>
      )}
      {failed && draft.failure?.error?.code === "storageFull" && (
        <StorageFullRecovery nodeDid={draft.nodeDid} error={draft.failure.error} />
      )}
      {error && (
        <p role="alert" tabIndex={0} className="text-destructive">
          {errorWords(error)}
        </p>
      )}
    </Notice>
  );
}

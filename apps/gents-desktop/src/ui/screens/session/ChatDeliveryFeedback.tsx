import type { ChatSendRequest } from "@source-inc/gents-desktop-client";
import { useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { useStore } from "zustand";
import { Button } from "@gents/ui/components/button";
import { errorWords } from "@/lib/reasonText";
import { Notice } from "@/ui/components/Notice";
import { useApp } from "@/ui/app/AppContext";
import { writeAttachments, writeDraft, type DraftStore } from "@/hooks/draftStore";
import { newSessionDraftKey, sessionDraftKey } from "@/hooks/shellView";
import { restoredAttachment } from "@/hooks/useAttachments";
import { workspace } from "@/ui/app/workspace";
import { StorageFullRecovery } from "./StorageFullRecovery";
import { navigate } from "@/ui/lib/router";
import { chatDraftRequest, chatDraftsFor, type ChatDraft } from "@/hooks/chatDrafts";
import {
  deliveryAffordances,
  resendRefused,
  drawnInTranscript,
  sendStatus,
  transcriptSends,
  type SendStatus,
  type TranscriptSend,
} from "@/hooks/chatDeliveryView";
import { runtimeName } from "@/hooks/chatDelivery";
import { nextSlowSend, quietSend } from "@/hooks/chatDeliveryQuiet";
import { useSendDeadlineClock } from "@/hooks/sendDeadlineClock";
import { heldFor, sessionHoldsRequest, useSessionValue } from "@/hooks/sessionStore";

function description(draft: ChatDraft) {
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

export function ChatDeliveryFeedback() {
  const { actions, stores } = useApp();
  const clientDid = useStore(
    stores.client,
    (state) => state.snapshot?.client?.clientDid ?? null,
  );
  const nodeDid = stores.selection.use.nodeDid();
  const sessionId = stores.selection.use.sessionId();
  const entries = stores.chat.use.chatDrafts();
  const readError = stores.chat.use.chatDraftError();
  const sending = stores.chat.use.sending();
  const now = useSendDeadlineClock(stores.chat);
  const draws = stores.chat.use.transcriptDraws();
  const storing = stores.chat.use.storingSend();
  const kept = chatDraftsFor(entries, clientDid, nodeDid, sessionId);
  const connected = useStore(
    stores.client,
    (state) =>
      state.snapshot?.client?.deployments?.find((node) => node.nodeDid === nodeDid)
        ?.runtimeConnection === "connected",
  );
  /* a send in flight shows only once it is slow, so this wakes then */
  const slowAt = nextSlowSend(kept, now);
  const [woken, wake] = useState(0);
  useEffect(() => {
    if (slowAt === null) return;
    const timer = setTimeout(
      () => wake((count) => count + 1),
      Math.max(0, slowAt - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [slowAt, woken]);
  const waiting = kept
    .filter((draft) => draft.locallyRetained && keepsFiles(draft))
    .map((draft) => draft.requestId)
    .join("\n");
  // A runtime can refuse the files of a message this device kept for it. Only
  // sending it again says so, once each time the runtime connects.
  useEffect(() => {
    if (!connected || !waiting) return;
    for (const requestId of waiting.split("\n"))
      void actions.retryChatMessage(requestId).catch(() => {});
  }, [actions, connected, waiting]);
  const held = useSessionValue(stores.session, (state) =>
    heldFor(state.session, sessionId, nodeDid)
      ? kept
          .filter((draft) => sessionHoldsRequest(state, draft.requestId))
          .map((draft) => draft.requestId)
          .join("\n")
      : "",
  );

  const shownElsewhere = (draft: ChatDraft, status: SendStatus) => {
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
  return (
    <>
      {readError && (
        <p role="alert" className="mt-2 text-xs text-destructive">
          {readError}
        </p>
      )}
      {/* a failed message is always in view, with Retry and Discard; one in
          flight only once it is slow, as the composer's status shows it too */}
      {kept.map((draft) => {
        const status = sendStatus(draft, now);
        if (shownElsewhere(draft, status)) return null;
        return (
          <SavedMessage
            key={draft.requestId}
            draft={draft}
            status={status}
            disabled={sending || status === "pending"}
            quiet={quietSend(draft, status, now)}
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
  quiet = false,
}: {
  draft: ChatDraft;
  status: SendStatus;
  disabled: boolean;

  details?: boolean;
  /** left out of view, unless a Retry from it is under way */
  quiet?: boolean;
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
  const shown = deliveryAffordances(status, resendRefused(draft));
  async function retry() {
    if (busy || disabled) return;
    const intent = actions.captureComposeIntent();
    setBusy("retry");
    setError("");
    try {
      const result = await actions.retryChatMessage(
        draft.requestId,
        () => mounted.current,
      );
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
      const { handed, unasked } = await actions.discardChatMessage(draft.requestId);
      if (handed) handBack(drafts, draft, handed);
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
  if (quiet && busy === null) return null;
  return (
    <Notice
      tone={failed ? "destructive" : "info"}
      role="status"
      aria-label="Saved message"
      className="my-2"
      title={
        shown.view === "sending" || busy === "retry"
          ? "Sending the message…"
          : shown.view === "delivered"
            ? "Message sent"
            : "The message wasn't sent"
      }
      details={details ? description(draft) : undefined}
      detailsText={details}
      detailsLabel={details ? "Saved message" : undefined}
      actions={
        <>
          {shown.retry && (
            <Button
              variant="outline"
              size="sm"
              disabled={busy !== null || disabled}
              onClick={() => void retry()}
            >
              {busy === "retry" ? "Sending…" : "Retry message"}
            </Button>
          )}
          {shown.discard && (
            <Button
              variant="ghost"
              size="sm"
              disabled={busy !== null || disabled}
              onClick={() => void discard()}
            >
              {busy === "discard" ? "Taking back…" : "Discard message"}
            </Button>
          )}
        </>
      }
    >
      {failed && !shown.retry && (
        <p>
          This account can't post in this session. Ask the node's owner for access, or
          discard the message.
        </p>
      )}
      {failed && shown.retry && (
        <p>
          {draft.failure
            ? errorWords(draft.failure.message)
            : "No reply arrived for this message."}{" "}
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

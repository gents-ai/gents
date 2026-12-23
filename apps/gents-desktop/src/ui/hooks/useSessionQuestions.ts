import { useMemo } from "react";
import { useStore } from "zustand";
import { useShallow } from "zustand/react/shallow";
import type { MailboxItemView } from "@source-inc/gents-desktop-client";
import { useApp } from "../app/AppContext";
import { chatDraftsFor } from "../../hooks/chatDrafts";
import { sessionQuestions, type FleetState } from "../../hooks/fleetStore";
import { useFleet } from "./useFleet";

const NONE: readonly MailboxItemView[] = [];

/** A session's open questions (`sessionQuestions`), oldest first. */
export function useSessionQuestions(
  scope: { nodeDid: string; sessionId: string } | null,
): readonly MailboxItemView[] {
  const nodeDid = scope?.nodeDid;
  const sessionId = scope?.sessionId;
  const select = useMemo(() => {
    let mailbox: FleetState["mailboxOf"] | undefined;
    let questions = NONE;
    return (state: FleetState) => {
      if (nodeDid === undefined || sessionId === undefined) return NONE;
      if (state.mailboxOf === mailbox) return questions;
      const asked = sessionQuestions(state, { nodeDid, sessionId });
      questions = asked.length
        ? asked.sort((a, b) => a.createdAt.localeCompare(b.createdAt))
        : NONE;
      mailbox = state.mailboxOf;
      return questions;
    };
  }, [nodeDid, sessionId]);
  return useFleet(useShallow(select));
}

/** The session's open questions this client hasn't answered yet: one sent
    from here waits for the runtime to close it, out of the way. */
export function useUnansweredQuestions(
  scope: { nodeDid: string; sessionId: string } | null,
): readonly MailboxItemView[] {
  const { stores } = useApp();
  const asked = useSessionQuestions(scope);
  const drafts = stores.chat.use.chatDrafts();
  const clientDid = useStore(
    stores.client,
    (state) => state.snapshot?.client?.clientDid ?? null,
  );
  return useMemo(() => {
    const open = asked.filter(
      (m) =>
        chatDraftsFor(drafts, clientDid, m.targetNodeDid, m.sessionId, m.itemId)
          .length === 0,
    );
    return open.length === asked.length ? asked : open;
  }, [asked, drafts, clientDid]);
}

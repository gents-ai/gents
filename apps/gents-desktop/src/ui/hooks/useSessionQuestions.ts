import { useMemo } from "react";
import { useStore } from "zustand";
import { useShallow } from "zustand/react/shallow";
import { useApp } from "../app/AppContext";
import { chatDraftsFor } from "../../hooks/chatDrafts";
import {
  sessionQuestions,
  type FleetState,
  type SessionQuestion,
} from "../../hooks/fleetStore";
import { useFleet } from "./useFleet";

const NONE: readonly SessionQuestion[] = [];

/** A session's open questions (`sessionQuestions`), oldest first. */
export function useSessionQuestions(
  scope: { nodeDid: string; sessionId: string } | null,
): readonly SessionQuestion[] {
  const nodeDid = scope?.nodeDid;
  const sessionId = scope?.sessionId;
  const select = useMemo(() => {
    let asked: FleetState["questionsOf"] | undefined;
    let questions = NONE;
    return (state: FleetState) => {
      if (nodeDid === undefined || sessionId === undefined) return NONE;
      if (state.questionsOf === asked) return questions;
      const open = sessionQuestions(state, { nodeDid, sessionId });
      questions = open.length
        ? open.sort((a, b) => a.createdAt.localeCompare(b.createdAt))
        : NONE;
      asked = state.questionsOf;
      return questions;
    };
  }, [nodeDid, sessionId]);
  return useFleet(useShallow(select));
}

/** The session's open questions this client hasn't answered yet: one sent
    from here waits for its node to settle it, out of the way. */
export function useUnansweredQuestions(
  scope: { nodeDid: string; sessionId: string } | null,
): readonly SessionQuestion[] {
  const { stores } = useApp();
  const asked = useSessionQuestions(scope);
  const drafts = stores.chat.use.chatDrafts();
  const clientDid = useStore(
    stores.client,
    (state) => state.snapshot?.client?.clientDid ?? null,
  );
  return useMemo(() => {
    const open = asked.filter(
      (q) =>
        chatDraftsFor(drafts, clientDid, q.nodeDid, q.sessionId, q.questionId)
          .length === 0,
    );
    return open.length === asked.length ? asked : open;
  }, [asked, drafts, clientDid]);
}

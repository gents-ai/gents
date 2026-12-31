import type { RequestAttachment } from "@source-inc/gents-desktop-client";
import { useEffect, useRef, useState } from "react";
import { writeAttachments } from "@/hooks/draftStore";
import type { QueueDelivery } from "@source-inc/gents-desktop-client/generated/QueueDelivery";
import { useApp, useView } from "@/ui/app/AppContext";
import { navigate } from "@/ui/lib/router";
import { workspace } from "@/ui/app/workspace";
import { useSelectedAgentDid } from "@/ui/hooks/useClient";
import { useDraft } from "@/hooks/draftStore";
import { dropNext, lineUp, takeBackNext, type NextMessage } from "@/hooks/nextMessages";

export function useAgentChoice() {
  const selectedAgentDid = useSelectedAgentDid();
  const { selectAgent } = useApp().actions;
  return {
    agentDid: selectedAgentDid,
    setPicked: selectAgent,
  };
}

/** `/goal` and a space begin a goal's objective, typed or in goal mode. */
export const GOAL_COMMAND = /^\s*\/goal\s+(?=\S)/;

export function useComposerSend(agentDid: string | null | undefined) {
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const {
    drafts,
    stores,
    actions: { acceptsComposeIntent, captureComposeIntent, sendMessage, setGoal },
  } = useApp();
  const draftKey = useView((view) => view.draftKey);
  const [draft, setDraft] = useDraft(drafts, draftKey);
  const selectedSessionId = stores.selection.use.sessionId();
  const selectedNodeDid = stores.selection.use.nodeDid();
  const displayedIntent = captureComposeIntent();
  const [destinationError, setDestinationError] = useState<string | null>(null);
  const destinationMatches = () => {
    const current = stores.selection.getState();
    if (
      current.nodeDid === selectedNodeDid &&
      current.sessionId === selectedSessionId &&
      acceptsComposeIntent(displayedIntent)
    ) {
      setDestinationError(null);
      return true;
    }
    setDestinationError(
      "The message destination changed. Review it before sending again. Your draft is saved.",
    );
    return false;
  };
  const failure = stores.chat.use.submissionError();
  const error =
    destinationError ??
    (failure?.nodeDid === selectedNodeDid && failure?.sessionId === selectedSessionId
      ? failure.message
      : null);

  /* A first send adopts its session into the selection, which replaces the
     new-session composer before the send returns; the route must still move
     to the session, or New session stays the current route and does nothing. */
  const follow = (
    intentGeneration: ReturnType<typeof captureComposeIntent>,
    result: { sessionId: string } | null,
  ) => {
    const adopted =
      !selectedSessionId &&
      !!result &&
      stores.selection.getState().sessionId === result.sessionId;
    if (
      acceptsComposeIntent(intentGeneration) &&
      (mounted.current || adopted) &&
      result &&
      result.sessionId !== selectedSessionId
    ) {
      if (!selectedSessionId) workspace.adoptNewSessionDock(result.sessionId);
      navigate({
        name: "session",
        sessionId: result.sessionId,
        ...(selectedNodeDid ? { nodeDid: selectedNodeDid } : {}),
      });
    }
  };

  const goal = async (text: string, objective = text) => {
    if (!destinationMatches()) return false;
    const clientDid = stores.client.getState().snapshot?.client?.clientDid;
    const pending = setGoal(
      objective.replace(GOAL_COMMAND, "").trim(),
      agentDid,
      () => mounted.current,
    );
    const intentGeneration = captureComposeIntent();
    const result = await pending;
    if (
      !mounted.current ||
      stores.client.getState().snapshot?.client?.clientDid !== clientDid
    )
      return Boolean(result);
    if (result) setDraft((current) => (current === text ? "" : current));
    follow(intentGeneration, result);
    return Boolean(result);
  };

  /* `taken` runs once the message is kept for delivery */
  const deliver = async (
    content: string,
    attachments: RequestAttachment[],
    followUp: QueueDelivery | undefined,
    taken: () => void,
  ) => {
    const clientDid = stores.client.getState().snapshot?.client?.clientDid;
    const pending = sendMessage(
      content,
      agentDid,
      attachments,
      followUp,
      () => mounted.current,
      taken,
    );
    const intentGeneration = captureComposeIntent();
    const result = await pending;
    if (stores.client.getState().snapshot?.client?.clientDid === clientDid)
      follow(intentGeneration, result);
    return Boolean(result);
  };

  /* `text` is the draft as typed, which decides a goal and is cleared once
     sent; `content` is what goes out when the composer adds to it, such as
     an opening line for a skill named mid-sentence */
  const send = async (
    text: string,
    supplied?: RequestAttachment[],
    followUp?: QueueDelivery,
    content = text,
  ) => {
    if (!destinationMatches()) return false;
    if (!supplied && GOAL_COMMAND.test(text)) return goal(text);
    const selected = drafts.getState().attachments[draftKey] ?? [];
    if (!supplied && selected.some((a) => !a.content || a.error)) return false;
    const attachments =
      supplied ?? selected.flatMap((a) => (a.content ? [a.content] : []));
    const ids = new Set(selected.map((a) => a.id));
    return deliver(content, attachments, followUp, () => {
      if (supplied) return;
      setDraft((current) => (current === text ? "" : current));
      writeAttachments(drafts, draftKey, (current) =>
        current.filter((a) => !ids.has(a.id)),
      );
    });
  };

  /* Enter while a message is on its way */
  const sendAfter = (text: string, content: string, other = false) => {
    const selected = drafts.getState().attachments[draftKey] ?? [];
    if (selected.some((a) => !a.content || a.error)) return;
    const attachments = selected.flatMap((a) => (a.content ? [a.content] : []));
    lineUp(drafts, draftKey, { text, content, attachments, other });
  };
  /* a waiting message's turn. It leaves the line first, so that a person who
     leaves meanwhile doesn't find it in the box as well. One that is not kept
     for delivery comes back to the box; one that is shows its own failure,
     with Retry */
  const sendNext = async (message: NextMessage, followUp?: QueueDelivery) => {
    if (!destinationMatches()) return takeBackNext(drafts, draftKey);
    let taken = false;
    dropNext(drafts, draftKey, message.id);
    await deliver(message.content, message.attachments, followUp, () => {
      taken = true;
    });
    if (!taken) takeBackNext(drafts, draftKey, message);
  };

  return { draft, setDraft, send, sendAfter, sendNext, setGoal: goal, error };
}

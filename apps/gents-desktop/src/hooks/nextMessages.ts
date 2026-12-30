import type { RequestAttachment } from "@source-inc/gents-desktop-client";

import {
  focusDraft,
  writeAttachments,
  writeDraft,
  type DraftStore,
} from "./draftStore";
import type { ShellStores } from "./shellProjection";
import type { ShellViewStore } from "./shellView";
import { restoredAttachment } from "./useAttachments";

/** A message a person sent while the one before it was still on its way. It
    has left the box and goes out by itself once that one is through. */
export type NextMessage = {
  id: string;
  /** as typed, for the box if it comes back */
  text: string;
  /** what goes out */
  content: string;
  attachments: RequestAttachment[];
  /** sent with the modified Enter: the way the setting does not say */
  other: boolean;
};

export const NO_NEXT: readonly NextMessage[] = [];

function writeNext(
  store: DraftStore,
  key: string,
  update: (messages: readonly NextMessage[]) => readonly NextMessage[],
) {
  store.setState((state) => {
    const next = { ...state.next };
    const messages = update(next[key] ?? NO_NEXT);
    if (messages.length) next[key] = messages;
    else delete next[key];
    return { next };
  });
}

/** Moves the draft out of the box, behind the messages already waiting. */
export function lineUp(
  store: DraftStore,
  key: string,
  message: Omit<NextMessage, "id">,
) {
  writeNext(store, key, (messages) => [
    ...messages,
    { ...message, id: crypto.randomUUID() },
  ]);
  writeDraft(store, key, "");
  writeAttachments(store, key, () => []);
}

export function dropNext(store: DraftStore, key: string, id: string) {
  writeNext(store, key, (messages) => messages.filter((message) => message.id !== id));
}

/** Puts every waiting message back in the box, ahead of what was typed since,
    after `refused`, which had already left the line. */
export function takeBackNext(store: DraftStore, key: string, refused?: NextMessage) {
  const messages = [
    ...(refused ? [refused] : []),
    ...(store.getState().next[key] ?? []),
  ];
  if (!messages.length) return;
  writeNext(store, key, () => NO_NEXT);
  /* the kept field holds only what was typed since */
  store.setState(({ fields: { [key]: _stale, ...fields } }) => ({ fields }));
  writeDraft(store, key, (typed) =>
    [...messages.map((message) => message.text), typed]
      .filter((text) => text.trim())
      .join("\n\n"),
  );
  writeAttachments(store, key, (added) => [
    ...messages.flatMap((message) => message.attachments.map(restoredAttachment)),
    ...added,
  ]);
}

/** What was typed or sent behind a first message, on the New session page,
    goes along to the session it created. */
function carryDraft(store: DraftStore, from: string, to: string) {
  store.setState(({ drafts, attachments, fields, next }) => {
    const { [from]: text = "", ...otherDrafts } = drafts;
    const { [from]: files = [], ...otherFiles } = attachments;
    const { [from]: field, ...otherFields } = fields;
    const { [from]: messages = NO_NEXT, ...otherNext } = next;
    if (!text && !files.length && !messages.length) return {};
    const typed = text + (drafts[to] ?? "");
    const waiting = [...messages, ...(next[to] ?? NO_NEXT)];
    return {
      drafts: typed ? { ...otherDrafts, [to]: typed } : otherDrafts,
      attachments: { ...otherFiles, [to]: [...files, ...(attachments[to] ?? [])] },
      fields: field && !drafts[to] ? { ...otherFields, [to]: field } : otherFields,
      next: waiting.length ? { ...otherNext, [to]: waiting } : otherNext,
    };
  });
}

/** Waiting messages follow the page they were sent from. A session that a
    first message created takes them over. On any other move they go back to
    the box they came from: nothing is sent from a page that isn't shown. */
export function followNextMessages(
  { selection, chat }: Pick<ShellStores, "selection" | "chat">,
  view: ShellViewStore,
  drafts: DraftStore,
) {
  let last = selection.getState();
  view.subscribe(({ draftKey }, { draftKey: from }) => {
    if (draftKey === from) return;
    const now = selection.getState();
    const created =
      chat.getState().localWorkflow.kind !== "ready" &&
      !last.sessionId &&
      !!now.sessionId &&
      last.nodeDid === now.nodeDid &&
      last.intent === now.intent;
    if (!created) return takeBackNext(drafts, from);
    carryDraft(drafts, from, draftKey);
    /* the session's own box takes over from the one being typed in */
    if (
      typeof document !== "undefined" &&
      document.activeElement?.closest('[data-slot="composer"]')
    )
      focusDraft(drafts, draftKey);
  });
  selection.subscribe((state) => {
    last = state;
  });
}

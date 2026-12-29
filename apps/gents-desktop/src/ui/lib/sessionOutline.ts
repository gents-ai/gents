import type { RenderedTimelineItem } from "@source-inc/gents-desktop-client";

import { writtenText } from "./skillLines";

/** One message the person sent, by its number in the session. */
export type OutlineMessage = {
  sequence: number;
  /* its first words on one line; empty for one of only attachments */
  text: string;
  sentAt: string | null;
};

const PREVIEW_CHARS = 240;

/** A message's first words, on one line. */
export function previewText(text: string) {
  const line = text
    .slice(0, PREVIEW_CHARS * 2)
    .replace(/\s+/g, " ")
    .trim();
  return line.length > PREVIEW_CHARS
    ? `${line.slice(0, PREVIEW_CHARS).trimEnd()}…`
    : line;
}

/** The person's messages among a session's drawn rows. One still on its way
    has no number to go to yet. */
export function outlineOf(items: readonly RenderedTimelineItem[]): OutlineMessage[] {
  const messages: OutlineMessage[] = [];
  for (const item of items) {
    if (item.kind !== "userMessage" || item.sequence === null) continue;
    messages.push({
      sequence: item.sequence,
      text: previewText(writtenText(item.content ?? "", item.selectedSkillIds)),
      sentAt: item.timestamp,
    });
  }
  return messages;
}

const same = (a: OutlineMessage | undefined, b: OutlineMessage) =>
  a?.sequence === b.sequence && a.text === b.text && a.sentAt === b.sentAt;

export const sameOutline = (
  a: readonly OutlineMessage[],
  b: readonly OutlineMessage[],
) => a.length === b.length && b.every((message, i) => same(a[i], message));

/** `held` with `newer` added, in order; `held` itself when that adds nothing. */
export function mergeOutline(
  held: readonly OutlineMessage[],
  newer: readonly OutlineMessage[],
): readonly OutlineMessage[] {
  const bySequence = new Map(held.map((message) => [message.sequence, message]));
  let changed = false;
  for (const message of newer) {
    if (same(bySequence.get(message.sequence), message)) continue;
    bySequence.set(message.sequence, message);
    changed = true;
  }
  return changed
    ? [...bySequence.values()].sort((a, b) => a.sequence - b.sequence)
    : held;
}

/** The message whose turn holds the row at `sequence`: the last one sent at
    or before it, else the first. */
export function messageAt(messages: readonly OutlineMessage[], sequence: number) {
  let low = 0;
  let high = messages.length;
  while (low < high) {
    const middle = (low + high) >> 1;
    if (messages[middle]!.sequence <= sequence) low = middle + 1;
    else high = middle;
  }
  return Math.max(0, low - 1);
}

/* enough for the lines a preview shows */
const REPLY_CHARS = 600;

/** The last thing the agent said in each turn whose end is among `rows`, by
    the number of the message that began the turn. */
export function repliesAmong(
  rows: readonly RenderedTimelineItem[],
  messages: readonly OutlineMessage[],
): Map<number, string> {
  const replies = new Map<number, string>();
  for (const row of rows) {
    if (row.kind !== "assistantMessage" || row.sequence === null) continue;
    const said = row.content?.trim();
    const began = messages[messageAt(messages, row.sequence)];
    if (said && began && began.sequence < row.sequence)
      replies.set(began.sequence, said.slice(0, REPLY_CHARS));
  }
  return replies;
}

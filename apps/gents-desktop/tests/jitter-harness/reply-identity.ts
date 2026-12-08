/* Which drawn row is the reply, once the live row is gone.

   Variants are the ways a streamed reply can end (endReply in transcript-session-jitter-stream.spec.ts): a, live row dropped
   and the reply saved; b, as a but the saved row is drawn under its own key; c, live row dropped,
   nothing saved; d, saved while loading, under the live row's key; e, as d but the live row is kept
   while the saved reply loads.

   The probe (probe.ts, in-page) latches the reply's draw key from the live row while it is
   drawn. That key keeps naming the reply when the saved row inherits it (variant d:
   stream-reveal.ts drawKey L228-235). Variant b is different: the saved row is drawn under
   its own key (large-reply) beside the live row (reply-1), so when the live row is removed
   the latched key names nothing. The same reply is then found by its TEXT:

   - the live row's own reply text is latched while it is drawn (ownText in probe.ts: the row's
     text nodes, minus the Reasoning block, buttons, time stamps and the status and alert
     lines). Transcript.tsx L528 marks the live row; the Reasoning block is ActivityGroup.tsx
     L422-500 (its trigger is a button, L458; its body is data-find-part reasoning:, L470,
     mounted only when open); the time is Transcript.tsx L222; the reply itself is Markdown with
     no wrapper element (Markdown.tsx L175, ReactMarkdown);
   - the candidate rows are the other drawn rows; the reply is the ONE candidate whose own text
     contains the latched text, after whitespace is normalised, and only when the latched text
     is at least REPLY_MATCH_MIN characters long.

   Zero matches, or two or more, means no reply row is identified (the result stays null).

   probe.ts runs in the page and cannot import this module, so it repeats the same rule in
   plain code; reply-identity.test.ts pins the rule. Keep the two in step. */

/** the shortest latched text that may identify a row (shorter text matches too much) */
export const REPLY_MATCH_MIN = 20;

/** whitespace runs become one space; the ends are trimmed */
export function normaliseReplyText(text: string): string {
  return text.replace(/\s+/g, " ").trim();
}

/** The one candidate whose own text contains the latched text, or null when none, several, or the latched text is too short. Callers leave the latched row itself out of the candidates. */
export function replyRowMatch<K>(
  latched: string,
  candidates: ReadonlyArray<{ key: K; text: string }>,
): K | null {
  const want = normaliseReplyText(latched);
  if (want.length < REPLY_MATCH_MIN) return null;
  const hits = candidates.filter((c) => normaliseReplyText(c.text).includes(want));
  return hits.length === 1 ? hits[0]!.key : null;
}

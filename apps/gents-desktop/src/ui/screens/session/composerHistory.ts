import {
  useCallback,
  useRef,
  useState,
  type KeyboardEvent,
  type RefObject,
} from "react";
import type {
  PendingTurnView,
  RenderedTimelineItem,
} from "@source-inc/gents-desktop-client";
import {
  parseParts,
  type ChipKind,
  type ComposerHandle,
  type ComposerPart,
} from "@gents/ui/conversation";
import { SKILL_ID_PATTERN, splitSkillLines } from "@/ui/lib/skillLines";

/** a message the person sent in this session, as the composer gets it back */
export type SentMessage = { text: string; skills: string[] };

/** The person's own messages in the session, oldest first: what they typed,
    not what the runtime sent on their behalf (automated input is its own
    kind). A message the transcript holds twice, as a pending turn and then
    as the turn it became, counts once, and the same message sent again in a
    row is one step back, as in a shell. A message just sent, which the
    transcript draws as the session's pending turn (`pending`), counts before
    any read of the session holds it, so ↑ right after a send brings it back. */
export function sentMessages(
  items: readonly RenderedTimelineItem[],
  pending: PendingTurnView | null = null,
): SentMessage[] {
  const seen = new Set<string>();
  const sent: SentMessage[] = [];
  const all = pending
    ? [
        ...items,
        {
          ...pending,
          kind: "pendingUserTurn",
          itemKey: `pending:${pending.requestId}`,
        } satisfies RenderedTimelineItem,
      ]
    : items;
  for (const item of all) {
    if (item.kind !== "userMessage" && item.kind !== "pendingUserTurn") continue;
    const key =
      item.kind === "pendingUserTurn"
        ? item.requestId
        : (item.inputRequestId ??
          (item.ownsTurn ? item.requestId : null) ??
          item.itemKey);
    if (key && seen.has(key)) continue;
    if (key) seen.add(key);
    /* gents strips a message's opening skill lines into its selected skills;
       a message it has not read yet still carries them */
    const split = splitSkillLines(item.content ?? "");
    const skills = [...new Set([...split.skills, ...(item.selectedSkillIds ?? [])])];
    const message = { text: split.text, skills };
    if (!message.text.trim() && !skills.length) continue;
    const last = sent[sent.length - 1];
    if (last && last.text === message.text && sameList(last.skills, message.skills))
      continue;
    sent.push(message);
  }
  return sent;
}

const sameList = (a: readonly string[], b: readonly string[]) =>
  a.length === b.length && a.every((value, index) => value === b[index]);

const skillChip = (id: string) => ({ kind: "command", id, label: `/${id}` });

/** The message as the field's parts: the chips `kinds` read from text, as
    the field would make them, then each skill a chip where the text names
    it as `/id`, as the slash menu left it, and before the text otherwise. A
    chip brings its own space, so the text after one drops a space. */
const RECALLED_SKILL_RE = new RegExp(`(^|\\s)\\/(${SKILL_ID_PATTERN})(?=\\s|$)`, "g");

export function recalledParts(
  { text, skills }: SentMessage,
  kinds: Record<string, ChipKind> = {},
): ComposerPart[] {
  const named = new Set<string>();
  const inline = parseParts(text, kinds).flatMap((part): ComposerPart[] => {
    if (part.type !== "text") return [part];
    const split: ComposerPart[] = [];
    let at = 0;
    for (const match of part.text.matchAll(RECALLED_SKILL_RE)) {
      const id = match[2]!;
      if (!skills.includes(id) || named.has(id)) continue;
      named.add(id);
      const start = match.index + match[1]!.length;
      if (start > at) split.push({ type: "text", text: part.text.slice(at, start) });
      split.push({ type: "chip", chip: skillChip(id) });
      at = start + id.length + 1;
    }
    if (at < part.text.length) split.push({ type: "text", text: part.text.slice(at) });
    return split;
  });
  const leading: ComposerPart[] = skills
    .filter((id) => !named.has(id))
    .map((id) => ({ type: "chip", chip: skillChip(id) }));
  const parts = [...leading, ...inline];
  return parts.flatMap((part, index) => {
    if (part.type !== "text" || parts[index - 1]?.type !== "chip") return [part];
    const text = part.text.replace(/^ /, "");
    return text ? [{ ...part, text }] : [];
  });
}

/** what the field holds, to tell the message it was given from one the
    person has since changed; the field keeps a chip's space in its text */
const signature = (parts: readonly ComposerPart[]) =>
  parts
    .map((part) => (part.type === "chip" ? `\u0000${part.chip.id}\u0000` : part.text))
    .join("")
    .replace(/\s+/g, " ")
    // oxlint-disable-next-line no-control-regex -- NUL delimits chips in the signature
    .replace(/ ?\u0000 ?/g, "\u0000")
    .trim();

/** ↑ in an empty composer steps back through the session's sent messages,
    and ↓ forward, past the newest to an empty composer again; within a
    message of several lines they first move the caret, as they would. The
    message shown is the draft: a change to it, or a send, leaves history
    with the text as it is. Escape clears it. */
export function useComposerHistory({
  field,
  sent,
  kinds,
}: {
  field: RefObject<ComposerHandle | null>;
  /** read on ↑, so the composer does not follow the transcript as it streams */
  sent: () => SentMessage[];
  /** the field's chip kinds, whose readers turn text it is given into chips */
  kinds: Record<string, ChipKind>;
}) {
  const [position, setPosition] = useState<{ index: number; total: number } | null>(
    null,
  );
  const browsing = useRef<{
    messages: SentMessage[];
    index: number;
    shown: string;
    /* the field shows the message once it has taken all of it in */
    settled: boolean;
  } | null>(null);

  const leave = useCallback(() => {
    browsing.current = null;
    setPosition(null);
  }, []);

  const show = (messages: SentMessage[], index: number) => {
    const handle = field.current;
    if (!handle) return;
    const parts = recalledParts(messages[index]!, kinds);
    browsing.current = { messages, index, shown: signature(parts), settled: false };
    setPosition({ index: index + 1, total: messages.length });
    handle.clear();
    for (const part of parts)
      if (part.type === "chip") handle.insertChip(part.chip);
      else handle.insertText(part.text);
  };

  const clear = () => {
    field.current?.clear();
    leave();
  };

  /** true when the key moved through history */
  const onKeyDown = (event: KeyboardEvent<HTMLElement>, empty: boolean) => {
    if (event.defaultPrevented || event.nativeEvent.isComposing) return false;
    if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return false;
    const current = browsing.current;
    if (!current) {
      if (event.key !== "ArrowUp" || !empty) return false;
      const messages = sent();
      if (!messages.length) return false;
      event.preventDefault();
      show(messages, messages.length - 1);
      return true;
    }
    const caret = field.current?.caret();
    if (event.key === "Escape") {
      event.preventDefault();
      clear();
      return true;
    }
    if (event.key === "ArrowUp" && (caret?.onFirstLine ?? true)) {
      event.preventDefault();
      if (current.index > 0) show(current.messages, current.index - 1);
      return true;
    }
    if (event.key === "ArrowDown" && (caret?.onLastLine ?? true)) {
      event.preventDefault();
      if (current.index < current.messages.length - 1)
        show(current.messages, current.index + 1);
      else clear();
      return true;
    }
    return false;
  };

  /** the field's parts as they change: once the message is in, any other
      change makes it the person's draft */
  const onPartsChange = (parts: ComposerPart[]) => {
    const current = browsing.current;
    if (!current) return;
    const same = signature(parts) === current.shown;
    if (!current.settled) current.settled = same;
    else if (!same) leave();
  };

  return { position, onKeyDown, onPartsChange, leave };
}

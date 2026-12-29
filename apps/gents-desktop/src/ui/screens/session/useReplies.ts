import { useCallback, useEffect, useRef, useState } from "react";
import type {
  SessionRowsView,
  SessionRowsWindow,
} from "@source-inc/gents-desktop-client";

import { messageAt, repliesAmong, type OutlineMessage } from "@/ui/lib/sessionOutline";

export type LoadRows = (
  window: SessionRowsWindow,
  limit?: number,
) => Promise<SessionRowsView | null>;

/* the rows before a message hold the end of the turn before it, and in most
   sessions the ends of a few more */
const ROWS = 40;

const NONE: ReadonlyMap<number, string> = new Map();

/* the message whose sending ended the turn that `sequence` began */
const endOf = (messages: readonly OutlineMessage[], sequence: number) =>
  messages[messageAt(messages, sequence) + 1]?.sequence;

/** What the agent last said in the turn each message began, by the message's
    number: read for the message asked about, and kept with any others the
    same rows end. One read at a time; the last one asked for goes next. */
export function useReplies(messages: readonly OutlineMessage[], load: LoadRows) {
  const [replies, setReplies] = useState(NONE);
  /* the turns read that have ended, by what ended them: one listed since
     between the two makes it another turn, to be read again */
  const settled = useRef(new Map<number, number>());
  const wanted = useRef<number | null>(null);
  const busy = useRef(false);
  const latest = useRef({ messages, load });
  useEffect(() => {
    latest.current = { messages, load };
  }, [messages, load]);

  const ask = useCallback(async (sequence: number) => {
    wanted.current = sequence;
    if (busy.current) return;
    busy.current = true;
    while (wanted.current !== null) {
      const { messages, load } = latest.current;
      const from: number = wanted.current;
      wanted.current = null;
      const end = endOf(messages, from);
      if (end !== undefined && settled.current.get(from) === end) continue;
      try {
        const view = await load(
          end === undefined ? { kind: "tip" } : { kind: "before", sequence: end },
          ROWS,
        );
        if (!view || view.unreadable) continue;
        /* more may have been sent or listed meanwhile */
        const known = latest.current.messages;
        const read = repliesAmong(view.rows, known);
        for (const began of [from, ...read.keys()]) {
          const ended = endOf(known, began);
          if (ended !== undefined && (began < from || ended === end))
            settled.current.set(began, ended);
        }
        setReplies((held) => {
          const now = new Map([...held, ...read]);
          if (!read.has(from)) now.delete(from);
          return now;
        });
      } catch {
        /* the card goes without it, and asks again when next shown */
      }
    }
    busy.current = false;
  }, []);

  return [replies, ask] as const;
}

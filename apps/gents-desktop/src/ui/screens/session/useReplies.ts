import { useCallback, useEffect, useRef, useState } from "react";
import type {
  SessionRowsView,
  SessionRowsWindow,
} from "@source-inc/gents-desktop-client";

import { repliesAmong, type OutlineMessage } from "@/ui/lib/sessionOutline";

export type LoadRows = (
  window: SessionRowsWindow,
  limit?: number,
) => Promise<SessionRowsView | null>;

/* the rows before a message hold the end of the turn before it, and in most
   sessions the ends of a few more */
const ROWS = 40;

const NONE: ReadonlyMap<number, string> = new Map();

/** What the agent last said in the turn each message began, by the message's
    number: read for the message asked about, and kept with any others the
    same rows end. One read at a time; the last one asked for goes next. */
export function useReplies(messages: readonly OutlineMessage[], load: LoadRows) {
  const [replies, setReplies] = useState(NONE);
  /* turns that have ended, so what was read of them stays true */
  const settled = useRef(new Set<number>());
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
      if (settled.current.has(from)) continue;
      const next = messages.find((message) => message.sequence > from);
      try {
        const view = await load(
          next ? { kind: "before", sequence: next.sequence } : { kind: "tip" },
          ROWS,
        );
        if (!view || view.unreadable) continue;
        const read = repliesAmong(view.rows, messages);
        const last = messages[messages.length - 1]?.sequence;
        for (const ended of [from, ...read.keys()])
          if (ended !== last) settled.current.add(ended);
        if (read.size) setReplies((held) => new Map([...held, ...read]));
      } catch {
        /* the card goes without it, and asks again when next shown */
      }
    }
    busy.current = false;
  }, []);

  return [replies, ask] as const;
}

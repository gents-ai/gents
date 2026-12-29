import { useCallback, useEffect, useState } from "react";

import { useApp } from "@/ui/app/AppContext";
import {
  mergeOutline,
  previewText,
  type OutlineMessage,
} from "@/ui/lib/sessionOutline";
import { writtenText } from "@/ui/lib/skillLines";

type Held = { key: string | null; messages: readonly OutlineMessage[] };

const NONE: readonly OutlineMessage[] = [];

/** The person's messages in a session: all of them once the node lists them,
    else those among the rows read so far, which `add` hands over. */
export function useSessionOutline(
  nodeDid: string | null | undefined,
  sessionId: string | undefined,
  wanted: boolean,
) {
  const { api } = useApp();
  const key = nodeDid && sessionId ? JSON.stringify([nodeDid, sessionId]) : null;
  const [held, setHeld] = useState<Held>({ key, messages: NONE });

  const add = useCallback(
    (from: string, messages: readonly OutlineMessage[]) =>
      setHeld((now) => {
        if (from !== sessionId) return now;
        const kept = now.key === key ? now.messages : NONE;
        const merged = mergeOutline(kept, messages);
        return now.key === key && merged === kept ? now : { key, messages: merged };
      }),
    [key, sessionId],
  );

  useEffect(() => {
    if (!wanted || !nodeDid || !sessionId || !api.fetchSessionOutline) return;
    let current = true;
    api.fetchSessionOutline({ nodeDid, sessionId }).then(
      (outline) => {
        if (!current || !outline || outline.unreadable) return;
        const read = outline.messages.map((message) => ({
          sequence: message.sequence,
          text: previewText(writtenText(message.text, message.selectedSkillIds)),
          sentAt: message.timestamp,
        }));
        /* the rows already read say how a message is shown */
        setHeld((now) => ({
          key,
          messages: now.key === key ? mergeOutline(read, now.messages) : read,
        }));
      },
      /* the messages among the rows read stay; a refused session says so in
         its transcript */
      () => {},
    );
    return () => {
      current = false;
    };
  }, [api, key, nodeDid, sessionId, wanted]);

  return [held.key === key ? held.messages : NONE, add] as const;
}

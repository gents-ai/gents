import type { SendStatus } from "@source-inc/gents-desktop-chat";
import { useEffect, useEffectEvent, useRef } from "react";
import { useStore } from "zustand";

import { NO_NEXT, takeBackNext, type NextMessage } from "@/hooks/nextMessages";
import { useApp, useView } from "@/ui/app/AppContext";
import { sendClearsItself } from "@/ui/lib/send-status";

/** The messages waiting behind the one on its way. Once that one is through,
    the first of them goes out through `send`. When it failed, when nothing can
    be sent, or once the person leaves this box, they come back to it instead:
    nothing goes out late or out of order. */
export function useNextMessages(
  status: SendStatus,
  failed: boolean,
  send: (message: NextMessage) => void,
): readonly NextMessage[] {
  const { drafts } = useApp();
  const draftKey = useView((view) => view.draftKey);
  const next = useStore(drafts, (state) => state.next[draftKey] ?? NO_NEXT);
  const held = sendClearsItself(status);
  const first = next[0];
  const release = useEffectEvent((message: NextMessage) => {
    /* already gone, when the effect runs twice */
    if (drafts.getState().next[draftKey]?.[0] !== message) return;
    if (!failed && status.kind !== "disabled") send(message);
    else takeBackNext(drafts, draftKey);
  });
  useEffect(() => {
    if (first && !held) release(first);
  }, [first, held]);

  const shown = useRef<string | null>(null);
  useEffect(() => {
    shown.current = draftKey;
    return () => {
      shown.current = null;
      /* unless it is shown again at once */
      queueMicrotask(() => {
        if (shown.current !== draftKey) takeBackNext(drafts, draftKey);
      });
    };
  }, [drafts, draftKey]);
  return next;
}

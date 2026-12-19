import type { RenderedTimelineItem } from "@source-inc/gents-desktop-client";
import { useLayoutEffect, useRef, useState } from "react";

export function useAssistantReveal(
  items: readonly RenderedTimelineItem[],
  timelineIdentity?: string | null,
): string | null {
  const previousTailRef = useRef<{
    identity?: string | null;
    itemKey: string;
    kind: RenderedTimelineItem["kind"];
  } | null>(null);
  const tail = [...items].reverse().find((item) => item.kind !== "turnTarget");
  const tailKey = tail?.itemKey;
  const tailKind = tail?.kind;
  const [revealAssistantItemKey, setRevealAssistantItemKey] = useState<
    string | null
  >(null);
  useLayoutEffect(() => {
    const previousTail = previousTailRef.current;
    setRevealAssistantItemKey(
      tailKind === "assistantMessage" &&
        tailKey !== undefined &&
        previousTail != null &&
        previousTail.identity === timelineIdentity &&
        previousTail.itemKey !== tailKey &&
        previousTail.kind !== "liveAssistant"
        ? tailKey
        : null,
    );
    previousTailRef.current =
      tailKey !== undefined && tailKind !== undefined
        ? { identity: timelineIdentity, itemKey: tailKey, kind: tailKind }
        : null;
  }, [tailKey, tailKind, timelineIdentity]);

  return revealAssistantItemKey;
}

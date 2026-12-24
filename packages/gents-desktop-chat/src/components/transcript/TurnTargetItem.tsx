import type { RenderedTimelineItem } from "@source-inc/gents-desktop-client";

type TurnTarget = Extract<RenderedTimelineItem, { kind: "turnTarget" }>;

// The runtime decides when to announce a switch. A serving record alone
// belongs to the reply, even when it arrives after the text.
export function isRoutineTarget(item: RenderedTimelineItem) {
  return item.kind === "turnTarget" && !item.notice?.trim();
}

export function TurnTargetItem({
  item,
  className = "turn-block turn-target is-switch",
}: {
  item: TurnTarget;
  className?: string;
}) {
  if (isRoutineTarget(item)) return null;
  return (
    <div className={className} data-testid="turn-target">
      {item.notice?.replace(
        /\bdid:key:[a-zA-Z0-9]+:backend\b/g,
        "default backend",
      )}
    </div>
  );
}

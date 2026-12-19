import type { RenderedTimelineItem } from "@source-inc/gents-desktop-client";

type TurnTarget = Extract<RenderedTimelineItem, { kind: "turnTarget" }>;

export function TurnTargetItem({ item }: { item: TurnTarget }) {
  const text = item.notice ?? `via ${item.backendId} / ${item.modelName}`;
  return (
    <div
      className={`turn-block turn-target${item.notice ? " is-switch" : ""}`}
      data-testid="turn-target"
    >
      <span>{text}</span>
    </div>
  );
}

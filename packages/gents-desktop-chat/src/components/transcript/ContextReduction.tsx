import type { RenderedTimelineItem } from "@source-inc/gents-desktop-client";

export function ContextReduction({
  item,
  className = "turn-block",
}: {
  item: Extract<
    RenderedTimelineItem,
    { kind: "requestContextReductionSummary" }
  >;
  className?: string;
}) {
  return (
    <details
      className={className}
      data-request-doc-id={item.requestDocId}
      data-testid="request-context-reduction-summary"
    >
      <summary>Earlier messages were shortened for the model</summary>
      <p>
        {item.reductionCount.toLocaleString()}{" "}
        {item.reductionCount === 1 ? "request was" : "requests were"} shortened
        to fit
        {item.compactedCount > 0 &&
          `, ${item.compactedCount.toLocaleString()} by compacting`}
        {item.repairedCount > 0 &&
          `, ${item.repairedCount.toLocaleString()} repaired`}
        .
        {item.latestEstimatedInputTokens != null &&
          ` The latest used about ${item.latestEstimatedInputTokens.toLocaleString()} tokens.`}
      </p>
      {item.latestTimestamp && (
        <time dateTime={item.latestTimestamp}>
          {new Date(item.latestTimestamp).toLocaleString()}
        </time>
      )}
    </details>
  );
}

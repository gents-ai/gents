import { lastActivity } from "@source-inc/gents-desktop-chat";
import type { RenderedTimelineItem } from "@source-inc/gents-desktop-client";

export function acceptsEscape(
  handled: boolean,
  composing: boolean,
  modified: boolean,
  repeated: boolean,
) {
  return !(handled || composing || modified || repeated);
}

export function activityStatus(
  items: readonly RenderedTimelineItem[],
  stopping: boolean,
): string | null {
  if (stopping) return "Stopping…";
  const last = lastActivity(items);
  if (last?.kind === "toolGroup") {
    if (last.tools.some((tool) => tool.statusKind === "running")) return null;
    return "Reviewing results";
  }
  if (last?.kind === "liveAssistant" && last.content?.trim()) return "Writing";
  return "Working…";
}

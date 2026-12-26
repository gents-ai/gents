import type { SessionSummary } from "@source-inc/gents-desktop-client";

export type SessionTask = {
  lead: "From task" | "Started by";
  name: string;
  how: string | null;
  label: string;
  /** null when its node no longer lists the task, so there is nothing to open */
  task: { nodeDid: string; taskId: string } | null;
};

const HOW = new Map([
  ["schedule", "on a schedule"],
  ["event", "by an event"],
  ["manual", "by hand"],
  ["goal", "by a goal"],
]);

export function sessionTask(
  summary: SessionSummary,
  inherited: boolean,
): SessionTask | null {
  const origin = summary.taskOrigin ?? null;
  if (!origin && !summary.taskId) return null;
  const lead = inherited ? "From task" : "Started by";
  const name = origin?.taskName ?? summary.taskName ?? "a task";
  const how = (summary.triggerKind && HOW.get(summary.triggerKind)) || null;
  return {
    lead,
    name,
    how,
    label: `${lead} ${name}${how ? ` · ${how}` : ""}`,
    task: origin && { nodeDid: origin.nodeDid, taskId: origin.taskId },
  };
}

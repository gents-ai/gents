import type { RenderedToolCallView } from "@source-inc/gents-desktop-client";

import { stepStatus } from "./tool-summary";

export type GatheredWorker = { key: string; tools: RenderedToolCallView[] };

export function isWorkerStep(tool: RenderedToolCallView) {
  const p = tool.presentation;
  return (
    (p.kind === "agent" &&
      (p.action === "start" || p.action === "message" || p.action === "interrupt")) ||
    (p.kind === "process" && tool.awaitMode === "background")
  );
}

const workerKey = (tool: RenderedToolCallView) => {
  const p = tool.presentation;
  if (p.kind !== "agent" || !isWorkerStep(tool)) return null;
  return p.sessionId ?? p.name ?? null;
};

export function gatherWorkers(
  tools: readonly RenderedToolCallView[],
): ReadonlyMap<string, GatheredWorker> {
  const byWorker = new Map<string, RenderedToolCallView[]>();
  for (const tool of tools) {
    const key = workerKey(tool);
    if (key) byWorker.set(key, [...(byWorker.get(key) ?? []), tool]);
  }
  const byTool = new Map<string, GatheredWorker>();
  for (const [key, its] of byWorker) {
    if (its.length < 2) continue;
    const worker = { key, tools: its };
    for (const tool of its) byTool.set(tool.itemKey, worker);
  }
  return byTool;
}

export function interruptOutcome(tool: RenderedToolCallView) {
  switch (stepStatus(tool)) {
    case "done":
      return { tone: "stopped", verb: "Interrupted" } as const;
    case "running":
      return { tone: "running", verb: "Stopping" } as const;
    case "pending":
      return {
        tone: "unknown",
        verb: "Stop status unknown for",
        story: "stop status unknown",
      } as const;
  }
  return { tone: "failed", verb: "Couldn’t stop" } as const;
}

const VERB: Record<string, string> = {
  start: "started",
  message: "messaged",
};

export function workerStory(tools: readonly RenderedToolCallView[]): string {
  const counts = new Map<string, number>();
  for (const tool of tools) {
    const p = tool.presentation;
    if (p.kind !== "agent") continue;
    const stop = p.action === "interrupt" ? interruptOutcome(tool) : null;
    const verb = stop
      ? (stop.story ?? stop.verb.toLowerCase())
      : (VERB[p.action] ?? p.action);
    counts.set(verb, (counts.get(verb) ?? 0) + 1);
  }
  return [...counts].map(([verb, n]) => (n > 1 ? `${verb} ×${n}` : verb)).join(" · ");
}

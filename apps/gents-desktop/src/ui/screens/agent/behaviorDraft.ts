import type { NodeView } from "../../../hooks/fleetStore";
import type { AgentContext, AgentView } from "@source-inc/gents-desktop-client";
import { defaultAgentOf } from "@/lib/agents";

export const DUPLICATE = "new:duplicate";

export const EMPTY = "new:empty";

export const isNew = (choice: string) => choice === DUPLICATE || choice === EMPTY;

export type Draft = {
  displayName: string;
  description: string;
  tags: string[];
  contextChoice: string;
  contextName: string;
  copiedFrom: string;
  systemPrompt: string;
  toolsId: string;
  compactionId: string;
  skillIds: string[];
  inferenceProfileId: string;
  requestWorkers: string;
  waitCap: string;
};

export type SaveIntent = { copy?: boolean };

export const contextFields = (c: AgentContext | null) => ({
  systemPrompt: c?.system_prompt ?? "",
  toolsId: c?.tools_id ?? "",
  compactionId: c?.compaction_id ?? "",
  skillIds: c?.skill_ids ?? [],
});

export const nameOf = (c: AgentContext) => c.display_name ?? c.context_id;

export const usersOf = (deployment: NodeView, contextId: string) =>
  deployment.agents.filter((b) => b.contextId === contextId);

export const listNames = (names: string[]) =>
  names.length <= 2 ? names.join(" and ") : `${names[0]} and ${names.length - 1} more`;

export const someNames = (names: string[], shown = 3) =>
  names.length <= shown + 1
    ? names.join(", ")
    : `${names.slice(0, shown).join(", ")} and ${names.length - shown} more`;

const MAX_REQUEST_WORKERS = 256;

function validRequestWorkers(text: string) {
  return (
    /^\d{1,9}$/.test(text) && Number(text) >= 1 && Number(text) <= MAX_REQUEST_WORKERS
  );
}

function validWaitCap(text: string) {
  return /^\d{1,9}$/.test(text) && Number(text) <= MAX_REQUEST_WORKERS;
}

export function freshName(deployment: NodeView, base: string) {
  const taken = new Set(deployment.contexts.map((c) => c.display_name));
  if (!taken.has(base)) return base;
  for (let n = 2; ; n++) if (!taken.has(`${base} ${n}`)) return `${base} ${n}`;
}

export function problems(deployment: NodeView, next: Draft, draft = false) {
  const out: Partial<Record<keyof Draft, string>> = {};
  if (!next.displayName.trim()) out.displayName = "Give the agent a name.";
  if (!next.contextChoice)
    out.contextChoice =
      "Choose a context or start one. Without one the agent has no instructions and no tools.";
  else if (
    !isNew(next.contextChoice) &&
    !deployment.contexts.some((c) => c.context_id === next.contextChoice)
  )
    out.contextChoice = "That context no longer exists. Choose another.";
  if (!draft && isNew(next.contextChoice) && !next.contextName.trim())
    out.contextName = "Name the new context.";
  if (!next.inferenceProfileId)
    out.inferenceProfileId = "Choose the inference profile it runs on.";
  else if (
    !deployment.inferenceProfiles.some((p) => p.profile_id === next.inferenceProfileId)
  )
    out.inferenceProfileId = "That profile no longer exists. Choose another.";
  if (next.requestWorkers.trim() && !validRequestWorkers(next.requestWorkers.trim()))
    out.requestWorkers = "Enter a whole number from 1 to 256.";
  if (next.waitCap.trim() && !validWaitCap(next.waitCap.trim()))
    out.waitCap = "Enter a whole number from 0 to 256.";
  if (next.contextChoice && !out.contextChoice) {
    if (next.toolsId && !deployment.tools.some((t) => t.tools_id === next.toolsId))
      out.toolsId = "That Tools document no longer exists.";
    if (
      next.compactionId &&
      !deployment.compactions.some((c) => c.compaction_id === next.compactionId)
    )
      out.compactionId = "That compaction no longer exists.";
    const unknown = next.skillIds.filter(
      (s) => !deployment.skills.some((k) => k.skillId === s),
    );
    if (unknown.length)
      out.skillIds = `Unknown ${unknown.length === 1 ? "skill" : "skills"}: ${unknown.join(", ")}`;
  }
  return out;
}

export const FIELD_ORDER: [keyof Draft, string][] = [
  ["displayName", "name"],
  ["contextChoice", "context"],
  ["contextName", "context-name"],
  ["toolsId", "tools"],
  ["skillIds", "skills"],
  ["compactionId", "compact"],
  ["inferenceProfileId", "profile"],
  ["requestWorkers", "workers"],
  ["waitCap", "wait-cap"],
];

export function newAgentView(deployment: NodeView): AgentView {
  return {
    agentDid: "",
    creationNonce: "",
    nodeDid: deployment.nodeDid,
    displayName: "",
    description: null,
    contextId: null,
    inferenceProfileId:
      defaultAgentOf(deployment)?.inferenceProfileId ??
      deployment.inferenceProfiles[0]?.profile_id ??
      null,
    enabled: false,
    isDefault: false,
    tags: [],
    requestWorkers: null,
    waitCap: null,
    createdAt: null,
  };
}

export type DraftMode = {
  onSaved: (agentDid: string) => void;
  onCancel: () => void;
};

import type { NodeView } from "../../../hooks/fleetStore";

export type ComposerModel =
  | {
      kind: "model";
      agentDid: string;
      agentName: string;
      model: string;
      effort: string | null;
    }
  | { kind: "none"; agentDid: string; agentName: string };

/** The model and reasoning effort for `agentDid` on `deployment`, "none"
    when the node says the agent has no model, or null when the node tells
    this app nothing it could show. A node whose configuration this app
    can't read may hold a model it can't see, so there an absent model is
    nothing rather than "none". */
export function composerModel(
  deployment: NodeView | null,
  agentDid: string | null,
  configReadable: boolean,
): ComposerModel | null {
  if (!deployment || !agentDid) return null;
  const env = deployment.agentEnvironments.find((e) => e.agentDid === agentDid);
  if (!env) return null;
  const agentName = env.displayName;
  if (env.modelName) {
    return {
      kind: "model",
      agentDid,
      agentName,
      model: env.modelName,
      effort: env.reasoningEffort ?? null,
    };
  }
  return configReadable ? { kind: "none", agentDid, agentName } : null;
}

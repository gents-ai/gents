import type { NodeView } from "../../../hooks/fleetStore";
import { agentOf, backendOf } from "@/lib/agents";
import { effortLabel, effortPhrase } from "@/lib/effort";

export type ComposerModel =
  | {
      kind: "model";
      agentDid: string;
      /** the catalog's name for the model, or its id where the catalog has none */
      name: string;
      /** the chip's label, null when the provider decides */
      effort: string | null;
      /** the popover's sentence for it, which also covers the unset case */
      effortPhrase: string;
      provider: { kind: string | null; endpoint: string | null } | null;
    }
  | { kind: "none"; agentDid: string; agentName: string };

/** The model and reasoning effort for `agentDid` on `deployment`, "none"
    when the node says the agent has no model, or null when the node tells
    this app nothing it could show. A node whose configuration this app
    can't read may hold a model it can't see, so there an absent model is
    nothing rather than "none". The provider and the catalog name need the
    agent's profile, which a chat-only projection leaves out. */
export function composerModel(
  deployment: NodeView | null,
  agentDid: string | null,
  configReadable: boolean,
): ComposerModel | null {
  if (!deployment || !agentDid) return null;
  const env = deployment.agentEnvironments.find((e) => e.agentDid === agentDid);
  if (!env) return null;
  if (!env.modelName) {
    return configReadable
      ? { kind: "none", agentDid, agentName: env.displayName }
      : null;
  }
  const agent = agentOf(deployment, agentDid);
  const backend = agent ? backendOf(deployment, agent) : null;
  const advertised = backend?.advertisedModels.find(
    (model) => model.model_name === env.modelName,
  );
  return {
    kind: "model",
    agentDid,
    name: advertised?.display_name || env.modelName,
    effort: env.reasoningEffort ? effortLabel(env.reasoningEffort) : null,
    effortPhrase: effortPhrase(env.reasoningEffort),
    provider: backend
      ? { kind: backend.providerKind, endpoint: backend.endpoint }
      : null,
  };
}

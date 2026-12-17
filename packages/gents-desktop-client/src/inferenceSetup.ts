import type { DeploymentView } from "./generated/DeploymentView.js";
type NodeView = Pick<
  DeploymentView,
  | "nodeDid"
  | "node"
  | "agents"
  | "agentConfigs"
  | "inferenceProfiles"
  | "inferenceBackends"
>;
import type {
  InferenceDiscoveryResult,
  InferenceModelRecommendation,
  InferenceProviderId,
  NodeExportConfig,
  ReasoningEffort,
} from "./types.js";
import { backendIsConfigured, shouldRebindSetupDefault } from "./firstRun.js";

export type InferenceSetupSettings = {
  contextWindow: string;
  maxOutputTokens: string;
  temperature: string;
  topP: string;
  reasoningEffort: ReasoningEffort | "";
  maxConcurrent: string;
};

export function endpointHost(endpoint: string | null | undefined): string | null {
  const trimmed = endpoint?.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
    return parsed.host || null;
  } catch {
    return null;
  }
}

export function defaultBackendNameForEndpoint(
  endpoint: string | null | undefined,
  fallback = "Local server",
): string {
  return endpointHost(endpoint) ?? fallback;
}

export function backendIdSlug(source: string, fallback: string): string {
  const slug = source
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return slug || fallback;
}

export function defaultInferenceProfileName(
  backendName: string,
  modelName: string,
): string {
  return `${backendName.trim()} · ${modelName.trim()}`;
}

export function resolveSetupBackendIdentity({
  deployment,
  provider,
  oauth,
  accountRef = null,
  discovery,
  backendName,
  purpose = "onboarding",
}: {
  deployment: Pick<NodeView, "inferenceBackends">;
  provider: InferenceProviderId;
  oauth: boolean;
  accountRef?: string | null;
  discovery: InferenceDiscoveryResult;
  backendName?: string;
  purpose?: "onboarding" | "add-backend" | "select-model";
}): {
  backendId: string;
  backendName: string;
  addingExtra: boolean;
  sameConnection: NodeView["inferenceBackends"][number] | undefined;
} {
  const addingBackend = purpose === "add-backend";
  const normalizedEndpoint = (endpoint: string | null) =>
    endpoint?.trim().replace(/\/+$/, "") ?? "";
  const sameConnection = deployment.inferenceBackends.find(
    (backend) =>
      backend.providerKind === discovery.providerKind &&
      (backend.accountRef ?? null) === (oauth ? accountRef : null) &&
      normalizedEndpoint(backend.endpoint) ===
        normalizedEndpoint(discovery.effectiveEndpoint),
  );
  const placeholder = deployment.inferenceBackends.find(
    (backend) => !backendIsConfigured(backend),
  );
  const addingExtra = deployment.inferenceBackends.some(
    (backend) =>
      backendIsConfigured(backend) &&
      backend.backendId !== sameConnection?.backendId,
  );
  const explicitBackendName = backendName?.trim() || "";
  const baseId =
    provider === "local" || explicitBackendName
      ? backendIdSlug(
          explicitBackendName ||
            endpointHost(discovery.effectiveEndpoint) ||
            discovery.backendName,
          provider,
        )
      : provider;
  const backendId =
    (!addingBackend ? sameConnection?.backendId : undefined) ??
    (!addingBackend && !addingExtra ? placeholder?.backendId : undefined) ??
    (() => {
      let candidate: string = baseId;
      let suffix = 2;
      while (
        deployment.inferenceBackends.some(
          (backend) => backend.backendId === candidate,
        )
      ) {
        candidate = `${baseId}-${suffix++}`;
      }
      return candidate;
    })();
  const preservedName = !addingBackend ? sameConnection?.name?.trim() || "" : "";
  const resolvedBackendName =
    explicitBackendName ||
    preservedName ||
    (() => {
      const base = discovery.backendName.trim();
      const taken = new Set(
        deployment.inferenceBackends
          .filter((backend) => backend.backendId !== backendId)
          .map((backend) => (backend.name ?? "").trim().toLowerCase())
          .filter(Boolean),
      );
      let candidate = base;
      let suffix = 2;
      while (taken.has(candidate.toLowerCase())) {
        candidate = `${base} ${suffix++}`;
      }
      return candidate;
    })();
  return {
    backendId,
    backendName: resolvedBackendName,
    addingExtra,
    sameConnection,
  };
}

export function buildInferenceSetupPlan({
  deployment,
  provider,
  apiKey,
  oauth,
  accountRef = null,
  discovery,
  model,
  recommendation,
  settings,
  backendName,
  profileName,
  purpose = "onboarding",
}: {
  deployment: NodeView;
  provider: InferenceProviderId;
  apiKey: string;
  oauth: boolean;
  accountRef?: string | null;
  discovery: InferenceDiscoveryResult;
  model: string;
  recommendation: InferenceModelRecommendation;
  settings: InferenceSetupSettings;
  backendName?: string;
  profileName?: string;
  purpose?: "onboarding" | "add-backend" | "select-model";
}): {
  document: NodeExportConfig;
  profileId: string;
  defaultAgentDid: string | null;
} {
  const addingBackend = purpose === "add-backend";
  const {
    backendId,
    backendName: resolvedBackendName,
    addingExtra,
  } = resolveSetupBackendIdentity({
    deployment,
    provider,
    oauth,
    accountRef,
    discovery,
    backendName,
    purpose,
  });
  const existingProfile =
    deployment.inferenceProfiles.find((row) => row.backend_id === backendId) ??
    (!addingBackend && !addingExtra
      ? deployment.inferenceProfiles[0]
      : undefined);
  const profileId = existingProfile?.profile_id ?? `profile-${backendId}`;
  const samplingId =
    recommendation.temperature || recommendation.topP
      ? (existingProfile?.sampling_id ?? `${profileId}-sampling`)
      : null;
  const defaultAgentDid = deployment.node.defaultAgentDid;
  if (!defaultAgentDid && !addingBackend) {
    throw new Error("The node has no default agent to activate for Setup");
  }
  const shouldRebindDefault =
    purpose === "select-model" ||
    shouldRebindSetupDefault(deployment, addingExtra);
  const resolvedProfileName =
    profileName?.trim() ||
    (purpose === "select-model" ? existingProfile?.display_name?.trim() : "") ||
    defaultInferenceProfileName(resolvedBackendName, model);
  const agentConfigs = (addingBackend ? [] : deployment.agentConfigs)
    .filter((agent) =>
      purpose === "select-model"
        ? agent.agent_did === defaultAgentDid
        : !agent.inference_profile_id ||
          (agent.agent_did === defaultAgentDid && shouldRebindDefault),
    )
    .map((agent) => ({
      ...agent,
      inference_profile_id: profileId,
    }));

  return {
    profileId,
    defaultAgentDid,
    document: {
      node: { node_did: deployment.nodeDid },
      inference_backends: [
        {
          node_did: deployment.nodeDid,
          backend_id: backendId,
          name: resolvedBackendName,
          provider_kind: discovery.providerKind,
          openai_wire_api: discovery.openaiWireApi,
          endpoint: discovery.effectiveEndpoint,
          auth: oauth
            ? {
                kind: "node_oauth",
                ...(accountRef ? { account_ref: accountRef } : {}),
              }
            : apiKey.trim()
              ? { kind: "api_key", key: apiKey.trim() }
              : { kind: "unauthenticated" },
          max_concurrent: Number(settings.maxConcurrent),
          max_queue_depth: 100,
          enabled: true,
        },
      ],
      inference_profiles: [
        {
          ...existingProfile,
          node_did: deployment.nodeDid,
          profile_id: profileId,
          display_name: resolvedProfileName,
          backend_id: backendId,
          model_name: model.trim(),
          reasoning_effort: settings.reasoningEffort || null,
          context_window: recommendation.contextWindow
            ? Number(settings.contextWindow)
            : null,
          max_output_tokens: recommendation.maxOutputTokens
            ? Number(settings.maxOutputTokens)
            : null,
          sampling_id: samplingId,
        },
      ],
      ...(samplingId
        ? {
            inference_sampling: [
              {
                node_did: deployment.nodeDid,
                sampling_id: samplingId,
                display_name: `${resolvedBackendName} recommended sampling`,
                temperature: recommendation.temperature
                  ? Number(settings.temperature)
                  : null,
                top_p: recommendation.topP ? Number(settings.topP) : null,
              },
            ],
          }
        : {}),
      ...(agentConfigs.length ? { agents: agentConfigs } : {}),
    },
  };
}

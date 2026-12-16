import { describe, expect, it } from "vitest";
import type {
  InferenceDiscoveryResult,
  InferenceModelRecommendation,
} from "@source-inc/gents-desktop-client";
import {
  initialSetupForm,
  resolveSetupBackendIdentity,
  setupBackendName,
  setupFormReducer,
  setupProfileName,
} from "@source-inc/gents-desktop-client";
import { buildInferenceSetupPlan } from "../src/ui/lib/inferenceSetupPersistence";
import { deployment as fixtureDeployment } from "./config-panel-wiring/fixtures";
import type { BackendProviderKind } from "@source-inc/gents-desktop-client/generated/BackendProviderKind";

const recommendation: InferenceModelRecommendation = {
  defaultsVersion: "2026-09-14.1",
  summary: "Fixture defaults",
  contextWindow: null,
  maxOutputTokens: null,
  temperature: { recommended: 1, min: 0, max: 2, step: 0.05 },
  topP: { recommended: 0.95, min: 0, max: 1, step: 0.05 },
  reasoningEffort: null,
  maxConcurrent: { recommended: 1, min: 1, max: null },
};

const discovery: InferenceDiscoveryResult = {
  requestKey: "1:local",
  contractVersion: 1,
  defaultsVersion: "2026-09-14.1",
  requestedEndpoint: "http://workstation-1:8000/v1",
  effectiveEndpoint: "http://workstation-1:8000/v1",
  backendName: "Local server",
  providerKind: "OpenAiCompatible",
  openaiWireApi: "chat_completions",
  reachable: true,
  models: [],
  failure: null,
  manualEntryAllowed: false,
};

describe("inference setup persistence", () => {
  it("adds a separate backend/profile without replacing existing config or binding agents", () => {
    const deployment = structuredClone(fixtureDeployment);
    const before = structuredClone(deployment);
    const existing = deployment.inferenceBackends[0]!;
    const plan = buildInferenceSetupPlan({
      deployment,
      purpose: "add-backend",
      provider: "local",
      apiKey: "",
      oauth: false,
      discovery: {
        ...discovery,
        providerKind: existing.providerKind as BackendProviderKind,
        effectiveEndpoint: existing.endpoint!,
      },
      model: "new-model",
      profileName: "Workstation",
      recommendation,
      settings: {
        contextWindow: "",
        maxOutputTokens: "",
        temperature: "1",
        topP: "0.95",
        reasoningEffort: "",
        maxConcurrent: "8",
      },
    });
    expect(plan.document.agents).toBeUndefined();
    expect(deployment.inferenceBackends.map((b) => b.backendId)).not.toContain(
      plan.document.inference_backends![0]!.backend_id,
    );
    expect(deployment.inferenceProfiles.map((p) => p.profile_id)).not.toContain(
      plan.profileId,
    );
    expect(plan.document.inference_backends![0]!.max_concurrent).toBe(8);
    expect(plan.document.inference_profiles![0]).toMatchObject({
      display_name: "Workstation",
      model_name: "new-model",
    });
    expect(deployment).toEqual(before);
  });

  it.each([272000, 500000, 872000])(
    "binds Codex and preserves the selected context window %s",
    (contextWindow) => {
      const deployment = structuredClone(fixtureDeployment);
      deployment.inferenceBackends = [
        { ...deployment.inferenceBackends[0]!, enabled: false },
      ];
      deployment.inferenceProfiles = [deployment.inferenceProfiles[0]!];
      const plan = buildInferenceSetupPlan({
        deployment,
        provider: "openai",
        apiKey: "",
        oauth: true,
        discovery: {
          ...discovery,
          providerKind: "ChatGptCodex",
          effectiveEndpoint: "https://chatgpt.com/backend-api/codex",
          openaiWireApi: "responses",
        },
        model: "gpt-5.6-sol",
        recommendation: {
          ...recommendation,
          temperature: null,
          topP: null,
          contextWindow: { recommended: 272000, min: 1, max: 872000 },
          reasoningEffort: {
            recommended: "medium",
            choices: ["low", "medium", "high"],
          },
        },
        settings: {
          contextWindow: String(contextWindow),
          maxOutputTokens: "",
          temperature: "",
          topP: "",
          reasoningEffort: "high",
          maxConcurrent: "1",
        },
      });
      const backend = plan.document.inference_backends![0]!;
      const profile = plan.document.inference_profiles![0]!;
      expect(backend).toMatchObject({
        provider_kind: "ChatGptCodex",
        auth: { kind: "node_oauth" },
        enabled: true,
      });
      expect(profile).toMatchObject({
        backend_id: backend.backend_id,
        model_name: "gpt-5.6-sol",
        context_window: contextWindow,
        reasoning_effort: "high",
        sampling_id: null,
      });
      expect(
        plan.document.agents?.find((row) => row.agent_did === plan.defaultAgentDid)
          ?.inference_profile_id,
      ).toBe(profile.profile_id);
      expect(plan.document.inference_sampling).toBeUndefined();
    },
  );

  it("names the signed-in account on the saved backend, apart from the original's", () => {
    const deployment = structuredClone(fixtureDeployment);
    const original = {
      ...deployment.inferenceBackends[0]!,
      backendId: "claude",
      providerKind: "ClaudeCliSubscription",
      endpoint: "https://api.anthropic.com",
      enabled: true,
      authKind: "node_oauth",
      accountRef: null,
    };
    deployment.inferenceBackends = [original];
    const planFor = (accountRef: string | null) =>
      buildInferenceSetupPlan({
        deployment,
        provider: "anthropic",
        apiKey: "",
        oauth: true,
        accountRef,
        discovery: {
          ...discovery,
          providerKind: "ClaudeCliSubscription",
          effectiveEndpoint: "https://api.anthropic.com",
        },
        model: "claude-sonnet-5-5",
        recommendation,
        settings: {
          contextWindow: "",
          maxOutputTokens: "",
          temperature: "",
          topP: "",
          reasoningEffort: "",
          maxConcurrent: "1",
        },
      }).document.inference_backends![0]!;
    const other = planFor("acct-2");
    expect(other.auth).toEqual({ kind: "node_oauth", account_ref: "acct-2" });
    expect(other.backend_id).not.toBe("claude");
    const same = planFor(null);
    expect(same.auth).toEqual({ kind: "node_oauth" });
    expect(same.backend_id).toBe("claude");
  });

  it("preserves a configured compatible backend when adding another endpoint", () => {
    const deployment = structuredClone(fixtureDeployment);
    deployment.inferenceBackends = [
      {
        ...deployment.inferenceBackends[0]!,
        backendId: "local",
        providerKind: "OpenAiCompatible",
        endpoint: "http://another-server:8000/v1",
        apiKeyConfigured: true,
      },
    ];
    const plan = buildInferenceSetupPlan({
      deployment,
      provider: "local",
      apiKey: "",
      oauth: false,
      discovery,
      model: "GLM-5.3-Flash-NVFP4",
      recommendation,
      settings: {
        contextWindow: "",
        maxOutputTokens: "",
        temperature: "1",
        topP: "0.95",
        reasoningEffort: "",
        maxConcurrent: "1",
      },
    });
    expect(plan.document.inference_backends?.[0]?.backend_id).toBe(
      "workstation-1-8000",
    );
    expect(plan.document.inference_profiles?.[0]?.backend_id).toBe(
      "workstation-1-8000",
    );
    expect(plan.profileId).toBe("profile-workstation-1-8000");
  });

  it("never treats another account reference as the same connection", () => {
    const deployment = structuredClone(fixtureDeployment);
    deployment.inferenceBackends = [
      {
        ...deployment.inferenceBackends[0]!,
        backendId: "claude-2",
        providerKind: "ClaudeCliSubscription",
        endpoint: "claude-cli://subscription",
        authKind: "node_oauth",
        accountRef: "acct-2",
      },
    ];
    const plan = buildInferenceSetupPlan({
      deployment,
      provider: "anthropic",
      apiKey: "",
      oauth: true,
      discovery: {
        ...discovery,
        providerKind: "ClaudeCliSubscription",
        effectiveEndpoint: "claude-cli://subscription",
        openaiWireApi: null,
      },
      model: "claude-sonnet",
      recommendation,
      settings: {
        contextWindow: "",
        maxOutputTokens: "",
        temperature: "1",
        topP: "0.95",
        reasoningEffort: "",
        maxConcurrent: "1",
      },
    });
    expect(plan.document.inference_backends?.[0]?.backend_id).not.toBe("claude-2");
  });

  it("plans backend, exact model defaults, and Setup agent in one document", () => {
    const deployment = structuredClone(fixtureDeployment);
    deployment.inferenceBackends = [
      {
        ...deployment.inferenceBackends[0]!,
        backendId: `${deployment.nodeDid}:backend`,
        apiKeyConfigured: false,
        authKind: null,
        probeStatus: null,
      },
    ];
    deployment.inferenceProfiles = [
      {
        ...deployment.inferenceProfiles[0]!,
        backend_id: `${deployment.nodeDid}:backend`,
      },
    ];
    deployment.agentConfigs = [deployment.agentConfigs[0]!];

    const plan = buildInferenceSetupPlan({
      deployment,
      provider: "local",
      apiKey: "",
      oauth: false,
      discovery,
      model: "GLM-5.3-Flash-NVFP4",
      recommendation,
      settings: {
        contextWindow: "",
        maxOutputTokens: "",
        temperature: "1",
        topP: "0.95",
        reasoningEffort: "",
        maxConcurrent: "1",
      },
    });

    expect(plan.document.inference_backends).toEqual([
      expect.objectContaining({
        endpoint: "http://workstation-1:8000/v1",
        auth: { kind: "unauthenticated" },
      }),
    ]);
    expect(plan.document.inference_profiles).toEqual([
      expect.objectContaining({
        display_name: "Local server · GLM-5.3-Flash-NVFP4",
        model_name: "GLM-5.3-Flash-NVFP4",
      }),
    ]);
    expect(plan.document.inference_sampling).toEqual([
      expect.objectContaining({ temperature: 1, top_p: 0.95 }),
    ]);
    expect(plan.document.agents).toEqual([
      expect.objectContaining({
        agent_did: "default",
        context_id: "context-a",
        inference_profile_id: plan.profileId,
      }),
    ]);
  });
});

it("binds the chosen model to the default agent without changing other agents", () => {
  const deployment = structuredClone(fixtureDeployment);
  deployment.inferenceBackends[0]!.apiKeyConfigured = true;
  deployment.agentConfigs.push({
    ...deployment.agentConfigs[0]!,
    agent_did: "unconfigured-other",
    inference_profile_id: "",
  });
  const original = structuredClone(deployment);
  const plan = buildInferenceSetupPlan({
    deployment,
    purpose: "select-model",
    provider: "local",
    apiKey: "",
    oauth: false,
    discovery,
    model: "chosen-model",
    recommendation,
    settings: {
      contextWindow: "",
      maxOutputTokens: "",
      temperature: "1",
      topP: "0.95",
      reasoningEffort: "",
      maxConcurrent: "1",
    },
  });
  expect(
    plan.document.agents?.find(
      (agent) => agent.agent_did === deployment.node.defaultAgentDid,
    )?.inference_profile_id,
  ).toBe(plan.profileId);
  const others = deployment.agentConfigs.filter(
    (agent) => agent.agent_did !== deployment.node.defaultAgentDid,
  );
  for (const other of others)
    expect(
      plan.document.agents?.some((agent) => agent.agent_did === other.agent_did),
    ).toBe(false);
  expect(deployment).toEqual(original);
});

it("preserves an existing profile name when selecting a different model", () => {
  const deployment = structuredClone(fixtureDeployment);
  deployment.inferenceBackends = [deployment.inferenceBackends[0]!];
  deployment.inferenceProfiles = [deployment.inferenceProfiles[0]!];
  const existing = deployment.inferenceProfiles[0]!;
  const plan = buildInferenceSetupPlan({
    deployment,
    purpose: "select-model",
    provider: "local",
    apiKey: "",
    oauth: false,
    discovery: {
      ...discovery,
      effectiveEndpoint: deployment.inferenceBackends[0]!.endpoint!,
    },
    model: "chosen-model",
    recommendation,
    settings: {
      contextWindow: "",
      maxOutputTokens: "",
      temperature: "1",
      topP: "0.95",
      reasoningEffort: "",
      maxConcurrent: "1",
    },
  });
  expect(plan.profileId).toBe(existing.profile_id);
  expect(plan.document.inference_profiles?.[0]?.display_name).toBe(
    existing.display_name,
  );
  expect(plan.document.inference_backends?.[0]?.name).toBe(
    deployment.inferenceBackends[0]!.name,
  );
});

it("suffixes both backend_id and name when adding a second account for the same provider", () => {
  const deployment = structuredClone(fixtureDeployment);
  deployment.inferenceBackends = [
    {
      ...deployment.inferenceBackends[0]!,
      backendId: "anthropic",
      name: "Anthropic",
      providerKind: "ClaudeCliSubscription",
      endpoint: "https://api.anthropic.com",
      authKind: "node_oauth",
      accountRef: "acct-1",
      enabled: true,
    },
  ];
  const anthropicDiscovery: InferenceDiscoveryResult = {
    ...discovery,
    backendName: "Anthropic",
    providerKind: "ClaudeCliSubscription",
    effectiveEndpoint: "https://api.anthropic.com",
  };
  const defaultName = resolveSetupBackendIdentity({
    deployment,
    purpose: "add-backend",
    provider: "anthropic",
    oauth: true,
    accountRef: "acct-2",
    discovery: anthropicDiscovery,
  }).backendName;
  let form = initialSetupForm("anthropic");
  form = setupFormReducer(form, {
    type: "modelsDiscovered",
    discovery: anthropicDiscovery,
  });
  form = setupFormReducer(form, {
    type: "modelChosen",
    option: {
      advertised: {
        model_name: "claude-sonnet-4-6",
        display_name: null,
        context_window: null,
        max_context_window: null,
        max_output_tokens: null,
        reasoning_efforts: null,
      },
      recommendation,
    },
  });
  expect(setupBackendName(form.model, defaultName)).toBe("Anthropic 2");
  expect(setupProfileName(form.model, defaultName)).toBe(
    "Anthropic 2 · claude-sonnet-4-6",
  );
  const plan = buildInferenceSetupPlan({
    deployment,
    purpose: "add-backend",
    provider: "anthropic",
    apiKey: "",
    oauth: true,
    accountRef: "acct-2",
    discovery: anthropicDiscovery,
    model: "claude-sonnet-4-6",
    profileName: setupProfileName(form.model, defaultName),
    recommendation,
    settings: {
      contextWindow: "",
      maxOutputTokens: "",
      temperature: "",
      topP: "",
      reasoningEffort: "",
      maxConcurrent: "1",
    },
  });
  expect(plan.document.inference_backends?.[0]).toMatchObject({
    backend_id: "anthropic-2",
    name: "Anthropic 2",
  });
  expect(plan.document.inference_profiles?.[0]).toMatchObject({
    profile_id: "profile-anthropic-2",
    display_name: "Anthropic 2 · claude-sonnet-4-6",
  });
});

it("preserves a renamed backend's custom name when re-running setup without editing the name", () => {
  const deployment = structuredClone(fixtureDeployment);
  deployment.inferenceBackends = [
    {
      ...deployment.inferenceBackends[0]!,
      backendId: "opencode-go",
      name: "My Custom OpenCode",
      providerKind: "OpenAiCompatible",
      endpoint: "https://opencode.example.com/v1",
      enabled: true,
    },
  ];
  const plan = buildInferenceSetupPlan({
    deployment,
    purpose: "onboarding",
    provider: "local",
    apiKey: "",
    oauth: false,
    discovery: {
      ...discovery,
      backendName: "opencode.example.com",
      providerKind: "OpenAiCompatible",
      effectiveEndpoint: "https://opencode.example.com/v1",
    },
    model: "glm-5.4",
    recommendation,
    settings: {
      contextWindow: "",
      maxOutputTokens: "",
      temperature: "",
      topP: "",
      reasoningEffort: "",
      maxConcurrent: "1",
    },
  });
  expect(plan.document.inference_backends?.[0]).toMatchObject({
    backend_id: "opencode-go",
    name: "My Custom OpenCode",
  });
});

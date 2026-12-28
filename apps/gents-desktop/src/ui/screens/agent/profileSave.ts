import type {
  InferenceExecution,
  InferenceModelRecommendation,
  InferenceProfile,
  InferenceSampling,
} from "@source-inc/gents-desktop-client";

import type { NodeView } from "../../../hooks/fleetStore";
import type { ShellActions } from "@/../hooks/shellActions";
import { str } from "./draft";
import { profileNumbers, type ProfileContext, type ProfileDraft } from "./profileDraft";
import {
  recommendedInferenceSettings,
  validateInferenceSettings,
  type InferenceSettingsDraft,
} from "../inference/InferenceModelControls";

export function settingsForDraft(
  recommendation: InferenceModelRecommendation,
  draft: {
    contextWindow: string;
    maxOutputTokens: string;
    temperature: string;
    topP: string;
    reasoningEffort: string;
  },
  maxConcurrent: number | null | undefined,
  edited: ReadonlySet<keyof InferenceSettingsDraft> = new Set(),
): InferenceSettingsDraft {
  const defaults = recommendedInferenceSettings(recommendation);
  return {
    ...defaults,
    contextWindow: edited.has("contextWindow")
      ? draft.contextWindow
      : draft.contextWindow || defaults.contextWindow,
    maxOutputTokens: edited.has("maxOutputTokens")
      ? draft.maxOutputTokens
      : draft.maxOutputTokens || defaults.maxOutputTokens,
    temperature: edited.has("temperature")
      ? draft.temperature
      : draft.temperature || defaults.temperature,
    topP: edited.has("topP") ? draft.topP : draft.topP || defaults.topP,
    reasoningEffort: edited.has("reasoningEffort")
      ? (draft.reasoningEffort as InferenceSettingsDraft["reasoningEffort"])
      : (draft.reasoningEffort as InferenceSettingsDraft["reasoningEffort"]) ||
        defaults.reasoningEffort,
    maxConcurrent: str(maxConcurrent) || defaults.maxConcurrent,
  };
}

export async function writeProfileDraft({
  changeConfig,
  deployment,
  profile,
  next,
  recommendation,
  recommendationError,
  editedModelFields,
  profileContext,
}: {
  changeConfig: ShellActions["changeConfig"];
  deployment: NodeView;
  profile: InferenceProfile;
  next: ProfileDraft;
  recommendation: InferenceModelRecommendation | null;
  recommendationError: string | null;
  editedModelFields: ReadonlySet<keyof InferenceSettingsDraft>;
  profileContext: (draft: ProfileDraft) => ProfileContext;
}) {
  if (!recommendation)
    throw new Error(
      recommendationError ?? "Wait for model-aware settings before saving",
    );
  const selected = deployment.inferenceBackends.find(
    (backend) => backend.backendId === next.backendId,
  );
  const effectiveSettings = settingsForDraft(
    recommendation,
    next,
    selected?.maxConcurrent,
    editedModelFields,
  );
  const validationError = validateInferenceSettings(recommendation, effectiveSettings);
  if (validationError) throw new Error(validationError);
  const hasSamplingValues = [
    next.temperature,
    next.topP,
    next.topK,
    next.seed,
    next.minP,
    next.frequencyPenalty,
    next.presencePenalty,
    next.repetitionPenalty,
  ].some((value) => value.trim());
  const effectiveSamplingId =
    next.samplingId.trim() ||
    (hasSamplingValues ? `${profile.profile_id}-sampling` : "");
  const {
    contextWindow,
    maxOutputTokens,
    temperature,
    topP,
    topK,
    seed,
    minP,
    frequencyPenalty,
    presencePenalty,
    repetitionPenalty,
    maxTurns,
    maxTotalTokens,
    maxInvalidToolCalls,
    repeatedToolFailureLimit,
    maxRequestRetries,
    streamBatchMs,
    streamLivenessSecs,
    providerIdleSecs,
    titleTimeoutSecs,
    deadlineSecs,
  } = profileNumbers(next, profileContext(next));
  const sampling = deployment.inferenceSampling.find(
    (row) => row.sampling_id === effectiveSamplingId,
  );
  const execution = deployment.inferenceExecution.find(
    (row) => row.execution_id === next.executionId.trim(),
  );
  const nextProfile: InferenceProfile = {
    ...profile,
    display_name: next.displayName.trim() || null,
    description: next.description.trim() || null,
    backend_id: next.backendId,
    model_name: next.modelName.trim(),
    reasoning_effort: (next.reasoningEffort || null) as NonNullable<
      InferenceProfile["reasoning_effort"]
    > | null,
    context_window: contextWindow,
    max_output_tokens: maxOutputTokens,
    sampling_id: effectiveSamplingId || null,
    execution_id: next.executionId.trim() || null,
    tags: next.tags.length ? next.tags : null,
  };
  const nextSampling: InferenceSampling | null = effectiveSamplingId
    ? {
        ...sampling,
        node_did: deployment.nodeDid,
        sampling_id: effectiveSamplingId,
        temperature,
        top_p: topP,
        top_k: topK,
        seed,
        min_p: minP,
        frequency_penalty: frequencyPenalty,
        presence_penalty: presencePenalty,
        repetition_penalty: repetitionPenalty,
      }
    : null;
  const nextExecution: InferenceExecution | null = next.executionId.trim()
    ? {
        ...execution,
        node_did: deployment.nodeDid,
        execution_id: next.executionId.trim(),
        max_turns: maxTurns,
        max_total_tokens: maxTotalTokens,
        max_invalid_tool_calls: maxInvalidToolCalls,
        repeated_tool_failure_limit: repeatedToolFailureLimit,
        max_request_retries: maxRequestRetries,
        stream_batch_ms: streamBatchMs,
        stream_liveness_timeout_secs: streamLivenessSecs,
        provider_idle_timeout_secs: providerIdleSecs,
        title_timeout_secs: titleTimeoutSecs,
        deadline_duration_secs: deadlineSecs,
        retry_policy_id: next.retryPolicyId.trim() || null,
      }
    : null;
  await changeConfig("applyConfigComponents", {
    document: {
      node: { node_did: deployment.nodeDid },
      inference_profiles: [nextProfile],
      ...(nextSampling ? { inference_sampling: [nextSampling] } : {}),
      ...(nextExecution ? { inference_execution: [nextExecution] } : {}),
    },
  });
}

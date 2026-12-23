import type { Dispatch, SetStateAction } from "react";
import type { InferenceProfile } from "@source-inc/gents-desktop-client";
import { NumberRow, TextRow } from "./editors";
import type { DraftState, Problems } from "./draft";
import {
  PROFILE_NUMBERS,
  type ExecutionField,
  type ProfileDraft,
} from "./profileDraft";
import { Group } from "./rows";

export function ProfileExecution({
  profile,
  d,
  id,
  problems,
  executionDefaults,
  executionDefaultsError,
  editedExecution,
  setEditedExecution,
}: {
  profile: InferenceProfile;
  d: DraftState<ProfileDraft>;
  id: (f: string) => string;
  problems: Problems<ProfileDraft>;
  executionDefaults: Record<string, number | null | undefined>;
  executionDefaultsError: string | null;
  editedExecution: Set<string>;
  setEditedExecution: Dispatch<SetStateAction<Set<string>>>;
}) {
  const executionDefault = (key: string) =>
    executionDefaults[key] == null ? "Unlimited" : String(executionDefaults[key]);
  const setExecution = (key: ExecutionField, value: string) => {
    setEditedExecution((keys) => new Set(keys).add(key));
    if (value && !d.draft.executionId)
      d.set("executionId", `${profile.profile_id}-execution`);
    d.set(key, value);
  };
  const executionRow = (field: ExecutionField, rowId: string, description?: string) => (
    <NumberRow
      id={id(rowId)}
      label={PROFILE_NUMBERS[field].label}
      description={description}
      error={problems[field]}
      value={
        editedExecution.has(field)
          ? d.draft[field]
          : d.draft[field] ||
            (executionDefaults[field] == null ? "" : String(executionDefaults[field]))
      }
      onChange={(v) => setExecution(field, v)}
    />
  );
  return (
    <Group title="Execution">
      {executionDefaultsError && (
        <p role="alert" className="px-4 py-3 text-sm text-destructive">
          Couldn’t read the runtime’s execution defaults: {executionDefaultsError}
        </p>
      )}
      <TextRow
        id={id("execution")}
        label="Execution document ID"
        description="Reuse an existing ID or enter a new one for these limits."
        value={d.draft.executionId}
        error={problems.executionId}
        placeholder="Created when limits are customized"
        onChange={(v) => d.set("executionId", v)}
        mono
      />
      {executionRow("maxTurns", "max-turns")}
      <NumberRow
        id={id("max-total")}
        label={PROFILE_NUMBERS.maxTotalTokens.label}
        error={problems.maxTotalTokens}
        value={d.draft.maxTotalTokens}
        placeholder={executionDefault("maxTotalTokens")}
        onChange={(v) => setExecution("maxTotalTokens", v)}
      />
      {executionRow("maxInvalidToolCalls", "max-invalid-tool-calls")}
      {executionRow("repeatedToolFailureLimit", "repeated-tool-failure-limit")}
      {executionRow("maxRequestRetries", "max-request-retries")}
      {executionRow("streamBatchMs", "batch")}
      {executionRow(
        "streamLivenessSecs",
        "liveness",
        "Execution ownership expires if the runtime cannot renew this lease.",
      )}
      {executionRow(
        "providerIdleSecs",
        "provider-idle",
        "Limits silence while opening or reading a single provider stream.",
      )}
      {executionRow("titleTimeoutSecs", "title-timeout")}
      {executionRow(
        "deadlineSecs",
        "deadline",
        "Default wall-clock budget for a request. An explicit request deadline takes precedence.",
      )}
      <TextRow
        id={id("retry")}
        label="Retry policy ID"
        value={d.draft.retryPolicyId}
        placeholder="Runtime default"
        onChange={(v) => d.set("retryPolicyId", v)}
        mono
      />
    </Group>
  );
}

import type { NodeView } from "@/hooks/fleetStore";
import { useState } from "react";
import { deleteBlocker } from "./dependents";
import type {
  ProviderAccountView,
  InferenceProfile,
} from "@source-inc/gents-desktop-client";
import { DraftActions, NumberRow, TagsRow } from "./editors";
import { profileBackend } from "./ProviderAccounts";
import { useAccounts, useSetupCatalog } from "@/ui/hooks/useProviders";
import { BackendSheet } from "./BackendSheet";
import type { InferenceBackendView } from "@source-inc/gents-desktop-client";
import { SetupScreen } from "@/ui/screens/setup/SetupScreen";
import { newId, useDraft } from "./draft";
import {
  PROFILE_NUMBERS,
  profileDraftFrom,
  profileProblems,
  type ProfileContext,
  type ProfileDraft,
} from "./profileDraft";
import { DeleteButton } from "./ListDetail";
import { Group } from "./rows";
import {
  InferenceModelControls,
  recommendedInferenceSettings,
  type InferenceSettingsDraft,
} from "@/ui/screens/inference/InferenceModelControls";
import { useApp } from "@/ui/app/AppContext";
import { useModelRecommendation } from "./useModelRecommendation";
import { ProfileExecution } from "./ProfileExecution";
import { ProfileModel } from "./ProfileModel";
import { settingsForDraft, writeProfileDraft } from "./profileSave";
import { tagsInUse } from "./tags";

export function newProfileDocument(
  deployment: NodeView,
  backendId?: string,
  accounts: readonly ProviderAccountView[] = [],
): InferenceProfile {
  const backends = deployment.inferenceBackends;
  const usable = (b: InferenceBackendView) => profileBackend(accounts, b).usable;
  const asked = backends.find((b) => b.backendId === backendId && usable(b));
  const start =
    asked ?? backends.find((b) => b.models.length > 0 && usable(b)) ?? backends[0];
  const provider =
    start && !asked ? profileBackend(accounts, start).provider : undefined;
  const first = accounts.find(
    (a) => a.provider === provider && a.enabled && !a.pendingSave,
  );
  const backend =
    (first &&
      backends.find(
        (b) => profileBackend(accounts, b).account?.credentialId === first.credentialId,
      )) ||
    start;
  return {
    node_did: deployment.nodeDid,
    profile_id: newId("profile"),
    display_name: "",
    backend_id: backend?.backendId ?? "",
    model_name: backend?.models[0] ?? "",
  };
}

export function ProfileEditor({
  deployment,
  profile,
  embedded = false,
  draft: draftMode,
}: {
  deployment: NodeView;
  embedded?: boolean;
  profile: InferenceProfile;
  draft?: { onSaved: (profileId: string) => void; onCancel: () => void };
}) {
  const {
    actions: { changeConfig, getInferenceBackendRecommendation },
  } = useApp();
  const base = {
    name: "agent" as const,
    nodeDid: deployment.nodeDid,
    section: "profiles",
  };
  const saved = profileDraftFrom(profile, deployment);
  const [customize, setCustomize] = useState(false);
  const [editedModelFields, setEditedModelFields] = useState<
    Set<keyof InferenceSettingsDraft>
  >(new Set());
  const advertisedMaxContext = (backendId: string, modelName: string) =>
    deployment.inferenceBackends
      .find((backend) => backend.backendId === backendId)
      ?.advertisedModels?.find((model) => model.model_name === modelName.trim())
      ?.max_context_window ?? undefined;
  const { accounts } = useAccounts(deployment.nodeDid);
  const d = useDraft(
    saved,
    (next) =>
      writeProfileDraft({
        changeConfig,
        deployment,
        profile,
        next,
        recommendation,
        recommendationError,
        editedModelFields,
        profileContext,
      }),
    { isNew: draftMode !== undefined },
  );
  const { catalog, error: executionDefaultsError } = useSetupCatalog();
  const executionDefaults: Record<string, number | null | undefined> =
    catalog?.executionDefaults ?? {};
  const [editedExecution, setEditedExecution] = useState<Set<string>>(new Set());
  const selectedBackend = deployment.inferenceBackends.find(
    (entry) => entry.backendId === d.draft.backendId,
  );
  const advertisedModel = selectedBackend?.advertisedModels?.find(
    (entry) => entry.model_name === d.draft.modelName.trim(),
  );
  const {
    recommendation,
    error: recommendationError,
    choose,
  } = useModelRecommendation({
    recommend: getInferenceBackendRecommendation,
    backendId: d.draft.backendId,
    modelName: d.draft.modelName,
    backend: selectedBackend,
    advertised: advertisedModel,
    onChosen: (next) => {
      const defaults = recommendedInferenceSettings(next);
      d.set("contextWindow", defaults.contextWindow);
      d.set("maxOutputTokens", defaults.maxOutputTokens);
      d.set("temperature", defaults.temperature);
      d.set("topP", defaults.topP);
      d.set(
        "reasoningEffort",
        defaults.reasoningEffort as typeof d.draft.reasoningEffort,
      );
      if ((defaults.temperature || defaults.topP) && !d.draft.samplingId)
        d.set("samplingId", `${profile.profile_id}-sampling`);
    },
  });
  const profileContext = (draft: ProfileDraft): ProfileContext => ({
    deployment,
    contextMax: recommendation?.contextWindow
      ? undefined
      : advertisedMaxContext(draft.backendId, draft.modelName),
    limitsShown: {
      contextWindow: Boolean(recommendation && !recommendation.contextWindow),
      maxOutputTokens: Boolean(recommendation && !recommendation.maxOutputTokens),
    },
  });
  const problems = profileProblems(d.draft, profileContext(d.draft));
  const beginModelSelection = (backendId: string, modelName: string) => {
    if (
      backendId === d.draft.backendId &&
      modelName.trim() === d.draft.modelName.trim()
    )
      return;
    choose(backendId, modelName);
    setEditedModelFields(new Set());
  };
  const updateGuided = (next: InferenceSettingsDraft) => {
    if (guided) {
      setEditedModelFields((fields) => {
        const changed = new Set(fields);
        for (const key of [
          "contextWindow",
          "maxOutputTokens",
          "temperature",
          "topP",
          "reasoningEffort",
        ] as const) {
          if (next[key] !== guided[key]) changed.add(key);
        }
        return changed;
      });
    }
    d.set("contextWindow", next.contextWindow);
    d.set("maxOutputTokens", next.maxOutputTokens);
    d.set("temperature", next.temperature);
    d.set("topP", next.topP);
    d.set("reasoningEffort", next.reasoningEffort as typeof d.draft.reasoningEffort);
    if ((next.temperature || next.topP) && !d.draft.samplingId) {
      d.set("samplingId", `${profile.profile_id}-sampling`);
    }
  };
  const guided = recommendation
    ? settingsForDraft(
        recommendation,
        d.draft,
        selectedBackend?.maxConcurrent,
        editedModelFields,
      )
    : null;
  const id = (f: string) => `${profile.profile_id}-${f}`;
  const [besideBackend, setBesideBackend] = useState<string | null>(null);
  const [addingBackend, setAddingBackend] = useState<
    ((id: string | null) => void) | null
  >(null);
  if (addingBackend) {
    const before = new Set(deployment.inferenceBackends.map((b) => b.backendId));
    return (
      <SetupScreen
        initialStep="inference"
        purpose="add-backend"
        nodeDid={deployment.nodeDid}
        onCancel={() => {
          addingBackend(null);
          setAddingBackend(null);
        }}
        onDone={(snapshot) => {
          const added = (snapshot.client?.deployments ?? [])
            .find((x) => x.nodeDid === deployment.nodeDid)
            ?.inferenceBackends.find((b) => !before.has(b.backendId));
          addingBackend(added?.backendId ?? null);
          setAddingBackend(null);
        }}
      />
    );
  }
  return (
    <>
      <BackendSheet
        deployment={deployment}
        backendId={besideBackend}
        onClose={() => setBesideBackend(null)}
      />
      {!embedded && (
        <header className="mb-6">
          <h2 className="font-heading text-lg text-heading">
            {profile.display_name ?? profile.profile_id}
          </h2>
          <p className="mt-1 text-sm text-muted-foreground">
            {modelSentence(deployment, profile)}
          </p>
        </header>
      )}
      <ProfileModel
        deployment={deployment}
        profile={profile}
        base={base}
        draftMode={draftMode !== undefined}
        d={d}
        id={id}
        problems={problems}
        accounts={accounts}
        beginModelSelection={beginModelSelection}
        setAddingBackend={setAddingBackend}
        setBesideBackend={setBesideBackend}
      />
      {recommendation && guided ? (
        <Group title="Model-aware defaults">
          <div className="px-5 py-4">
            <InferenceModelControls
              recommendation={recommendation}
              value={guided}
              onChange={updateGuided}
              expanded={customize}
              onExpandedChange={setCustomize}
              includeConcurrency={false}
              alwaysExpanded
            />
          </div>
          {!recommendation.contextWindow && (
            <NumberRow
              id={id("context-window")}
              label={PROFILE_NUMBERS.contextWindow.label}
              error={problems.contextWindow}
              description={
                advertisedModel?.max_context_window
                  ? `Tokens per request, up to ${advertisedModel.max_context_window.toLocaleString()}. Empty uses the runtime default.`
                  : "Tokens the model accepts per request. Empty uses the runtime default."
              }
              value={d.draft.contextWindow}
              onChange={(v) => d.set("contextWindow", v)}
            />
          )}
          {!recommendation.maxOutputTokens && (
            <NumberRow
              id={id("max-output")}
              label={PROFILE_NUMBERS.maxOutputTokens.label}
              error={problems.maxOutputTokens}
              description="Empty uses the runtime default."
              value={d.draft.maxOutputTokens}
              onChange={(v) => d.set("maxOutputTokens", v)}
            />
          )}
        </Group>
      ) : null}
      {recommendationError ? (
        <p role="alert" className="mb-4 text-sm text-destructive">
          {recommendationError}
        </p>
      ) : null}
      <ProfileExecution
        profile={profile}
        d={d}
        id={id}
        problems={problems}
        executionDefaults={executionDefaults}
        executionDefaultsError={executionDefaultsError}
        editedExecution={editedExecution}
        setEditedExecution={setEditedExecution}
      />
      <Group title="Metadata">
        <TagsRow
          id={id("tags")}
          label="Tags"
          value={d.draft.tags}
          onChange={(v) => d.set("tags", v)}
          suggestions={tagsInUse(deployment)}
        />
      </Group>
      <DraftActions
        draft={d}
        problems={problems}
        fields={{
          backendId: id("backend"),
          modelName: id("model"),
          contextWindow: id("context-window"),
          maxOutputTokens: id("max-output"),
          executionId: id("execution"),
          maxTurns: id("max-turns"),
          maxTotalTokens: id("max-total"),
          maxInvalidToolCalls: id("max-invalid-tool-calls"),
          repeatedToolFailureLimit: id("repeated-tool-failure-limit"),
          maxRequestRetries: id("max-request-retries"),
          streamBatchMs: id("batch"),
          streamLivenessSecs: id("liveness"),
          providerIdleSecs: id("provider-idle"),
          titleTimeoutSecs: id("title-timeout"),
          deadlineSecs: id("deadline"),
        }}
        saveLabel={draftMode ? "Create" : undefined}
        onSave={() =>
          draftMode
            ? void d.save().then((ok) => ok && draftMode.onSaved(profile.profile_id))
            : d.save()
        }
        onCancel={() => {
          if (draftMode) {
            draftMode.onCancel();
            return;
          }
          setEditedExecution(new Set());
          setEditedModelFields(new Set());
          d.reset();
        }}
      />
      {!embedded && !draftMode && (
        <DeleteButton
          label={profile.display_name ?? profile.profile_id}
          blocked={deleteBlocker(deployment, "profile", profile.profile_id)}
          base={base}
          onDelete={() =>
            changeConfig("deleteInferenceProfileConfig", {
              profileId: profile.profile_id,
              nodeDid: deployment.nodeDid,
            })
          }
        />
      )}
    </>
  );
}

export function modelSentence(deployment: NodeView, p: InferenceProfile) {
  const backend = deployment.inferenceBackends.find(
    (b) => b.backendId === p.backend_id,
  );
  const users = deployment.agents.filter(
    (b) => b.inferenceProfileId === p.profile_id,
  ).length;
  return [
    p.model_name,
    `via ${backend?.name ?? p.backend_id}`,
    users ? `${users} ${users === 1 ? "agent" : "agents"}` : null,
  ]
    .filter(Boolean)
    .join(" · ");
}

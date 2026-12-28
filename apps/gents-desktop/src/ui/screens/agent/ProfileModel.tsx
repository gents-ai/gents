import type { Dispatch, SetStateAction } from "react";
import type {
  InferenceProfile,
  ProviderAccountView,
} from "@source-inc/gents-desktop-client";
import type { NodeView } from "../../../hooks/fleetStore";
import { href, type Route } from "@/lib/router";
import { AreaRow, ChoiceRow, FactRow, RefRow, TextRow } from "./editors";
import { profileBackend } from "./ProviderAccounts";
import type { DraftState, Problems } from "./draft";
import type { ProfileDraft } from "./profileDraft";
import { packOrigin } from "./ListDetail";
import { Group, NameLinks } from "./rows";
import { Disclosure } from "../../components/Disclosure";

export function ProfileModel({
  deployment,
  profile,
  base,
  draftMode,
  d,
  id,
  problems,
  accounts,
  beginModelSelection,
  setAddingBackend,
  setBesideBackend,
}: {
  deployment: NodeView;
  profile: InferenceProfile;
  base: Extract<Route, { name: "agent" }>;
  draftMode: boolean;
  d: DraftState<ProfileDraft>;
  id: (f: string) => string;
  problems: Problems<ProfileDraft>;
  accounts: readonly ProviderAccountView[];
  beginModelSelection: (backendId: string, modelName: string) => void;
  setAddingBackend: Dispatch<SetStateAction<((id: string | null) => void) | null>>;
  setBesideBackend: (backendId: string | null) => void;
}) {
  const usedBy = deployment.agents.filter(
    (b) => b.inferenceProfileId === profile.profile_id,
  );
  return (
    <Group title="Model">
      {!draftMode && (
        <FactRow label="Profile ID" mono>
          {profile.profile_id}
        </FactRow>
      )}
      <TextRow
        id={id("name")}
        label="Display name"
        value={d.draft.displayName}
        onChange={(v) => d.set("displayName", v)}
      />
      <Disclosure summary="Description" summaryClassName="px-4 py-3">
        <AreaRow
          id={id("description")}
          label="Description"
          value={d.draft.description}
          onChange={(v) => d.set("description", v)}
          rows={2}
        />
      </Disclosure>
      <RefRow
        id={id("backend")}
        label="Backend"
        description="The provider and endpoint the model is served from."
        value={d.draft.backendId}
        error={problems.backendId}
        onChange={(v) => {
          const modelName =
            deployment.inferenceBackends.find((backend) => backend.backendId === v)
              ?.models[0] ?? "";
          beginModelSelection(v, modelName);
          d.set("backendId", v);
          d.set("modelName", modelName);
        }}
        items={deployment.inferenceBackends
          .filter(
            (b) =>
              b.backendId === d.draft.backendId || profileBackend(accounts, b).usable,
          )
          .map((b) => {
            const info = profileBackend(accounts, b);
            return {
              value: b.backendId,
              label: info.label,
              hint: info.hint,
              subtitle: info.subtitle,
              pack: packOrigin(b.tags),
            };
          })}
        createLabel="New backend…"
        onCreate={() =>
          new Promise<string | null>((resolve) => {
            setAddingBackend(() => resolve);
          })
        }
        onOpen={(backendId) => setBesideBackend(backendId)}
      />
      <ChoiceRow
        id={id("model")}
        label="Model"
        value={d.draft.modelName}
        error={problems.modelName}
        onChange={(v) => {
          beginModelSelection(d.draft.backendId, v);
          d.set("modelName", v);
        }}
        items={[
          ...new Set([
            d.draft.modelName,
            ...(deployment.inferenceBackends.find(
              (backend) => backend.backendId === d.draft.backendId,
            )?.models ?? []),
          ]),
        ]
          .filter(Boolean)
          .map((model) => ({ value: model, label: model }))}
      />
      <FactRow label="Used by">
        {usedBy.length ? (
          <NameLinks
            items={usedBy.map((b) => ({
              key: b.agentDid,
              name: b.displayName,
              href: href({ ...base, section: "agents", item: b.agentDid }),
            }))}
          />
        ) : (
          "No agent yet. Pick it under an agent’s Model."
        )}
      </FactRow>
    </Group>
  );
}

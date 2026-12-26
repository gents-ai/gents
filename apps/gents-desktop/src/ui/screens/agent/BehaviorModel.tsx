import type { NodeView } from "../../../hooks/fleetStore";
import { NumberRow, RefRow } from "./editors";
import { profileLabel } from "./automation";
import type { DraftState } from "./draft";
import { packOrigin } from "./ListDetail";
import { Group } from "./rows";
import type { Draft } from "./behaviorDraft";
import type { AgentRefSheetState } from "./BehaviorReferenceSheets";

export function AgentModel({
  deployment,
  d,
  id,
  sheets,
}: {
  deployment: NodeView;
  d: DraftState<Draft>;
  id: (f: string) => string;
  sheets: AgentRefSheetState;
}) {
  const { setNewProfile, setConfigure } = sheets;
  const errors = d.problems;
  return (
    <Group title="Model">
      <RefRow
        id={id("profile")}
        label="Inference profile"
        description="The backend, model and sampling this agent runs on."
        value={d.draft.inferenceProfileId}
        onChange={(v) => d.set("inferenceProfileId", v)}
        none="None"
        error={errors.inferenceProfileId}
        items={deployment.inferenceProfiles.map((p) => ({
          value: p.profile_id,
          label: profileLabel(deployment, p.profile_id),
          pack: packOrigin(p.tags),
        }))}
        createLabel="New profile…"
        onCreate={() =>
          new Promise<string | null>((resolve) => {
            setNewProfile(() => resolve);
          })
        }
        onOpen={(profileId) => setConfigure({ kind: "profile", id: profileId })}
      />
      <NumberRow
        id={id("workers")}
        label="Request workers"
        description="Requests this agent works on at once per level, 1 to 256."
        value={d.draft.requestWorkers}
        onChange={(v) => d.set("requestWorkers", v)}
        error={errors.requestWorkers}
        placeholder="Default (16)"
      />
      <NumberRow
        id={id("wait-cap")}
        label="Wait cap"
        description="Requests of one level that may wait with their worker given back, 0 to 256."
        value={d.draft.waitCap}
        onChange={(v) => d.set("waitCap", v)}
        error={errors.waitCap}
        placeholder="Default (the workers)"
      />
    </Group>
  );
}

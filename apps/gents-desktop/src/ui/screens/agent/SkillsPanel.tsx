import { useHomeDid } from "@/ui/hooks/useClient";
import { isLocalNode } from "@/ui/lib/firstRun";
import type { NodeView } from "@/hooks/fleetStore";
import { deleteBlocker } from "./dependents";
import type { SkillView } from "@source-inc/gents-desktop-client";
import {
  AreaRow,
  DraftActions,
  FactRow,
  MarkdownRow,
  TextRow,
  TagsRow,
  PathRow,
} from "./editors";
import { DeleteButton, packOrigin } from "./ListDetail";
import { newId, problemOf, useDraft } from "./draft";
import { CrudPanel, sectionRoute, type ItemDraft } from "./CrudPanel";
import { Group, Unfold } from "./rows";
import { RowMenu } from "./RowMenu";
import { usersOf } from "./behaviorDraft";
import { useApp } from "@/ui/app/AppContext";
import { href } from "@/ui/lib/router";
import { cn } from "@gents/ui/lib/utils";
import { Badge } from "@gents/ui/components/badge";
import { Button } from "@gents/ui/components/button";
import { Switch } from "@gents/ui/components/switch";
import { Pencil } from "lucide-react";
import { Fragment, useState } from "react";
import { SKILL_FILE_TYPES, useSkillFileImport } from "./skillFile";
import { tagsInUse } from "./tags";

export function SkillEditor({
  deployment,
  skill,
  preview,
  draft,
}: {
  deployment: NodeView;
  skill: SkillView;

  draft?: ItemDraft;
  /** a skill a pack would add: the pack it comes from, and where the
      agents that would use it open */
  preview?: { pack: string; agentHref: (agentDid: string) => string };
}) {
  const { changeConfig } = useApp().actions;
  const local = isLocalNode(deployment, useHomeDid());
  const saved = {
    name: skill.name ?? "",
    enabled: skill.enabled ?? true,
    displayName: skill.displayName ?? "",
    description: skill.description ?? "",
    instructions: skill.instructions ?? "",
    sourceDirectory: skill.sourceDirectory ?? "",
    toolRefs: skill.toolRefs,
    interfaceJson: skill.interfaceJson ?? "",
    tags: skill.tags,
  };
  const d = useDraft(
    saved,
    async (next) =>
      changeConfig("saveSkillConfig", {
        document: {
          skill_id: skill.skillId,
          node_did: deployment.nodeDid,
          name: next.name.trim(),
          description: next.description || null,
          instructions: next.instructions,
          source_directory: next.sourceDirectory || null,
          tool_refs: next.toolRefs.length ? next.toolRefs : null,
          display_name: next.displayName || null,
          interface_json: next.interfaceJson || null,
          enabled: next.enabled,
          created_at: skill.createdAt,
          tags: next.tags.length ? next.tags : null,
        },
      }),
    {
      isNew: draft !== undefined,
      problems: (next) => ({
        name: next.name.trim() ? undefined : "Name is required",
        interfaceJson:
          next.interfaceJson.trim() && problemOf(() => JSON.parse(next.interfaceJson))
            ? "Interface JSON must be valid JSON"
            : undefined,
      }),
    },
  );
  const id = (f: string) => `${skill.skillId}-${f}`;
  const [editing, setEditing] = useState(draft !== undefined);
  const skillFile = useSkillFileImport((file) => {
    d.set("instructions", file.instructions);
    if (file.name) d.set("name", file.name);
    if (file.description) d.set("description", file.description);
    if (file.name || file.description) setEditing(true);
  });
  const users = skillUsers(deployment, skill.skillId);
  const pack = preview?.pack ?? packOrigin(skill.tags);
  const title = d.draft.displayName.trim() || d.draft.name.trim() || skill.skillId;
  return (
    <>
      <div className="mb-8 grid gap-1">
        <div className="flex items-start gap-4">
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2">
              <h2
                className={cn(
                  "truncate font-heading text-lg font-medium",
                  d.draft.enabled ? "text-heading" : "text-muted-foreground",
                )}
              >
                {title}
              </h2>
              {!d.draft.enabled && <Badge variant="outline">Disabled</Badge>}
              <Button
                size="xs"
                variant="quiet"
                aria-expanded={editing}
                aria-controls={id("about")}
                onClick={() => setEditing((open) => !open)}
              >
                {editing ? (
                  "Done"
                ) : (
                  <>
                    <Pencil /> Edit
                  </>
                )}
              </Button>
            </div>
            {d.draft.description.trim() && (
              <p className="mt-0.5 text-sm text-foreground/80">{d.draft.description}</p>
            )}
            <p className="mt-2 text-sm text-muted-foreground">
              Used by{" "}
              {users.length ? (
                users.map((agent, i) => (
                  <Fragment key={agent.agentDid}>
                    {i > 0 && ", "}
                    <a
                      href={
                        preview?.agentHref(agent.agentDid) ??
                        href({
                          name: "agent",
                          nodeDid: deployment.nodeDid,
                          section: "agents",
                          item: agent.agentDid,
                        })
                      }
                      className="text-foreground underline-offset-2 hover:underline"
                    >
                      {agent.displayName}
                    </a>
                  </Fragment>
                ))
              ) : (
                <span className="text-foreground">no agent yet</span>
              )}
              {" · From "}
              <span className="text-foreground">{pack ?? "Your own"}</span>
            </p>
          </div>
          {/* switched here, saved with the rest of the form */}
          <label className="flex shrink-0 items-center gap-2.5 text-sm">
            {d.draft.enabled ? "Enabled" : "Disabled"}
            <Switch
              aria-label="Enabled"
              checked={d.draft.enabled}
              onCheckedChange={(v) => d.set("enabled", v)}
            />
          </label>
        </div>
      </div>
      <Unfold open={editing} id={id("about")}>
        <Group title="About">
          <TextRow
            id={id("name")}
            label="Name"
            value={d.draft.name}
            onChange={(v) => d.set("name", v)}
            error={d.problems.name}
          />
          <TextRow
            id={id("display")}
            label="Display name"
            value={d.draft.displayName}
            onChange={(v) => d.set("displayName", v)}
          />
          <AreaRow
            id={id("description")}
            label="Description"
            description="Shown in the skills catalog."
            value={d.draft.description}
            onChange={(v) => d.set("description", v)}
            rows={2}
          />
        </Group>
      </Unfold>
      <Group>
        <MarkdownRow
          id={id("instructions")}
          label="Instructions"
          description="What an agent reads when it loads the skill."
          value={d.draft.instructions}
          onChange={(v) => d.set("instructions", v)}
          empty="No instructions yet."
          clearable
          importFile={{
            accept: SKILL_FILE_TYPES,
            onLoad: skillFile.onLoad,
          }}
        />
      </Group>
      {skillFile.confirm}
      <Group title="Details">
        <FactRow label="Skill ID" description="Cannot be renamed after creation." mono>
          {skill.skillId}
        </FactRow>
        <PathRow
          id={id("sourceDirectory")}
          label="Source directory"
          local={local}
          description="Where the skill's files live."
          value={d.draft.sourceDirectory}
          onChange={(v) => d.set("sourceDirectory", v)}
        />
        <TagsRow
          id={id("tools")}
          label="Tool dependencies"
          description="Intersected with the agent's ceiling."
          value={d.draft.toolRefs}
          onChange={(v) => d.set("toolRefs", v)}
          placeholder="Add a tool"
        />
        <AreaRow
          id={id("interface")}
          label="Interface JSON"
          description="Optional structured interface metadata. Must be valid JSON."
          value={d.draft.interfaceJson}
          onChange={(v) => d.set("interfaceJson", v)}
          error={d.problems.interfaceJson}
          rows={4}
          mono
          stacked
        />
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
        fields={{ name: id("name"), interfaceJson: id("interface") }}
        {...(draft && {
          saveLabel: "Create skill",
          onSave: async () => {
            if (await d.save()) draft.onSaved(skill.skillId);
          },
          onCancel: draft.onCancel,
        })}
      />
      {!draft && (
        <DeleteButton
          label={skill.name ?? skill.skillId}
          blocked={deleteBlocker(deployment, "skill", skill.skillId)}
          base={sectionRoute(deployment.nodeDid, "skills")}
          onDelete={() =>
            changeConfig("deleteSkillConfig", {
              skillId: skill.skillId,
              nodeDid: deployment.nodeDid,
            })
          }
        />
      )}
    </>
  );
}

/** agents whose instructions list the skill */
function skillUsers(deployment: NodeView, skillId: string) {
  return deployment.contexts
    .filter((c) => c.skill_ids?.includes(skillId))
    .flatMap((c) => usersOf(deployment, c.context_id));
}

function skillDocument(deployment: NodeView, s: SkillView) {
  return {
    skill_id: s.skillId,
    node_did: deployment.nodeDid,
    name: s.name ?? undefined,
    description: s.description,
    instructions: s.instructions ?? "",
    source_directory: s.sourceDirectory,
    tool_refs: s.toolRefs.length ? s.toolRefs : null,
    display_name: s.displayName,
    interface_json: s.interfaceJson,
    enabled: s.enabled ?? true,
    created_at: s.createdAt,
    tags: s.tags.length ? s.tags : null,
  };
}

export function SkillsPanel({
  deployment,
  item,
}: {
  deployment: NodeView;
  item?: string;
}) {
  const { changeConfig } = useApp().actions;
  return (
    <CrudPanel
      deployment={deployment}
      section="skills"
      item={item}
      entries={deployment.skills}
      idOf={(s) => s.skillId}
      row={(s, base) => ({
        title: s.displayName ?? s.name ?? s.skillId,
        meta: `${s.toolRefs.length} ${s.toolRefs.length === 1 ? "tool" : "tools"}${s.enabled === false ? " · disabled" : ""}`,
        tags: s.tags,
        trailing: (
          <RowMenu
            name={s.displayName ?? s.name ?? s.skillId}
            base={base}
            id={s.skillId}
            enabled={{
              checked: s.enabled !== false,
              onChange: (enabled) =>
                changeConfig(
                  "saveSkillConfig",
                  {
                    document: { ...skillDocument(deployment, s), enabled },
                  },
                  `turn it ${enabled ? "on" : "off"}`,
                ),
            }}
            onDuplicate={async () => {
              const skill_id = newId("skill");
              await changeConfig("saveSkillConfig", {
                document: {
                  ...skillDocument(deployment, s),
                  skill_id,
                  name: `${s.name ?? s.skillId}-copy`,
                  display_name: `${s.displayName ?? s.name ?? s.skillId} copy`,
                  created_at: null,
                },
              });
              return skill_id;
            }}
            onDelete={() =>
              changeConfig("deleteSkillConfig", {
                skillId: s.skillId,
                nodeDid: deployment.nodeDid,
              })
            }
            blocked={deleteBlocker(deployment, "skill", s.skillId)}
          />
        ),
      })}
      createLabel="New skill"
      empty="No skills yet. A skill is instructions and tool references an agent can load by name."
      back="Skills"
      fresh={() => ({
        skillId: newId("skill"),
        nodeDid: deployment.nodeDid,
        name: null,
        description: null,
        instructions: "",
        sourceDirectory: null,
        toolRefs: [],
        displayName: null,
        interfaceJson: null,
        enabled: false,
        createdAt: null,
        tags: [],
      })}
      editor={(skill, draft) => (
        <SkillEditor deployment={deployment} skill={skill} draft={draft} />
      )}
    />
  );
}

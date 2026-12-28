import type { NodeView } from "@/hooks/fleetStore";
import { useEffect, useState } from "react";
import { deleteBlocker } from "./dependents";
import { ArrowLeft } from "lucide-react";
import type { AgentContext } from "@source-inc/gents-desktop-client";
import { href, type Route } from "@/ui/lib/router";
import {
  AreaRow,
  ChipsRow,
  DraftActions,
  FactRow,
  RefRow,
  TagsRow,
  TextRow,
} from "./editors";
import { ToolsSheet } from "./ToolsSheet";
import { CompactionSheet, compactionInWords } from "./CompactionEditor";
import { EditorSheet } from "./EditorSheet";
import { ToolsEditor } from "./ToolsPanel";
import { toolsInWords, toolsLabel } from "./automation";
import { renameTools } from "./behaviorSave";
import { useDraft } from "./draft";
import { DeleteButton, ListDetail, packOrigin } from "./ListDetail";
import { Group, NameLinks } from "./rows";
import { someNames } from "./behaviorDraft";
import { contextOrigin, forgetContextOrigins } from "./contextOrigin";
import { RowMenu } from "./RowMenu";
import { agentOf } from "@/ui/lib/agents";
import { useApp } from "@/ui/app/AppContext";
import { tagsInUse } from "./tags";

const USERS_SHOWN = 8;

function Editor({
  deployment,
  context,
  after,
}: {
  deployment: NodeView;
  context: AgentContext;
  after?: Route;
}) {
  const { changeConfig } = useApp().actions;
  const base = {
    name: "agent" as const,
    nodeDid: deployment.nodeDid,
    section: "contexts",
  };
  const saved = {
    displayName: context.display_name ?? "",
    description: context.description ?? "",
    systemPrompt: context.system_prompt ?? "",
    toolsId: context.tools_id ?? "",
    compactionId: context.compaction_id ?? "",
    skillIds: context.skill_ids ?? [],
    tags: context.tags ?? [],
  };
  const d = useDraft(
    saved,
    async (next) => {
      const skillIds = next.skillIds;
      await changeConfig("patchConfigComponents", {
        nodeDid: deployment.nodeDid,
        patches: [
          {
            collection: "AgentContext",
            id: context.context_id,
            changes: {
              display_name: next.displayName || null,
              description: next.description || null,
              system_prompt: next.systemPrompt || null,
              tools_id: next.toolsId || null,
              compaction_id: next.compactionId || null,
              skill_ids: skillIds.length ? skillIds : null,
              tags: next.tags.length ? next.tags : null,
            },
          },
        ],
      });
    },
    {
      problems: (next) => {
        const missingSkill = next.skillIds.find(
          (skillId) => !deployment.skills.some((row) => row.skillId === skillId),
        );
        return {
          toolsId:
            next.toolsId &&
            !deployment.tools.some((row) => row.tools_id === next.toolsId)
              ? "Choose an existing Tools document"
              : undefined,
          compactionId:
            next.compactionId &&
            !deployment.compactions.some(
              (row) => row.compaction_id === next.compactionId,
            )
              ? "Choose an existing compaction document"
              : undefined,
          skillIds: missingSkill ? `Unknown skill ID: ${missingSkill}` : undefined,
        };
      },
    },
  );
  const id = (f: string) => `${context.context_id}-${f}`;
  const users = deployment.agents.filter((b) => b.contextId === context.context_id);
  const [newTools, setNewTools] = useState<((id: string | null) => void) | null>(null);
  const [besideTools, setBesideTools] = useState<string | null>(null);
  const besideDoc = deployment.tools.find((t) => t.tools_id === besideTools) ?? null;
  const [newCompaction, setNewCompaction] = useState<
    ((id: string | null) => void) | null
  >(null);
  const [openCompaction, setOpenCompaction] = useState<string | null>(null);
  return (
    <>
      <CompactionSheet
        deployment={deployment}
        creating={newCompaction !== null}
        editing={openCompaction}
        onClose={(created) => {
          newCompaction?.(created);
          setNewCompaction(null);
          setOpenCompaction(null);
        }}
      />
      <ToolsSheet
        deployment={deployment}
        open={newTools !== null}
        onClose={(toolsId) => {
          newTools?.(toolsId);
          setNewTools(null);
        }}
      />
      <EditorSheet
        open={besideDoc !== null}
        onClose={() => setBesideTools(null)}
        title={besideDoc ? toolsLabel(deployment, besideDoc) : "Tools"}
        description={besideDoc ? toolsInWords(besideDoc) : undefined}
        page={
          besideDoc
            ? { ...base, section: "tools", item: besideDoc.tools_id }
            : undefined
        }
      >
        {besideDoc && (
          <ToolsEditor
            key={besideDoc.tools_id}

            deployment={deployment}
            tools={besideDoc}
            embedded
          />
        )}
      </EditorSheet>
      <Group title={context.display_name ?? context.context_id}>
        <FactRow label="Context ID" mono>
          {context.context_id}
        </FactRow>
        <FactRow
          label="Used by"
          description={
            users.length
              ? "Edits here apply to every one of them."
              : "No agent runs with it."
          }
        >
          {users.length ? (
            <NameLinks
              shown={USERS_SHOWN}
              items={users.map((b) => ({
                key: b.agentDid,
                name: b.displayName,
                href: href({ ...base, section: "agents", item: b.agentDid }),
              }))}
            />
          ) : (
            "—"
          )}
        </FactRow>
        <TextRow
          id={id("name")}
          label="Display name"
          value={d.draft.displayName}
          onChange={(v) => d.set("displayName", v)}
        />
        <AreaRow
          id={id("description")}
          label="Description"
          value={d.draft.description}
          onChange={(v) => d.set("description", v)}
          rows={2}
        />
        <AreaRow
          id={id("prompt")}
          label="System prompt"
          value={d.draft.systemPrompt}
          onChange={(v) => d.set("systemPrompt", v)}
          rows={6}
          stacked
        />
        <RefRow
          id={id("tools")}
          label="Tools"
          description="What every agent on this context may touch."
          value={d.draft.toolsId}
          error={d.problems.toolsId}
          onChange={(v) => d.set("toolsId", v)}
          none="None"
          items={deployment.tools.map((t) => ({
            value: t.tools_id,
            label: toolsLabel(deployment, t),
            hint: toolsInWords(t),
            pack: packOrigin(t.tags),
          }))}
          createLabel="New tools…"
          onCreate={() =>
            new Promise<string | null>((resolve) => {
              setNewTools(() => resolve);
            })
          }
          onOpen={(toolsId) => setBesideTools(toolsId)}
          onRename={(toolsId, name) =>
            renameTools(changeConfig, deployment, toolsId, name)
          }
        />
        <RefRow
          id={id("compact")}
          label="Compaction"
          description={compactionInWords(
            deployment,
            deployment.compactions.find(
              (c) => c.compaction_id === d.draft.compactionId,
            ),
          )}
          value={d.draft.compactionId}
          error={d.problems.compactionId}
          onChange={(v) => d.set("compactionId", v)}
          none="Runtime default"
          items={deployment.compactions.map((c) => ({
            value: c.compaction_id,
            label: c.display_name ?? c.compaction_id,
          }))}
          createLabel="New compaction…"
          onCreate={() =>
            new Promise<string | null>((resolve) => {
              setNewCompaction(() => resolve);
            })
          }
          onOpen={(compactionId) => setOpenCompaction(compactionId)}
        />
        <ChipsRow
          id={id("skills")}
          label="Skills"
          description="None means the agent runs without skills."
          value={d.draft.skillIds}
          error={d.problems.skillIds}
          onChange={(v) => d.set("skillIds", v)}
          items={deployment.skills.map((sk) => ({
            value: sk.skillId,
            pack: packOrigin(sk.tags),
            label: sk.displayName ?? sk.name ?? sk.skillId,
          }))}
          placeholder="Add a skill"
          empty="No skill by that name."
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
        fields={{
          toolsId: id("tools"),
          compactionId: id("compact"),
          skillIds: id("skills"),
        }}
      />
      <DeleteButton
        label={context.display_name ?? context.context_id}
        base={base}
        after={after}
        warning={
          users.length === 0
            ? undefined
            : users.length === 1
              ? `${users[0]!.displayName} uses it and will be left without a context.`
              : `${users.length} agents use it and will be left without a context.`
        }
        onDelete={() =>
          changeConfig("deleteContextConfig", {
            contextId: context.context_id,
            nodeDid: deployment.nodeDid,
          })
        }
      />
    </>
  );
}

export function ContextsPanel({
  deployment,
  item,
}: {
  deployment: NodeView;
  item?: string;
}) {
  const { changeConfig } = useApp().actions;
  const base = {
    name: "agent" as const,
    nodeDid: deployment.nodeDid,
    section: "contexts",
  };
  const originId = item ? contextOrigin(item) : null;
  const origin = agentOf(deployment, originId);
  const back = origin
    ? {
        route: { ...base, section: "agents", item: origin.agentDid },
        label: `Back to ${origin.displayName}`,
      }
    : undefined;
  useEffect(() => {
    if (!item) forgetContextOrigins();
  }, [item]);
  const inUse = new Set(deployment.agents.map((b) => b.contextId));
  const unusedFirst = (a: AgentContext, b: AgentContext) =>
    Number(inUse.has(a.context_id)) - Number(inUse.has(b.context_id));
  return (
    <>
      {!item && (
        <div className="mb-6">
          <a
            href={href({ ...base, section: "agents" })}
            className="inline-flex items-center gap-1 text-sm text-muted-foreground hover:text-foreground"
          >
            <ArrowLeft className="size-3.5" /> Agents
          </a>
          <p
            data-testid="contexts-intro"
            className="mt-3 max-w-prose text-sm text-muted-foreground"
          >
            A context holds the system prompt, tools, skills and compaction for the
            agents that use it; its system prompt is sent with every request they make.
            The model is chosen on the agent. Contexts no agent uses can be deleted.
          </p>
        </div>
      )}
      <ListDetail
        base={base}
        item={item}
        back={back}
        rows={[...deployment.contexts].sort(unusedFirst).map((c) => ({
          id: c.context_id,
          title: c.display_name ?? c.context_id,
          tags: c.tags,
          meta: (() => {
            const names = deployment.agents
              .filter((b) => b.contextId === c.context_id)
              .map((b) => b.displayName);
            return names.length
              ? `Used by ${someNames(names)}`
              : "Not used by any agent";
          })(),
          badge: deployment.agents.some((b) => b.contextId === c.context_id)
            ? undefined
            : "unused",
          trailing: (
            <RowMenu
              name={c.display_name ?? c.context_id}
              base={base}
              id={c.context_id}
              onDelete={() =>
                changeConfig("deleteContextConfig", {
                  contextId: c.context_id,
                  nodeDid: deployment.nodeDid,
                })
              }
              blocked={deleteBlocker(deployment, "context", c.context_id)}
            />
          ),
        }))}
        createLabel="New context"
        empty="No contexts. Agents keep their instructions and tools in one."
        detail={(id) => {
          const context = deployment.contexts.find((c) => c.context_id === id)!;
          return (
            <Editor
              key={context.context_id}

              deployment={deployment}
              context={context}
              after={back?.route}
            />
          );
        }}
      />
    </>
  );
}

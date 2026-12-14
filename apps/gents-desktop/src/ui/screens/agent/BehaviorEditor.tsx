import type { NodeView } from "../../../hooks/fleetStore";
import { deleteBlocker } from "./dependents";
import { Fragment, useEffect, useRef, useState } from "react";
import {
  ArrowLeftRight,
  ArrowUpRight,
  Copy,
  MoreHorizontal,
  Pencil,
  Plus,
} from "lucide-react";
import type { AgentContext, AgentView } from "@source-inc/gents-desktop-client";
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@gents/ui/components/alert-dialog";
import { Badge } from "@gents/ui/components/badge";
import { Button } from "@gents/ui/components/button";
import { cn } from "@gents/ui/lib/utils";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@gents/ui/components/dropdown-menu";
import { href } from "@/lib/router";
import { agentReadiness } from "@/lib/agent-readiness";
import { AccessSentence, AgentInitials, type AccessPart } from "../parts";
import {
  AreaRow,
  ChipsRow,
  DraftActions,
  FactRow,
  MarkdownRow,
  NumberRow,
  RefRow,
  TagsRow,
  TextRow,
} from "./editors";
import { ProfileSheet } from "./ProfileSheet";
import { profileLabel, toolsInWords } from "./automation";
import { ToolsSheet } from "./ToolsSheet";
import { CompactionSheet, compactionInWords } from "./CompactionEditor";
import { NewSkillSheet } from "./NewSkillSheet";
import { EditorSheet } from "./EditorSheet";
import { ToolsEditor } from "./ToolsPanel";
import { ProfileEditor, modelSentence } from "./ProfileEditor";
import { focusFirstProblem, newId, useDraft } from "./draft";
import { ConfirmDelete, DeleteButton, packOrigin } from "./ListDetail";
import { focusField, Group, Unfold } from "./rows";
import { rememberContextOrigin } from "./contextOrigin";
import { useApp } from "@/app/AppContext";
import {
  contextFields,
  DUPLICATE,
  EMPTY,
  FIELD_ORDER,
  freshName,
  isNew,
  listNames,
  nameOf,
  problems,
  usersOf,
  type Draft,
  type DraftMode,
  type SaveIntent,
} from "./behaviorDraft";
import { ContextPicker } from "./ContextPicker";
import { AgentSummaryCards } from "./AgentCard";
import { contextOutcome, writeAgentDraft } from "./behaviorSave";

export function AgentEditor({
  deployment,
  agent,
  draft: draftMode,
  embedded = false,
}: {
  deployment: NodeView;
  agent: AgentView;
  draft?: DraftMode;
  embedded?: boolean;
}) {
  const { changeConfig, provisionAgentIdentity } = useApp().actions;
  const pendingIdentity = useRef<Awaited<
    ReturnType<typeof provisionAgentIdentity>
  > | null>(null);
  const base = {
    name: "agent" as const,
    nodeDid: deployment.nodeDid,
    section: "agents",
  };
  const context: AgentContext | null =
    deployment.contexts.find((c) => c.context_id === agent.contextId) ?? null;
  const saved: Draft = {
    displayName: agent.displayName,
    description: agent.description ?? "",
    tags: agent.tags ?? [],
    contextChoice: draftMode ? EMPTY : (agent.contextId ?? ""),
    contextName: "",
    copiedFrom: "",
    ...contextFields(context),
    inferenceProfileId: agent.inferenceProfileId ?? "",
    requestWorkers: agent.requestWorkers == null ? "" : String(agent.requestWorkers),
    waitCap: agent.waitCap == null ? "" : String(agent.waitCap),
  };
  const [confirmUnused, setConfirmUnused] = useState<AgentContext | null>(null);
  const [newProfile, setNewProfile] = useState<((id: string | null) => void) | null>(
    null,
  );
  const [newTools, setNewTools] = useState<((id: string | null) => void) | null>(null);
  const [newCompaction, setNewCompaction] = useState<
    ((id: string | null) => void) | null
  >(null);
  const [openCompaction, setOpenCompaction] = useState<string | null>(null);
  const [newSkill, setNewSkill] = useState<((id: string | null) => void) | null>(null);
  /* name, description and tags show in the header; their fields open
     under it on Edit, and always for an agent being made */
  const [editingAbout, setEditingAbout] = useState(false);
  const [configure, setConfigure] = useState<{
    kind: "tools" | "profile";
    id: string;
    /** the control to bring into view once the sheet shows it */
    focus?: string;
  } | null>(null);
  /* the sheet slides in, so its control may not exist yet on the first frame */
  useEffect(() => {
    const target = configure?.focus;
    if (!target) return;
    let frame = 0;
    let tries = 0;
    const find = () => {
      const el = document.getElementById(target);
      if (!el && tries++ < 30) {
        frame = requestAnimationFrame(find);
        return;
      }
      el?.scrollIntoView({ block: "center" });
      const control = el?.matches("button, input, select, [tabindex]")
        ? el
        : el?.querySelector<HTMLElement>("button, input, select, [tabindex]");
      control?.focus({ preventScroll: true });
    };
    frame = requestAnimationFrame(find);
    return () => cancelAnimationFrame(frame);
  }, [configure]);
  const pendingContextId = useRef<string | null>(null);
  const d = useDraft(
    saved,
    async (next, intent) => {
      const want = (intent ?? {}) as SaveIntent;
      const written = await writeAgentDraft({
        changeConfig,
        identity: async () => {
          if (agent.creationNonce)
            return { agent_did: agent.agentDid, creation_nonce: agent.creationNonce };
          return (pendingIdentity.current ??= await provisionAgentIdentity(
            deployment.nodeDid,
          ));
        },
        deployment,
        agent,
        next,
        asCopy: Boolean(want.copy),
        draftMode,
        newContextId: () => (pendingContextId.current ??= newId("ctx")),
      });
      if (written.creating) pendingContextId.current = null;
      const { said, unused } = contextOutcome(deployment, agent, context, written);
      if (!said.length) return undefined;
      return {
        savedToast: `Saved. ${said.join(" ")}`,
        savedAction: unused
          ? { label: "Delete it", onClick: () => setConfirmUnused(unused) }
          : undefined,
      };
    },
    {
      isNew: draftMode !== undefined,
      problems: (next) => problems(deployment, next, draftMode !== undefined),
    },
  );
  const id = (f: string) => `${agent.agentDid}-${f}`;
  const errors = d.problems;
  const finish = async (intent: SaveIntent) => {
    const ok = await d.save(intent);
    if (ok && draftMode)
      draftMode.onSaved(pendingIdentity.current?.agent_did ?? agent.agentDid);
  };
  const fields = Object.fromEntries(
    FIELD_ORDER.map(([field, slug]) => [field, id(slug)]),
  );
  const save = (intent: SaveIntent = {}): void | Promise<void> => {
    if (focusFirstProblem(errors, fields)) return;
    if (sharedEdit) {
      setPendingIntent(intent);
      setConfirmShared(true);
      return;
    }
    return finish(intent);
  };

  const creating = isNew(d.draft.contextChoice);
  const selected = creating
    ? null
    : (deployment.contexts.find((c) => c.context_id === d.draft.contextChoice) ?? null);
  const copiedFrom =
    deployment.contexts.find((c) => c.context_id === d.draft.copiedFrom) ?? null;
  const others = selected
    ? usersOf(deployment, selected.context_id).filter(
        (b) => b.agentDid !== agent.agentDid,
      )
    : [];
  const [confirmShared, setConfirmShared] = useState(false);
  const [pendingIntent, setPendingIntent] = useState<SaveIntent>({});
  const [switching, setSwitching] = useState(false);
  const shared = others.length > 0;
  const sharedEdit =
    selected !== null &&
    shared &&
    JSON.stringify(contextFields(selected)) !==
      JSON.stringify({
        systemPrompt: d.draft.systemPrompt,
        toolsId: d.draft.toolsId,
        compactionId: d.draft.compactionId,
        skillIds: d.draft.skillIds,
      });
  const pick = (choice: string) => {
    if (choice === d.draft.contextChoice) return;
    const name = freshName(
      deployment,
      `${d.draft.displayName.trim() || "New"} context`,
    );
    if (choice === DUPLICATE) {
      d.set("contextChoice", DUPLICATE);
      d.set("copiedFrom", selected?.context_id ?? "");
      d.set("contextName", name);
      return;
    }
    const fields =
      choice === EMPTY
        ? {
            systemPrompt: "",
            toolsId: deployment.tools[0]?.tools_id ?? "",
            compactionId: deployment.compactions[0]?.compaction_id ?? "",
            skillIds: [],
          }
        : contextFields(
            deployment.contexts.find((c) => c.context_id === choice) ?? null,
          );
    d.set("contextChoice", choice);
    d.set("copiedFrom", "");
    d.set("contextName", choice === EMPTY ? name : "");
    d.set("systemPrompt", fields.systemPrompt);
    d.set("toolsId", fields.toolsId);
    d.set("compactionId", fields.compactionId);
    d.set("skillIds", fields.skillIds);
  };
  const newLabel = d.draft.contextName.trim() || "New context";
  const usersByContext = new Map<string, AgentView[]>();
  for (const b of deployment.agents) {
    if (!b.contextId) continue;
    const list = usersByContext.get(b.contextId);
    if (list) list.push(b);
    else usersByContext.set(b.contextId, [b]);
  }
  const labelFor = (value: string) => {
    if (value === DUPLICATE) return `${newLabel} (new copy)`;
    if (value === EMPTY) return `${newLabel} (new)`;
    const c = deployment.contexts.find((x) => x.context_id === value);
    return c ? nameOf(c) : "None";
  };
  const hint = (c: AgentContext) => {
    const users = usersByContext.get(c.context_id) ?? [];
    return users.length ? listNames(users.map((b) => b.displayName)) : "unused";
  };
  const contextLink = selected
    ? href({ ...base, section: "contexts", item: selected.context_id })
    : null;
  const rememberOrigin = () => {
    if (selected) rememberContextOrigin(selected.context_id, agent.agentDid);
  };
  const toolsSharers = d.draft.toolsId
    ? deployment.contexts.filter(
        (c) => c.tools_id === d.draft.toolsId && c.context_id !== selected?.context_id,
      )
    : [];
  const toolsNote = !d.draft.toolsId
    ? "No tools: the agent can only talk."
    : toolsSharers.length
      ? `Also used by ${toolsSharers.length} other ${toolsSharers.length === 1 ? "context" : "contexts"}; edits to the document reach them too.`
      : "Only this agent uses these tools.";
  const sharedWith = listNames(others.map((b) => b.displayName));
  const ownership = creating
    ? copiedFrom
      ? `A copy of ${nameOf(copiedFrom)} for this agent, created when you save.`
      : "New empty instructions for this agent, created when you save."
    : null;
  const agentLink = (b: AgentView) => (
    <a
      href={href({ ...base, item: b.agentDid })}
      className="text-foreground underline-offset-2 hover:underline"
    >
      {b.displayName}
    </a>
  );
  const sharedNote =
    shared && !creating ? (
      <>
        Shared with{" "}
        {others.length <= 2 ? (
          others.map((b, i) => (
            <Fragment key={b.agentDid}>
              {i > 0 && " and "}
              {agentLink(b)}
            </Fragment>
          ))
        ) : (
          <>
            {agentLink(others[0]!)} and{" "}
            <a
              href={contextLink ?? undefined}
              onClick={rememberOrigin}
              className="text-foreground underline-offset-2 hover:underline"
            >
              {others.length - 1} more
            </a>
          </>
        )}
      </>
    ) : null;
  const dangling = Boolean(d.draft.contextChoice) && !creating && !selected;
  const soleContext =
    context &&
    (usersByContext.get(context.context_id) ?? []).every(
      (b) => b.agentDid === agent.agentDid,
    )
      ? context
      : null;
  const readiness = agentReadiness(deployment, agent.agentDid);
  /* the sentence's parts are set in the agent's Tools; with none chosen, the
     Tools row is where to choose or make one */
  const openAccess = (part: AccessPart) => {
    const toolsId = d.draft.toolsId;
    if (toolsId && deployment.tools.some((t) => t.tools_id === toolsId)) {
      setConfigure({
        kind: "tools",
        id: toolsId,
        focus: part === "network" ? "tools-bash-network" : `${toolsId}-${part}`,
      });
      return;
    }
    document.getElementById(id("tools"))?.scrollIntoView({ block: "center" });
  };
  const env = deployment.agentEnvironments.find((e) => e.agentDid === agent.agentDid);
  const attention =
    agent.enabled && !readiness.ready ? `It can’t run: ${readiness.reason}.` : null;
  return (
    <>
      <header
        data-testid="agent-header"
        /* as the node page's header: on the page, not a box of its own */
        className={draftMode ? "mb-8" : "mb-4"}
      >
        <div className="flex min-w-0 items-start gap-4">
          <AgentInitials
            name={draftMode ? d.draft.displayName.trim() || "New" : agent.displayName}
            className="size-14 shrink-0 text-base"
          />
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="truncate font-heading text-lg font-medium text-heading">
                {draftMode
                  ? d.draft.displayName.trim() || "New agent"
                  : agent.displayName}
              </h2>
              {agent.isDefault && <Badge variant="secondary">Default</Badge>}
              {draftMode && <Badge variant="secondary">Draft</Badge>}
              {!draftMode && (
                <Button
                  size="xs"
                  variant="quiet"
                  aria-expanded={editingAbout}
                  aria-controls={id("about")}
                  onClick={() => setEditingAbout((open) => !open)}
                >
                  {editingAbout ? (
                    "Done"
                  ) : (
                    <>
                      <Pencil /> Edit
                    </>
                  )}
                </Button>
              )}
            </div>
            {draftMode ? null : (
              <>
                {d.draft.description.trim() && (
                  <p className="mt-0.5 text-sm text-foreground/80">
                    {d.draft.description}
                  </p>
                )}
                <p
                  data-testid="agent-summary"
                  className={cn(
                    "text-sm text-muted-foreground",
                    d.draft.description.trim() ? "mt-1.5" : "mt-0.5",
                  )}
                >
                  <AccessSentence
                    name={agent.displayName}
                    env={env}
                    onOpen={openAccess}
                  />
                </p>
                {d.draft.tags.length > 0 && (
                  <ul aria-label="Tags" className="mt-2 flex flex-wrap gap-1">
                    {d.draft.tags.map((tag) => (
                      <li key={tag}>
                        <button
                          type="button"
                          onClick={() => {
                            setEditingAbout(true);
                            focusField(id("tags"));
                          }}
                          className="cursor-pointer rounded-md bg-muted px-1.5 py-0.5 text-xs text-muted-foreground transition-colors outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50"
                        >
                          {tag}
                        </button>
                      </li>
                    ))}
                  </ul>
                )}
                {attention && (
                  <p
                    id={`${agent.agentDid}-status-note`}
                    data-testid="agent-status-note"
                    className="mt-0.5 text-sm text-muted-foreground"
                  >
                    {attention}
                  </p>
                )}
              </>
            )}
          </div>
        </div>
      </header>
      {!draftMode && (
        <AgentSummaryCards deployment={deployment} agentDid={agent.agentDid} />
      )}

      <Unfold
        open={Boolean(draftMode || editingAbout || errors.displayName)}
        id={id("about")}
      >
        <Group title="About">
          {!draftMode && (
            <FactRow label="Agent ID" mono>
              {agent.agentDid}
            </FactRow>
          )}
          <TextRow
            id={id("name")}
            label="Display name"
            value={d.draft.displayName}
            onChange={(v) => d.set("displayName", v)}
            error={errors.displayName}
          />
          <AreaRow
            id={id("description")}
            label="Description"
            description="One or two sentences, shown in the agent picker."
            value={d.draft.description}
            onChange={(v) => d.set("description", v)}
            rows={2}
          />
          <TagsRow
            id={id("tags")}
            label="Tags"
            value={d.draft.tags}
            onChange={(v) => d.set("tags", v)}
          />
        </Group>
      </Unfold>

      <section
        data-testid="context-frame"
        aria-labelledby={id("context-heading")}
        className="mb-8 rounded-3xl bg-surface p-4 ring-1 ring-border/60 md:p-5"
      >
        <div className="flex items-start justify-between gap-4">
          <div className="min-w-0">
            <h3
              id={id("context-heading")}
              className="font-mono text-[11px] tracking-wide text-muted-foreground uppercase"
            >
              Instructions and tools
            </h3>
            <p className="mt-1.5 text-sm text-muted-foreground">
              What this agent is told, and what it may use.
            </p>
          </div>
          {(selected || creating) && (
            <DropdownMenu>
              <DropdownMenuTrigger
                render={
                  <Button
                    variant="quiet"
                    size="icon-sm"
                    aria-label="More for instructions and tools"
                    data-testid="context-menu"
                  />
                }
              >
                <MoreHorizontal />
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" className="w-auto min-w-56">
                <DropdownMenuGroup>
                  <DropdownMenuItem
                    className="whitespace-nowrap"
                    onClick={() => setSwitching(true)}
                  >
                    <ArrowLeftRight /> Use another agent’s instructions
                  </DropdownMenuItem>
                  {shared && (
                    <DropdownMenuItem
                      className="whitespace-nowrap"
                      onClick={() => pick(DUPLICATE)}
                    >
                      <Copy /> Duplicate as new context
                    </DropdownMenuItem>
                  )}
                  {contextLink && (
                    <DropdownMenuItem
                      className="whitespace-nowrap"
                      render={<a href={contextLink} onClick={rememberOrigin} />}
                    >
                      <ArrowUpRight /> Open context page
                    </DropdownMenuItem>
                  )}
                </DropdownMenuGroup>
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        </div>

        {switching && (
          <div
            data-testid="context-switch"
            className="mt-3 flex flex-wrap items-center justify-between gap-3 border-t border-border/60 pt-3 text-sm"
          >
            <p className="text-muted-foreground">Use the instructions and tools of</p>
            <div className="flex items-center gap-2 max-md:w-full">
              <ContextPicker
                id={id("context")}
                autoOpen
                deployment={deployment}
                value={d.draft.contextChoice}
                invalid={Boolean(errors.contextChoice)}
                labelFor={labelFor}
                hint={hint}
                onPick={(v) => {
                  setSwitching(false);
                  pick(v);
                }}
              />
              <Button variant="quiet" size="sm" onClick={() => setSwitching(false)}>
                Done
              </Button>
            </div>
          </div>
        )}

        {!selected && !creating && !switching && (
          <div
            data-testid="context-empty"
            className="mt-4 rounded-2xl bg-raised px-4 py-4 text-sm ring-1 ring-border/60"
          >
            <p
              className={
                errors.contextChoice ? "text-destructive" : "text-muted-foreground"
              }
            >
              {dangling
                ? "Its instructions were deleted. Start again, or use another agent’s."
                : "No instructions yet, so this agent has no prompt and no tools."}
            </p>
            <div className="mt-3 flex flex-wrap gap-2">
              <Button
                id={id("context")}
                variant="outline"
                size="sm"
                onClick={() => pick(EMPTY)}
              >
                <Plus /> Start empty
              </Button>
              <Button variant="quiet" size="sm" onClick={() => setSwitching(true)}>
                Use another agent’s…
              </Button>
            </div>
          </div>
        )}

        {(ownership || sharedNote) && (
          <div
            data-testid="context-users"
            className="mt-3 flex flex-wrap items-center justify-between gap-x-4 gap-y-1 border-t border-border/60 pt-3 text-sm"
          >
            <p className="min-w-0 text-muted-foreground">{sharedNote ?? ownership}</p>
          </div>
        )}

        {(selected || creating) && (
          <div className="mt-5 [&>fieldset:last-child]:mb-0">
            <Group>
              <MarkdownRow
                id={id("prompt")}
                label="System prompt"
                description="What the agent is told at the start of every session."
                value={d.draft.systemPrompt}
                onChange={(v) => d.set("systemPrompt", v)}
                empty="No system prompt yet."
              />
            </Group>
            <Group title="Capabilities">
              <RefRow
                id={id("tools")}
                label="Tools"
                description={toolsNote}
                value={d.draft.toolsId}
                onChange={(v) => d.set("toolsId", v)}
                none="None"
                error={errors.toolsId}
                items={deployment.tools.map((t) => ({
                  value: t.tools_id,
                  label: `${t.display_name ?? t.tools_id} · ${toolsInWords(t)}`,
                  pack: packOrigin(t.tags),
                }))}
                createLabel="New tools…"
                onCreate={() =>
                  new Promise<string | null>((resolve) => {
                    setNewTools(() => resolve);
                  })
                }
                onOpen={(toolsId) => setConfigure({ kind: "tools", id: toolsId })}
              />
              <ChipsRow
                id={id("skills")}
                label="Skills"
                description="None means the agent runs without skills."
                value={d.draft.skillIds}
                onChange={(v) => d.set("skillIds", v)}
                error={errors.skillIds}
                items={deployment.skills.map((sk) => ({
                  value: sk.skillId,
                  pack: packOrigin(sk.tags),
                  label: sk.displayName ?? sk.name ?? sk.skillId,
                }))}
                placeholder="Add a skill"
                empty="No skill by that name."
                createLabel="New skill…"
                onCreate={() =>
                  new Promise<string | null>((resolve) => {
                    setNewSkill(() => resolve);
                  })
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
                onChange={(v) => d.set("compactionId", v)}
                none="Runtime default"
                error={errors.compactionId}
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
            </Group>
          </div>
        )}
      </section>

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
      <ProfileSheet
        deployment={deployment}
        open={newProfile !== null}
        onClose={(profileId) => {
          newProfile?.(profileId);
          setNewProfile(null);
        }}
      />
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
        open={configure !== null}
        onClose={() => setConfigure(null)}
        title={
          configure?.kind === "tools"
            ? (deployment.tools.find((x) => x.tools_id === configure.id)
                ?.display_name ?? "Tools")
            : (deployment.inferenceProfiles.find((x) => x.profile_id === configure?.id)
                ?.display_name ?? "Model")
        }
        description={
          configure?.kind === "profile"
            ? (() => {
                const p = deployment.inferenceProfiles.find(
                  (x) => x.profile_id === configure.id,
                );
                return p ? modelSentence(deployment, p) : undefined;
              })()
            : (() => {
                const t = deployment.tools.find((x) => x.tools_id === configure?.id);
                return t ? toolsInWords(t) : undefined;
              })()
        }
        page={
          configure
            ? {
                ...base,
                section: configure.kind === "tools" ? "tools" : "profiles",
                item: configure.id,
              }
            : undefined
        }
      >
        {configure?.kind === "tools" &&
          (() => {
            const t = deployment.tools.find((x) => x.tools_id === configure.id);
            return t ? (
              <ToolsEditor deployment={deployment} tools={t} embedded />
            ) : null;
          })()}
        {configure?.kind === "profile" &&
          (() => {
            const p = deployment.inferenceProfiles.find(
              (x) => x.profile_id === configure.id,
            );
            return p ? (
              <ProfileEditor deployment={deployment} profile={p} embedded />
            ) : null;
          })()}
      </EditorSheet>
      <NewSkillSheet
        deployment={deployment}
        open={newSkill !== null}
        onClose={(skillId) => {
          newSkill?.(skillId);
          setNewSkill(null);
        }}
      />

      <AlertDialog open={confirmShared} onOpenChange={setConfirmShared}>
        <AlertDialogContent className="sm:max-w-lg">
          <AlertDialogHeader>
            <AlertDialogTitle>This also changes {sharedWith}</AlertDialogTitle>
            <AlertDialogDescription>
              {agent.displayName} shares its instructions and tools with {sharedWith}.
              Save the change for {others.length === 1 ? "both" : "all of them"}, or
              give {agent.displayName} its own copy and leave the others as they are.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <Button
              variant="outline"
              onClick={() => {
                setConfirmShared(false);
                void finish({ ...pendingIntent, copy: true });
              }}
            >
              Save as its own copy
            </Button>
            <Button
              variant="brand"
              onClick={() => {
                setConfirmShared(false);
                void finish(pendingIntent);
              }}
            >
              {others.length === 1
                ? "Save for both"
                : `Save for all ${others.length + 1}`}
            </Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
      {confirmUnused && (
        <ConfirmDelete
          label={nameOf(confirmUnused)}
          noun="context"
          open
          onOpenChange={(open) => {
            if (!open) setConfirmUnused(null);
          }}
          blocked={deleteBlocker(deployment, "context", confirmUnused.context_id)}
          onDelete={() =>
            changeConfig("deleteContextConfig", {
              contextId: confirmUnused.context_id,
              nodeDid: deployment.nodeDid,
            })
          }
        />
      )}
      <DraftActions
        draft={d}
        fields={fields}
        saveLabel={draftMode ? "Create" : undefined}
        onSave={() => save()}
        onCancel={() => {
          setSwitching(false);
          if (draftMode) {
            draftMode.onCancel();
            return;
          }
          d.reset();
        }}
      />
      {!draftMode && !embedded && (
        <DeleteButton
          label={agent.displayName}
          blocked={deleteBlocker(deployment, "agent", agent.agentDid)}
          base={base}
          companion={
            soleContext
              ? {
                  label: `Also delete its instructions and tools (${nameOf(soleContext)})`,
                  onDelete: () =>
                    changeConfig("deleteContextConfig", {
                      contextId: soleContext.context_id,
                      nodeDid: deployment.nodeDid,
                    }),
                }
              : undefined
          }
          onDelete={() =>
            changeConfig("deleteAgentConfig", {
              agentDid: agent.agentDid,
              nodeDid: deployment.nodeDid,
            })
          }
        />
      )}
    </>
  );
}

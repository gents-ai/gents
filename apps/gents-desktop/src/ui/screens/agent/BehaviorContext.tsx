import { Fragment } from "react";
import { ArrowLeftRight, ArrowUpRight, Copy, MoreHorizontal, Plus } from "lucide-react";
import type { AgentContext, AgentView } from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@gents/ui/components/dropdown-menu";
import type { NodeView } from "../../../hooks/fleetStore";
import { href, type Route } from "@/lib/router";
import { ChipsRow, MarkdownRow, RefRow } from "./editors";
import { toolsInWords, toolsLabel } from "./automation";
import { compactionInWords } from "./CompactionEditor";
import type { DraftState } from "./draft";
import { packOrigin } from "./ListDetail";
import { Group } from "./rows";
import { rememberContextOrigin } from "./contextOrigin";
import { useApp } from "@/app/AppContext";
import {
  contextFields,
  DUPLICATE,
  EMPTY,
  freshName,
  isNew,
  listNames,
  nameOf,
  type Draft,
} from "./behaviorDraft";
import { ContextPicker } from "./ContextPicker";
import { renameTools } from "./behaviorSave";
import type { AgentRefSheetState } from "./BehaviorReferenceSheets";

export function AgentContextFrame({
  deployment,
  agent,
  base,
  d,
  id,
  sheets,
  selected,
  others,
  usersByContext,
  switching,
  setSwitching,
}: {
  deployment: NodeView;
  agent: AgentView;
  base: Extract<Route, { name: "agent" }>;
  d: DraftState<Draft>;
  id: (f: string) => string;
  sheets: AgentRefSheetState;
  selected: AgentContext | null;
  others: AgentView[];
  usersByContext: Map<string, AgentView[]>;
  switching: boolean;
  setSwitching: (switching: boolean) => void;
}) {
  const { changeConfig } = useApp().actions;
  const {
    setNewTools,
    setNewSkill,
    setNewCompaction,
    setOpenCompaction,
    setConfigure,
  } = sheets;
  const errors = d.problems;
  const creating = isNew(d.draft.contextChoice);
  const shared = others.length > 0;
  const copiedFrom =
    deployment.contexts.find((c) => c.context_id === d.draft.copiedFrom) ?? null;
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
  return (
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
              onOpen={(toolsId) => setConfigure({ kind: "tools", id: toolsId })}
              onRename={(toolsId, name) =>
                renameTools(changeConfig, deployment, toolsId, name)
              }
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
  );
}

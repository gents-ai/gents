import { dateAndTime, useTimeFormat } from "@/ui/lib/times";
import type { NodeView } from "@/hooks/fleetStore";
import { setEnabled } from "./enabled";
import { deleteBlocker } from "./dependents";
import { useRef, useState, type ReactNode } from "react";
import { toast } from "sonner";
import type { TaskView } from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import { cn } from "@gents/ui/lib/utils";
import { Textarea } from "@gents/ui/components/textarea";
import {
  AreaRow,
  DraftActions,
  FactRow,
  LongFactRow,
  NumberRow,
  RefRow,
  SwitchRow,
  TextRow,
  TagsRow,
} from "./editors";
import { optionalInteger, problemOf, str, useDraft } from "./draft";
import { HooksRows, hooksFromDraft, toHookDraft } from "./HooksRows";
import { DeleteButton, ListDetail, packOrigin } from "./ListDetail";
import { newId } from "./draft";
import { focusField, Group, Row, Unfold } from "./rows";
import { RowMenu } from "./RowMenu";
import { AgentSheet } from "./BehaviorSheet";
import { NewAutomationDialog } from "./NewAutomationDialog";
import { EditorSheet } from "./EditorSheet";
// oxlint-disable-next-line import/no-cycle -- a task and its trigger each open the other's editor beside them
import { TriggerEditor } from "./TriggersPanel";
import { sourceInWords, triggerReadiness } from "./automation";
import { runInWords } from "@/ui/screens/automations/model";
import { Switch } from "@gents/ui/components/switch";
import { ExternalLink, Pencil, Play, Plus } from "lucide-react";
import { Hint } from "@/ui/screens/Hint";
import { href, navigate } from "@/ui/lib/router";
import { toastFailure } from "@/ui/lib/failure";
import { agentOf } from "@/ui/lib/agents";
import { Badge } from "@gents/ui/components/badge";
import { Summary } from "./AgentCard";
import { StateDot } from "@/ui/screens/NodeFacts";
import { useApp } from "@/ui/app/AppContext";
import { useExclusivePopover } from "@/ui/hooks/useExclusivePopover";
import { tagsInUse } from "./tags";

const when = (iso: string | null | undefined) => (iso ? dateAndTime(iso) : "—");

export function TaskEditor({
  deployment,
  task,
  embedded = false,
}: {
  deployment: NodeView;
  task: TaskView;
  embedded?: boolean;
}) {
  useTimeFormat();
  const {
    actions: { acceptsComposeIntent, captureComposeIntent, runTask, changeConfig },
  } = useApp();
  const base = {
    name: "agent" as const,
    nodeDid: deployment.nodeDid,
    section: "tasks",
  };
  /* name, description and tags show in the header; their fields open
     under it on Edit */
  const [editing, setEditing] = useState(false);
  const saved = {
    name: task.name ?? "",
    agentDid: task.agentDid ?? "",
    enabled: task.enabled ?? true,
    description: task.description ?? "",
    promptTemplate: task.promptTemplate ?? "",
    emitOutcome: task.emitOutcome ?? false,
    goalObjectiveTemplate: task.goalObjectiveTemplate ?? "",
    goalTokenBudget: str(task.goalTokenBudget),
    goalMaxInfrastructureRetries: str(task.goalMaxInfrastructureRetries),
    outputSchemaRef: task.outputSchemaRef ?? "",
    hooks: (task.hooks ?? []).map(toHookDraft),
    tags: task.tags ?? [],
  };
  const budget = (n: typeof saved) =>
    optionalInteger("Goal token budget", n.goalTokenBudget, { min: 1 });
  const retryLimit = (n: typeof saved) =>
    optionalInteger("Infrastructure retries", n.goalMaxInfrastructureRetries, {
      min: 0,
    });
  const goalLimitSet = (n: typeof saved) =>
    !!(n.goalTokenBudget.trim() || n.goalMaxInfrastructureRetries.trim());
  const d = useDraft(
    saved,
    (n) => {
      const hooks = hooksFromDraft(n.hooks);
      if (typeof hooks === "string") return Promise.reject(new Error(hooks));
      return changeConfig("saveTaskConfig", {
        document: {
          node_did: deployment.nodeDid,
          task_id: task.taskId,
          display_name: n.name.trim() || task.taskId,
          description: n.description || null,
          agent_did: n.agentDid,
          prompt_template: n.promptTemplate,
          emit_outcome: n.emitOutcome,
          goal_objective_template: n.goalObjectiveTemplate || null,
          goal_token_budget: budget(n),
          goal_max_infrastructure_retries: retryLimit(n),
          enabled: n.enabled,
          output_schema_ref: n.outputSchemaRef || null,
          hooks: hooks.length ? hooks : null,
          tags: n.tags.length ? n.tags : null,
        },
      });
    },
    {
      problems: (n) => {
        const hooks = hooksFromDraft(n.hooks);
        return {
          agentDid: deployment.agents.some((b) => b.agentDid === n.agentDid)
            ? undefined
            : "Choose an existing agent",
          promptTemplate: n.promptTemplate.trim()
            ? undefined
            : "Prompt template is required",
          goalObjectiveTemplate:
            goalLimitSet(n) && !n.goalObjectiveTemplate.trim()
              ? "Goal limits need a goal objective"
              : undefined,
          goalTokenBudget: problemOf(() => budget(n)),
          goalMaxInfrastructureRetries: problemOf(() => retryLimit(n)),
          hooks: typeof hooks === "string" ? hooks : undefined,
        };
      },
    },
  );
  const [newAgent, setNewAgent] = useState<((id: string | null) => void) | null>(null);
  const myTriggers = deployment.triggers.filter(
    (x) => x.config.task_id === task.taskId,
  );
  const [besideTrigger, setBesideTrigger] = useState<string | null>(null);
  const besideTriggerView =
    deployment.triggers.find((x) => x.config.trigger_id === besideTrigger) ?? null;
  const automation = useExclusivePopover();
  const [adding, setAdding] = useState<{
    kind: "schedule" | "event";
    button: HTMLButtonElement;
  } | null>(null);
  const createdTrigger = useRef<string | null>(null);
  const add = (kind: "schedule" | "event", button: HTMLButtonElement) => {
    setAdding({ kind, button });
    automation.onOpenChange(true);
  };
  const [args, setArgs] = useState("{}");
  /* the session the page's last Run started, for the Last run card */
  const [started, setStarted] = useState<string | null>(null);
  const [running, setRunning] = useState(false);
  const id = (f: string) => `${task.taskId}-${f}`;
  const agents = deployment.agents.map((b) => ({
    value: b.agentDid,
    pack: packOrigin(b.tags),
    label: b.displayName,
  }));
  const run = async () => {
    let parsed: unknown;
    try {
      parsed = JSON.parse(args);
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed))
        throw new Error();
    } catch {
      toast("Args must be a JSON object");
      return;
    }
    setRunning(true);
    const pending = runTask({
      taskId: task.taskId,
      nodeDid: deployment.nodeDid,
      args: parsed,
    });
    const intentGeneration = captureComposeIntent();
    try {
      const r = await pending;
      if (!acceptsComposeIntent(intentGeneration)) return;
      setStarted(r.sessionId);
      toast(`${d.draft.name.trim() || task.taskId} started`, {
        action: {
          label: "Open session",
          onClick: () => navigate({ name: "session", sessionId: r.sessionId }),
        },
      });
    } catch (error) {
      if (!acceptsComposeIntent(intentGeneration)) return;
      toastFailure("start the task", error);
    } finally {
      setRunning(false);
    }
  };
  /* a template that names {{placeholders}} needs its args filled first */
  const placeholders = [
    ...new Set(
      [
        ...`${d.draft.promptTemplate}\n${d.draft.goalObjectiveTemplate}`.matchAll(
          /\{\{\s*([\w.]+)\s*\}\}/g,
        ),
      ].map((m) => m[1]!),
    ),
  ];
  const startRun = () => {
    if (placeholders.length && args.replace(/\s/g, "") === "{}") {
      toast(`Fill in ${placeholders.join(", ")} under Args to run this task`);
      focusField(id("args"));
      return;
    }
    void run();
  };
  const runBlocked = !d.draft.enabled
    ? "Enable the task to run it"
    : d.dirty
      ? "Save your changes first"
      : null;
  return (
    <>
      {!embedded && (
        <>
          <TaskSummary
            deployment={deployment}
            task={task}
            draft={{
              name: d.draft.name,
              description: d.draft.description,
              tags: d.draft.tags,
              enabled: d.draft.enabled,
              onEnabled: (v) => d.set("enabled", v),
            }}
            run={{
              onRun: startRun,
              running,
              blocked: runBlocked,
              started,
            }}
            edit={{
              open: editing,
              onToggle: () => setEditing((open) => !open),
              onTags: () => {
                setEditing(true);
                focusField(id("tags"));
              },
              controls: id("about"),
            }}
          />
          <Unfold open={editing} id={id("about")}>
            <Group title="About">
              <FactRow label="Task ID" mono>
                {task.taskId}
              </FactRow>
              <TextRow
                id={id("name")}
                label="Name"
                value={d.draft.name}
                onChange={(v) => d.set("name", v)}
              />
              <AreaRow
                id={id("desc")}
                label="Description"
                value={d.draft.description}
                onChange={(v) => d.set("description", v)}
                rows={2}
              />
              <TagsRow
                id={id("tags")}
                label="Tags"
                value={d.draft.tags}
                onChange={(v) => d.set("tags", v)}
                suggestions={tagsInUse(deployment)}
              />
            </Group>
          </Unfold>
        </>
      )}
      <Group title={embedded ? undefined : "Details"}>
        {embedded && (
          <>
            <FactRow label="Task ID" mono>
              {task.taskId}
            </FactRow>
            <TextRow
              id={id("name")}
              label="Name"
              value={d.draft.name}
              onChange={(v) => d.set("name", v)}
            />
          </>
        )}
        <RefRow
          id={id("agent")}
          label="Agent"
          description="Runs the prompt with its instructions, tools and model."
          value={d.draft.agentDid}
          error={d.problems.agentDid}
          onChange={(v) => d.set("agentDid", v)}
          items={agents}
          none="Unset"
          createLabel="New agent…"
          onCreate={() =>
            new Promise<string | null>((resolve) => {
              setNewAgent(() => resolve);
            })
          }
          openRoute={(agentDid) => ({
            ...base,
            section: "agents",
            item: agentDid,
          })}
        />
        <AgentSheet
          deployment={deployment}
          open={newAgent !== null}
          onClose={(agentDid) => {
            newAgent?.(agentDid);
            setNewAgent(null);
          }}
        />
        {embedded && (
          <>
            <SwitchRow
              id={id("enabled")}
              label="Enabled"
              checked={d.draft.enabled}
              onChange={(v) => d.set("enabled", v)}
            />
            <AreaRow
              id={id("desc")}
              label="Description"
              value={d.draft.description}
              onChange={(v) => d.set("description", v)}
              rows={2}
            />
          </>
        )}
        <AreaRow
          id={id("prompt")}
          label="Prompt template"
          description="Use {{ session.session_id }} and {{ request.request_id }} for this invocation’s identity."
          value={d.draft.promptTemplate}
          error={d.problems.promptTemplate}
          onChange={(v) => d.set("promptTemplate", v)}
          rows={5}
          stacked
        />
        <AreaRow
          id={id("goal")}
          label="Durable goal objective"
          description="Optional. Applies this goal when the queued request starts."
          value={d.draft.goalObjectiveTemplate}
          error={d.problems.goalObjectiveTemplate}
          onChange={(v) => d.set("goalObjectiveTemplate", v)}
          rows={2}
          stacked
        />
        <NumberRow
          id={id("budget")}
          label="Goal token budget"
          description="Optional positive whole number; blank leaves the goal unlimited. Needs an objective."
          value={d.draft.goalTokenBudget}
          error={d.problems.goalTokenBudget}
          onChange={(v) => d.set("goalTokenBudget", v)}
          placeholder="Optional"
        />
        <NumberRow
          id={id("retries")}
          label="Infrastructure retries"
          description="Optional whole number of automatic retries after a failed request before the goal pauses; blank uses 2. Needs an objective."
          value={d.draft.goalMaxInfrastructureRetries}
          error={d.problems.goalMaxInfrastructureRetries}
          onChange={(v) => d.set("goalMaxInfrastructureRetries", v)}
          placeholder="2"
        />
        <SwitchRow
          id={id("outcome")}
          label="Emit outcome"
          description="Publish one FireOutcome when the request finishes, or when its goal completes, blocks or exhausts its budget. Leave off for tasks that consume outcomes."
          checked={d.draft.emitOutcome}
          onChange={(v) => d.set("emitOutcome", v)}
        />
        <TextRow
          id={id("schema")}
          label="Output schema ref"
          value={d.draft.outputSchemaRef}
          onChange={(v) => d.set("outputSchemaRef", v)}
          mono
        />
        <HooksRows
          id={id("hooks")}
          value={d.draft.hooks}
          error={d.problems.hooks}
          onChange={(v) => d.set("hooks", v)}
        />
        {embedded && (
          <TagsRow
            id={id("tags")}
            label="Tags"
            value={d.draft.tags}
            onChange={(v) => d.set("tags", v)}
            suggestions={tagsInUse(deployment)}
          />
        )}
      </Group>
      <DraftActions
        draft={d}
        fields={{
          agentDid: id("agent"),
          promptTemplate: id("prompt"),
          goalObjectiveTemplate: id("goal"),
          goalTokenBudget: id("budget"),
          goalMaxInfrastructureRetries: id("retries"),
          hooks: `${id("hooks")}-0-id`,
        }}
      />
      <Group
        title="When it runs"
        action={
          <span className="flex gap-1">
            <Button
              size="sm"
              variant="outline"
              onClick={(e) => add("schedule", e.currentTarget)}
            >
              <Plus /> Schedule
            </Button>
            <Button
              size="sm"
              variant="outline"
              onClick={(e) => add("event", e.currentTarget)}
            >
              <Plus /> Event
            </Button>
          </span>
        }
      >
        {myTriggers.length === 0 && (
          <Row
            label="When you run it"
            description="No schedule or event yet; Run task below starts it."
          />
        )}
        {myTriggers.map((tr) => {
          const r = triggerReadiness(deployment, tr);
          return (
            <Row
              key={tr.config.trigger_id}
              label={sourceInWords(deployment, tr) ?? "A missing source"}
              description={r.ok ? (r.note ?? undefined) : `Won’t fire: ${r.reason}`}
            >
              <span className="flex items-center gap-1">
                <Switch
                  aria-label={`${tr.config.display_name ?? tr.config.trigger_id} enabled`}
                  checked={tr.config.enabled !== false}
                  onCheckedChange={(next) =>
                    void setEnabled(
                      changeConfig,
                      deployment.nodeDid,
                      "Trigger",
                      tr.config.trigger_id,
                      next,
                    ).catch((e: unknown) => toastFailure("turn it on or off", e))
                  }
                />
                <Button
                  variant="quiet"
                  size="icon"
                  aria-label="Open trigger"
                  onClick={() => setBesideTrigger(tr.config.trigger_id)}
                >
                  <ExternalLink />
                </Button>
              </span>
            </Row>
          );
        })}
      </Group>
      <NewAutomationDialog
        deployment={deployment}
        open={automation.open}
        onOpenChange={automation.onOpenChange}
        onOpenChangeComplete={(open) => {
          automation.onOpenChangeComplete(open);
          if (!open && createdTrigger.current) {
            setBesideTrigger(createdTrigger.current);
            createdTrigger.current = null;
          }
        }}
        popupRef={automation.popupRef}
        finalFocus={() => adding?.button}
        task={task.taskId}
        initialKind={adding?.kind}
        onCreated={(triggerId) => {
          if (automation.popupFocusRef.current) createdTrigger.current = triggerId;
          else setBesideTrigger(triggerId);
        }}
      />
      <EditorSheet
        open={besideTriggerView !== null}
        onClose={() => setBesideTrigger(null)}
        title={besideTriggerView?.config.display_name ?? "Trigger"}
        description={
          besideTriggerView
            ? (sourceInWords(deployment, besideTriggerView) ?? undefined)
            : undefined
        }
        page={
          besideTriggerView
            ? {
                ...base,
                section: "triggers",
                item: besideTriggerView.config.trigger_id,
              }
            : undefined
        }
      >
        {besideTriggerView && (
          <TriggerEditor
            key={besideTriggerView.config.trigger_id}
            deployment={deployment}
            trigger={besideTriggerView}
            embedded
          />
        )}
      </EditorSheet>
      <Group title="Runs">
        <FactRow label="Total fires">{task.recentRuns.totalFires}</FactRow>
        <FactRow label="Last attempt">{when(task.recentRuns.lastAttemptAt)}</FactRow>
        <FactRow label="Last status">{task.recentRuns.lastStatus ?? "—"}</FactRow>
        {task.recentRuns.lastError ? (
          <LongFactRow label="Last error">{task.recentRuns.lastError}</LongFactRow>
        ) : (
          <FactRow label="Last error">—</FactRow>
        )}
        <FactRow label="Wired to">
          {task.recentRuns.scheduleCount} schedules · {task.recentRuns.eventCount}{" "}
          events
        </FactRow>
        {[...task.runHistory]
          .sort((x, y) => Date.parse(y.createdAt ?? "") - Date.parse(x.createdAt ?? ""))
          .slice(0, 5)
          .map((r) => (
            <FactRow
              key={r.requestId}
              label={when(r.createdAt)}
              description={runInWords(r)}
            >
              {r.sessionId ? (
                <a
                  href={href({
                    name: "session",
                    nodeDid: r.nodeDid ?? deployment.nodeDid,
                    sessionId: r.sessionId,
                  })}
                  className="underline-offset-2 hover:underline"
                >
                  Open session
                </a>
              ) : (
                "—"
              )}
            </FactRow>
          ))}
      </Group>
      <Group
        title="Manual run"
        action={
          embedded ? (
            <RunHint blocked={runBlocked}>
              <Button
                size="sm"
                variant="brand"
                disabled={Boolean(runBlocked) || running}
                onClick={startRun}
              >
                {running ? "Starting…" : "Run task"}
              </Button>
            </RunHint>
          ) : undefined
        }
      >
        <Row label="Args" description="Must be a JSON object." htmlFor={id("args")}>
          <Textarea
            id={id("args")}
            value={args}
            onChange={(e) => setArgs(e.target.value)}
            rows={3}
            className="max-h-48 w-96 max-md:w-full font-mono text-xs"
          />
        </Row>
        {embedded && started && (
          <FactRow label="Started">
            <a
              href={href({ name: "session", sessionId: started })}
              className="underline-offset-2 hover:underline"
            >
              Open session
            </a>
          </FactRow>
        )}
      </Group>
      {!embedded && (
        <DeleteButton
          label={task.name ?? task.taskId}
          blocked={deleteBlocker(deployment, "task", task.taskId)}
          base={base}
          onDelete={() =>
            changeConfig("deleteTaskConfig", {
              taskId: task.taskId,
              nodeDid: deployment.nodeDid,
            })
          }
        />
      )}
    </>
  );
}

/** Says what a Run button does, or why it can't. */
function RunHint({
  blocked,
  children,
}: {
  blocked: string | null;
  children: ReactNode;
}) {
  return (
    <Hint label={blocked ?? "Run the task now"}>
      {/* a disabled button takes no pointer, so its hint hangs on a wrapper */}
      <span className="inline-flex" tabIndex={blocked ? 0 : undefined}>
        {children}
      </span>
    </Hint>
  );
}

/** The task page's header and cards, as the node and agent pages': its name
    and state, then what it runs with, when, and how its last run went. */
function TaskSummary({
  deployment,
  task,
  draft,
  edit,
  run,
}: {
  deployment: NodeView;
  task: TaskView;
  /** what the header shows and switches, as the form has it */
  draft: {
    name: string;
    description: string;
    tags: string[];
    enabled: boolean;
    onEnabled: (enabled: boolean) => void;
  };
  edit: { open: boolean; onToggle: () => void; onTags: () => void; controls: string };
  run: {
    onRun: () => void;
    running: boolean;
    /** why Run can't start now, if it can't */
    blocked: string | null;
    /** the session the last Run started from this page */
    started: string | null;
  };
}) {
  useTimeFormat();
  const agent = agentOf(deployment, task.agentDid);
  const runs = whenItRuns(deployment, task);
  /* green only for a task that runs on its own */
  const automatic =
    task.enabled !== false &&
    deployment.triggers.some((x) => x.config.task_id === task.taskId);
  const last = task.runHistory[0];
  const status = task.recentRuns.lastStatus;
  const failed = Boolean(task.recentRuns.lastError) || /fail|error/i.test(status ?? "");
  const section = (section: string, item?: string) => ({
    name: "agent" as const,
    nodeDid: deployment.nodeDid,
    section,
    ...(item ? { item } : {}),
  });
  return (
    <div className="@container mb-8 grid gap-4">
      <div className="flex items-start gap-4">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2
              className={cn(
                "truncate font-heading text-lg font-medium",
                draft.enabled ? "text-heading" : "text-muted-foreground",
              )}
            >
              {draft.name.trim() || task.taskId}
            </h2>
            {!draft.enabled && <Badge variant="outline">Disabled</Badge>}
            <Button
              size="xs"
              variant="quiet"
              aria-expanded={edit.open}
              aria-controls={edit.controls}
              onClick={edit.onToggle}
            >
              {edit.open ? (
                "Done"
              ) : (
                <>
                  <Pencil /> Edit
                </>
              )}
            </Button>
          </div>
          {draft.description.trim() && (
            <p className="mt-0.5 text-sm text-foreground/80">{draft.description}</p>
          )}
          {draft.tags.length > 0 && (
            <ul aria-label="Tags" className="mt-2 flex flex-wrap gap-1">
              {draft.tags.map((tag) => (
                <li key={tag}>
                  <button
                    type="button"
                    onClick={edit.onTags}
                    className="cursor-pointer rounded-md bg-muted px-1.5 py-0.5 text-xs text-muted-foreground transition-colors outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50"
                  >
                    {tag}
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-3">
          {/* switched here, saved with the rest of the form */}
          <label className="flex items-center gap-2.5 text-sm">
            {draft.enabled ? "Enabled" : "Disabled"}
            <Switch
              aria-label="Enabled"
              checked={draft.enabled}
              onCheckedChange={draft.onEnabled}
            />
          </label>
          <RunHint blocked={run.blocked}>
            <Button
              size="sm"
              variant="outline"
              disabled={Boolean(run.blocked) || run.running}
              onClick={run.onRun}
            >
              <Play /> {run.running ? "Starting…" : "Run"}
            </Button>
          </RunHint>
        </div>
      </div>
      <div className="grid gap-2 @xl:grid-cols-3">
        <Summary
          label="Runs with"
          to={agent ? section("agents", agent.agentDid) : section("agents")}
        >
          <span className="truncate">{agent?.displayName ?? "No agent"}</span>
        </Summary>
        <Summary label="When it runs" to={section("triggers")}>
          <StateDot tone={runs.problem ? "bad" : automatic ? "good" : "idle"} />
          <span title={runs.problem ?? undefined} className="truncate">
            {runs.when}
          </span>
        </Summary>
        <Summary
          label="Last run"
          to={
            run.started
              ? { name: "session", sessionId: run.started }
              : last?.sessionId
                ? { name: "session", sessionId: last.sessionId }
                : undefined
          }
        >
          {run.started ? (
            <>
              <StateDot tone="busy" />
              <span className="truncate">Running…</span>
            </>
          ) : task.recentRuns.lastAttemptAt ? (
            <>
              <StateDot tone={failed ? "bad" : "idle"} />
              <span className="truncate">
                {status ?? "Started"} · {when(task.recentRuns.lastAttemptAt)}
              </span>
            </>
          ) : (
            <span className="truncate">Never run</span>
          )}
        </Summary>
      </div>
    </div>
  );
}

function whenItRuns(deployment: NodeView, t: TaskView) {
  const triggers = deployment.triggers.filter((x) => x.config.task_id === t.taskId);
  if (t.enabled === false) return { when: "Disabled", problem: "Task is disabled" };
  if (!triggers.length) return { when: "Runs when you run it", problem: null };
  const whens = triggers.map((x) => sourceInWords(deployment, x) ?? "a missing source");
  const bad = triggers.map((x) => triggerReadiness(deployment, x)).find((r) => !r.ok);
  return {
    when:
      whens.length <= 2
        ? whens.join(" and ")
        : `${whens[0]} and ${whens.length - 1} more`,
    problem: bad && !bad.ok ? bad.reason : null,
  };
}

export function taskDocument(deployment: NodeView, t: TaskView) {
  return {
    node_did: deployment.nodeDid,
    task_id: t.taskId,
    display_name: t.name ?? t.taskId,
    description: t.description,
    agent_did: t.agentDid ?? "",
    prompt_template: t.promptTemplate ?? "",
    emit_outcome: t.emitOutcome,
    goal_objective_template: t.goalObjectiveTemplate,
    goal_token_budget: t.goalTokenBudget,
    goal_max_infrastructure_retries: t.goalMaxInfrastructureRetries,
    hooks: t.hooks.length ? t.hooks : null,
    enabled: t.enabled ?? true,
    output_schema_ref: t.outputSchemaRef,
    tags: t.tags.length ? t.tags : null,
  };
}

export function TasksPanel({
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
    section: "tasks",
  };
  const [creating, setCreating] = useState(false);
  return (
    <>
      <NewAutomationDialog
        deployment={deployment}
        open={creating}
        onOpenChange={setCreating}
        forTask
      />
      <ListDetail
        base={base}
        item={item}
        rows={deployment.tasks.map((t) => {
          const w = whenItRuns(deployment, t);
          return {
            id: t.taskId,
            title: t.name ?? t.taskId,
            tags: t.tags,
            meta: `${w.when} · with ${agentOf(deployment, t.agentDid)?.displayName ?? "no agent"}`,
            badge:
              w.problem ??
              (t.recentRuns.lastStatus === "failed" ? "last run failed" : undefined),
            badgeTone: "bad" as const,
            trailing: (
              <RowMenu
                name={t.name ?? t.taskId}
                base={base}
                id={t.taskId}
                enabled={{
                  checked: t.enabled !== false,
                  onChange: (enabled) =>
                    setEnabled(
                      changeConfig,
                      deployment.nodeDid,
                      "Task",
                      t.taskId,
                      enabled,
                    ),
                }}
                onDuplicate={async () => {
                  const task_id = newId("task");
                  await changeConfig("saveTaskConfig", {
                    document: {
                      ...taskDocument(deployment, t),
                      task_id,
                      display_name: `${t.name ?? t.taskId} copy`,
                    },
                  });
                  return task_id;
                }}
                onDelete={() =>
                  changeConfig("deleteTaskConfig", {
                    taskId: t.taskId,
                    nodeDid: deployment.nodeDid,
                  })
                }
                blocked={deleteBlocker(deployment, "task", t.taskId)}
              />
            ),
          };
        })}
        createLabel="New task"
        empty="No tasks. A task is a prompt an agent runs: when you run it, on a schedule, or when something happens."
        onCreate={() => setCreating(true)}
        detail={(id) => {
          const task = deployment.tasks.find((t) => t.taskId === id)!;
          return <TaskEditor key={task.taskId} deployment={deployment} task={task} />;
        }}
      />
    </>
  );
}

import { useState, type RefObject } from "react";
import {
  failureText,
  goalStatusText,
  reasonText,
  sentence,
} from "../../lib/reasonText";
import { ChevronDown, Pause, Pencil, Play, Target, Timer, X, Zap } from "lucide-react";
import type {
  GoalControlAction,
  GoalControlView,
} from "@source-inc/gents-desktop-client";
import type { SessionSummary } from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import { cn } from "@gents/ui/lib/utils";
import { Input } from "@gents/ui/components/input";
import { href } from "@/lib/router";
import { sessionTask } from "@/lib/session-task";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@gents/ui/components/collapsible";
import { Hint } from "./Hint";

import { type ParentWork } from "./parentWork";
import { ArrowUpRight } from "lucide-react";
import { duration } from "./tool-summary";
import { toastFailure } from "@/lib/failure";

export function ParentLine({ work }: { work: ParentWork }) {
  if (!work.parent) return null;
  return (
    <span className="flex min-w-0 items-center gap-1 text-xs text-muted-foreground">
      Started by
      <a
        href={href({ name: "session", sessionId: work.parent.sessionId })}
        className="flex min-w-0 items-center gap-0.5 truncate hover:text-foreground hover:underline"
      >
        {work.parent.summary?.title ?? "another session"}
        <ArrowUpRight className="size-3 shrink-0" />
      </a>
    </span>
  );
}

export function StartedByAutomation({
  summary,
  inherited = false,
  className,
}: {
  summary: SessionSummary;
  inherited?: boolean;
  className?: string;
}) {
  const ran = sessionTask(summary, inherited);
  if (!ran) return null;
  return (
    <span
      className={cn(
        "flex min-w-0 items-center gap-1 text-xs text-muted-foreground",
        className,
      )}
    >
      {summary.triggerKind === "schedule" ? (
        <Timer className="size-3 shrink-0" />
      ) : summary.triggerKind === "event" ? (
        <Zap className="size-3 shrink-0" />
      ) : (
        <Play className="size-3 shrink-0" />
      )}
      {ran.lead}
      {ran.task ? (
        <a
          href={href({
            name: "agent",
            nodeDid: ran.task.nodeDid,
            section: "tasks",
            item: ran.task.taskId,
          })}
          className="truncate hover:text-foreground hover:underline"
        >
          {ran.name}
        </a>
      ) : (
        <span className="truncate">{ran.name}</span>
      )}
      {ran.how && <span className="shrink-0">· {ran.how}</span>}
    </span>
  );
}

/** a title edited in place: Enter or leaving it renames, Escape keeps it */
export function RenameField({
  title,
  onRename,
  onDone,
  typed,
  className,
}: {
  title: string;
  onRename: (title: string) => Promise<void>;
  onDone: () => void;
  /** what is typed so far, for a field that is drawn again elsewhere */
  typed?: RefObject<string | null>;
  className?: string;
}) {
  const [draft, setDraft] = useState(() => typed?.current ?? title);
  const submit = async () => {
    const next = draft.trim();
    onDone();
    if (!next || next === title) {
      setDraft(title);
      return;
    }
    try {
      await onRename(next);
    } catch (e) {
      toastFailure("rename the session", e);
      setDraft(title);
    }
  };
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      <Input
        autoFocus
        aria-label={`Rename ${title}`}
        value={draft}
        onChange={(e) => {
          setDraft(e.target.value);
          if (typed) typed.current = e.target.value;
        }}
        onBlur={() => void submit()}
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            setDraft(title);
            onDone();
          }
        }}
        className={className}
      />
    </form>
  );
}

export function Title({
  title,
  onRename,
  editing: held,
  onEditingChange,
  typed,
}: {
  title: string;
  onRename: (title: string) => Promise<void>;
  /** held by the screen where its menu can start the rename too */
  editing?: boolean;
  onEditingChange?: (editing: boolean) => void;
  typed?: RefObject<string | null>;
}) {
  const [own, setOwn] = useState(false);
  const editing = held ?? own;
  const setEditing = onEditingChange ?? setOwn;
  if (editing)
    return (
      <RenameField
        title={title}
        onRename={onRename}
        onDone={() => setEditing(false)}
        typed={typed}
        className="h-8 w-[28rem] max-w-full font-heading text-lg font-medium text-heading"
      />
    );
  return (
    <span className="group/title flex items-center gap-1">
      <h1 className="font-heading text-lg font-medium text-heading">{title}</h1>
      <Hint label="Rename">
        <Button
          variant="quiet"
          size="icon-xs"
          aria-label={`Rename ${title}`}
          className="opacity-0 transition-opacity group-hover/title:opacity-100 focus-visible:opacity-100 [@media(hover:none)]:hidden"
          onClick={() => setEditing(true)}
        >
          <Pencil />
        </Button>
      </Hint>
    </span>
  );
}

/** The controls the runtime's goal transitions allow from each status; it
    refuses any other with a reason. */
const GOAL_CONTROLS: Record<string, readonly ("pause" | "resume" | "edit" | "stop")[]> =
  {
    active: ["pause", "edit", "stop"],
    budget_limited: ["resume", "edit", "stop"],
    paused: ["resume", "edit", "stop"],
    blocked: ["resume", "edit", "stop"],
    usage_limited: ["resume", "stop"],
  };

/** A chat whose Goal is not a current verified fact: it names why and offers
    no Goal action (Lean `SessionObservation.shown`). */
export function GoalUnavailable({ label, text }: { label: string; text: string }) {
  return (
    <div
      className="mb-2 flex items-start gap-2 rounded-xl border border-border bg-raised px-3 py-2 text-sm"
      data-testid="goal-unavailable"
    >
      <Target className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
      <span className="shrink-0 font-medium text-muted-foreground">{label}</span>
      <span className="min-w-0 text-muted-foreground">{text}</span>
    </div>
  );
}

/** How a Goal that waits for its user runs again. */
const GOAL_RESUME: Record<string, string> = {
  blocked: "Reply in this chat, or press Resume.",
  budget_limited: "Raise or lift the budget, then press Resume.",
  paused:
    "Press Resume. What a blocked report does, and the goal's ceilings, are set with `gents automation goal policy`.",
};

/* Decimal strings carry the runtime's signed 64-bit counters; display
   tolerates the precision a number loses past 2^53. */
const count = (value: string | null) => (value ? Number(value) : 0);

export function Goal({
  goal,
  stale = false,
  onEdit,
  onControl,
}: {
  goal: GoalControlView;
  /** The last read Goal, shown while a refresh has not completed: marked as
      not current and offering no Goal action. */
  stale?: boolean;
  onEdit?: () => void;
  onControl?: (action: Exclude<GoalControlAction, { kind: "create" | "edit" }>) => void;
}) {
  const [open, setOpen] = useState(false);
  const wrapping = goal.wrapupRequested && !goal.wrapupCompleted;
  /* A budget-limited Goal still in its wrap-up turn can only be paused or
     stopped; once the wrap-up finished it waits for its user. */
  const allowed =
    goal.status === "budget_limited" && wrapping
      ? (["pause", "stop"] as const)
      : (GOAL_CONTROLS[goal.status] ?? []);
  const controls = onControl && !stale ? allowed : [];
  const tokenBudget = count(goal.tokenBudget);
  const activeTimeSeconds = count(goal.activeTimeSeconds);
  const continuationSequence = count(goal.continuationSequence);
  const used = tokenBudget ? count(goal.tokensUsed) / tokenBudget : null;
  const blocked = goal.status === "blocked";
  /* A budget-limited stop also completes wrap-up; runtime status records
     whether the goal was met. */
  const state =
    goal.status === "complete"
      ? "met"
      : goal.status === "blocked"
        ? "waiting for you"
        : goal.status === "paused"
          ? "paused"
          : goal.status === "usage_limited"
            ? "· usage limit reached"
            : goal.status === "budget_limited"
              ? "· budget reached"
              : null;
  const resume = GOAL_RESUME[goal.status];
  const phrase = [
    state ? `Goal ${state}` : "Goal",
    wrapping && goal.status !== "complete" ? "· wrapping up" : null,
  ]
    .filter(Boolean)
    .join(" ");
  return (
    <Collapsible
      open={open}
      onOpenChange={setOpen}
      className={cn(
        "mb-2 rounded-xl border border-border bg-raised text-sm",
        blocked && "border-destructive/30",
      )}
    >
      <div className="flex items-center gap-2 px-3 py-2">
        <Target
          className={cn("size-4 shrink-0", blocked ? "text-destructive" : "text-ink")}
        />
        <span className={cn("shrink-0 font-medium", blocked && "text-destructive")}>
          {phrase}
        </span>
        {goal.objective && (
          <span
            className="min-w-0 truncate text-muted-foreground"
            title={goal.objective}
          >
            {goal.objective}
          </span>
        )}
        {stale && (
          <span
            className="shrink-0 text-xs text-muted-foreground"
            data-testid="goal-not-current"
          >
            Not current · couldn't refresh
          </span>
        )}
        {activeTimeSeconds > 0 && (
          <span className="ml-auto shrink-0 font-mono text-xs text-muted-foreground tabular-nums">
            {duration(activeTimeSeconds * 1000)}
          </span>
        )}
        {controls.length > 0 && (
          <span
            className={cn(
              "flex shrink-0 items-center",
              activeTimeSeconds > 0 ? "" : "ml-auto",
            )}
          >
            {controls.includes("pause") && (
              <Hint label="Pause Goal">
                <Button
                  variant="quiet"
                  size="icon-xs"
                  aria-label="Pause Goal"
                  onClick={() => onControl?.({ kind: "pause" })}
                >
                  <Pause />
                </Button>
              </Hint>
            )}
            {controls.includes("resume") && (
              <Hint label="Resume Goal">
                <Button
                  variant="quiet"
                  size="icon-xs"
                  aria-label="Resume Goal"
                  onClick={() => onControl?.({ kind: "resume" })}
                >
                  <Play />
                </Button>
              </Hint>
            )}
            {controls.includes("edit") && onEdit && (
              <Hint label="Edit Goal">
                <Button
                  variant="quiet"
                  size="icon-xs"
                  aria-label="Edit Goal"
                  onClick={onEdit}
                >
                  <Pencil />
                </Button>
              </Hint>
            )}
            {controls.includes("stop") && (
              <Hint label="Remove Goal">
                <Button
                  variant="quiet"
                  size="icon-xs"
                  aria-label="Remove Goal"
                  onClick={() => onControl?.({ kind: "stop" })}
                >
                  <X />
                </Button>
              </Hint>
            )}
          </span>
        )}
        <CollapsibleTrigger
          render={<Button variant="quiet" size="icon-xs" />}
          aria-label={open ? "Hide Goal detail" : "Show Goal detail"}
          className={cn(
            "shrink-0",
            activeTimeSeconds > 0 || controls.length > 0 ? "" : "ml-auto",
          )}
        >
          <ChevronDown
            className={cn("size-3.5 transition-transform", open && "rotate-180")}
          />
        </CollapsibleTrigger>
      </div>
      <CollapsibleContent className="max-h-48 overflow-y-auto border-t border-border/60 px-3 py-2">
        {used !== null && (
          <div className="grid gap-1">
            <div className="flex items-baseline justify-between text-xs text-muted-foreground">
              <span>Budget</span>
              <span className="font-mono tabular-nums">
                {Math.round(used * 100)}% of {Math.round(tokenBudget / 1000)}k tokens
              </span>
            </div>
            <div className="h-1 overflow-hidden rounded-full bg-muted">
              <div
                className={cn(
                  "h-full rounded-full",
                  used > 0.9 ? "bg-destructive" : "bg-brand",
                )}
                style={{ width: `${Math.min(100, Math.round(used * 100))}%` }}
              />
            </div>
          </div>
        )}
        <dl className="mt-2 grid gap-1 text-xs text-muted-foreground">
          {continuationSequence > 0 && (
            <div className="flex justify-between gap-4">
              <dt>Continued</dt>
              <dd className="font-mono tabular-nums">
                {goal.continuationSequence}{" "}
                {continuationSequence === 1 ? "time" : "times"}
              </dd>
            </div>
          )}
          {goal.status && (
            <div className="flex justify-between gap-4">
              <dt>Status</dt>
              <dd className="text-right">{goalStatusText(goal.status)}</dd>
            </div>
          )}
          {goal.blockedReason && (
            <div className="flex justify-between gap-4" title={goal.blockedReason}>
              <dt className="shrink-0">What it needs</dt>
              <dd className="text-right text-foreground">
                {reasonText(goal.blockedReason)}
              </dd>
            </div>
          )}
          {resume && !wrapping && (
            <div className="flex justify-between gap-4" data-testid="goal-resume-hint">
              <dt className="shrink-0">To resume</dt>
              <dd className="text-right">{resume}</dd>
            </div>
          )}
          {goal.lastFailure && (
            <div className="flex justify-between gap-4" title={goal.lastFailure}>
              <dt className="shrink-0">Last failure</dt>
              <dd className="text-right text-destructive">
                {failureText(goal.lastFailure) ?? reasonText(goal.lastFailure)}
              </dd>
            </div>
          )}
          {goal.completionEvidence && (
            <div className="flex justify-between gap-4">
              <dt className="shrink-0">How it was met</dt>
              <dd className="text-right">{sentence(goal.completionEvidence)}</dd>
            </div>
          )}
        </dl>
      </CollapsibleContent>
    </Collapsible>
  );
}

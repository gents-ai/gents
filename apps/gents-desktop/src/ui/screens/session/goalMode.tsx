import { useState, type KeyboardEvent } from "react";
import { Target, X } from "lucide-react";
import type { GoalControlView } from "@source-inc/gents-desktop-client";
import { GOAL_STALE_HOLD, type GoalShown } from "@/hooks/goalState";
import type { SlashCommand } from "@/ui/screens/useSlashMenu";

/** A met or removed goal can be replaced; the runtime refuses to replace any
    other, and starts no goal while the session is busy. */
export const goalIsLive = (goal: GoalControlView | null | undefined) =>
  Boolean(goal) && goal?.status !== "complete" && goal?.status !== "stopped";

export const goalIsEditable = (goal: GoalControlView | null | undefined) =>
  goal?.status === "active" || goal?.status === "paused";

/** `/goal` for what the chat shows; `null` is a new chat, which a Goal
    starts. Only a current Goal or current absence offers it (Lean
    `SessionObservation.offered`). */
export function goalCommand(shown: GoalShown | null, busy: boolean): SlashCommand {
  if (shown?.kind === "unavailable")
    return { id: "goal", description: shown.hold, disabled: true };
  if (shown?.kind === "pending")
    return {
      id: "goal",
      description: "Available once this chat's Goal is read",
      disabled: true,
    };
  if (shown?.kind === "goal" && !shown.current)
    return { id: "goal", description: GOAL_STALE_HOLD, disabled: true };
  const goal = shown?.kind === "goal" ? shown.goal : null;
  if (goalIsEditable(goal))
    return { id: "goal", description: "Edit this session's Goal" };
  if (goalIsLive(goal))
    return {
      id: "goal",
      description: "Resume or remove this session's Goal first",
      disabled: true,
    };
  if (busy)
    return {
      id: "goal",
      description: "Available when the Agent finishes",
      disabled: true,
    };
  return {
    id: "goal",
    description: "Set a Goal the Agent works toward until it's met",
  };
}

type GoalMode = { kind: "create" } | { kind: "edit"; draft: string };

/** The composer holding a goal's objective instead of a message: `/goal`
    starts one, the goal banner's Edit changes the current one. */
export function useGoalMode({
  draft,
  setDraft,
  onSet,
  onEdit,
}: {
  draft: string;
  setDraft: (next: string) => void;
  onSet: (objective: string) => Promise<boolean>;
  onEdit?: (objective: string) => Promise<void>;
}) {
  const [mode, setMode] = useState<GoalMode | null>(null);
  const leave = () => {
    if (mode?.kind === "edit") setDraft(mode.draft);
    setMode(null);
  };
  const submit = async (text: string) => {
    if (mode?.kind === "edit" && onEdit) {
      await onEdit(text);
      setDraft(mode.draft);
      setMode(null);
      return;
    }
    if (await onSet(text)) setMode(null);
  };
  const onKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (!mode) return;
    if (event.key === "Escape" || (event.key === "Backspace" && draft === "")) {
      event.preventDefault();
      leave();
    }
  };
  return {
    mode: mode?.kind ?? null,
    create: () => setMode({ kind: "create" }),
    edit: (objective: string) => {
      setMode({ kind: "edit", draft });
      setDraft(objective);
    },
    leave,
    submit,
    onKeyDown,
  };
}

export function GoalChip({
  editing,
  onCancel,
}: {
  editing: boolean;
  onCancel: () => void;
}) {
  return (
    <div className="flex items-center gap-2 px-2 pt-2" data-testid="goal-mode">
      <span className="inline-flex h-6 items-center gap-1.5 rounded-full border border-border bg-background pr-1 pl-2 text-xs text-muted-foreground">
        <Target className="size-3 shrink-0" />
        <span className="text-foreground">{editing ? "Editing Goal" : "Goal"}</span>
        <button
          type="button"
          aria-label={editing ? "Cancel editing the Goal" : "Leave Goal mode"}
          title="Cancel (Esc)"
          onClick={onCancel}
          className="grid size-4 cursor-pointer place-items-center rounded-full hover:bg-accent hover:text-foreground"
        >
          <X className="size-3" />
        </button>
      </span>
    </div>
  );
}

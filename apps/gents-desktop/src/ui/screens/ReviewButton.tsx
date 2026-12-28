import { FileDiff } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import { cn } from "@gents/ui/lib/utils";
import { dockScopeOf, useDockFor } from "@/ui/app/workspace";
import { useFleet } from "@/ui/hooks/useFleet";
import { useSelectedSessionValue } from "@/ui/hooks/useSelectedSession";
import { Hint } from "@/ui/screens/Hint";
import { usePendingReview, useSessionReviewReads } from "@/hooks/sessionReview";
import type { SessionScope } from "@/lib/recordedFiles";
import { startedUnderId } from "@/ui/hooks/useFleet";
import { changesView, useShownChanges } from "./changes";

const SURFACE = "changes";

/** How many files the session changed that nobody has kept or undone, which
    opens them in the Changes panel. */
export function ReviewButton({
  scope,
  className,
}: {
  scope: SessionScope;
  className?: string;
}) {
  /* a turn, here or in a session it started, began or ended */
  const turn = useSelectedSessionValue((session) =>
    JSON.stringify([session?.latestRequestId, session?.turnState]),
  );
  const started = useFleet((state) => {
    const { started, running } = startedUnderId(state, scope.sessionId);
    return `${started}/${running}`;
  });
  useSessionReviewReads(scope, `${turn} ${started}`);
  const { files } = usePendingReview(scope);
  const shown = useShownChanges(scope);
  const { dock, openSurface, closeTab } = useDockFor(
    dockScopeOf("session", scope.sessionId),
  );
  const showing = dock.open && dock.active === SURFACE && !shown;
  if (files.length === 0) return null;
  const label = `Review ${files.length} changed ${files.length === 1 ? "file" : "files"}`;
  return (
    <Hint label={label}>
      <Button
        variant="ghost"
        size="sm"
        aria-label={label}
        aria-pressed={showing}
        className={cn(
          "h-7 shrink-0 gap-1 px-2 text-xs text-muted-foreground tabular-nums",
          showing && "bg-accent text-foreground",
          className,
        )}
        onClick={() => {
          if (showing) return closeTab(SURFACE);
          changesView.review(scope);
          openSurface(SURFACE);
        }}
      >
        <FileDiff className="size-3.5" />
        {files.length}
      </Button>
    </Hint>
  );
}

import { useMemo } from "react";
import { FileDiff } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import type { SurfaceContext } from "@/app/surfaces";
import { useSelectedSessionValue } from "@/hooks/useSelectedSession";
import { useFlag } from "@/preferences";
import { changesView, useShownChanges } from "./changes";
import { PanelEmpty } from "./PanelEmpty";
import { ReviewSurface } from "./ReviewSurface";
import { TurnDiffs } from "./TurnDiffs";

export function ChangesSurface({ sessionId }: SurfaceContext) {
  const nodeDid = useSelectedSessionValue((session) =>
    session && session.sessionId === sessionId ? session.nodeDid : null,
  );
  const scope = useMemo(
    () => (sessionId && nodeDid ? { nodeDid, sessionId } : null),
    [nodeDid, sessionId],
  );
  const shown = useShownChanges(scope);
  const reviewing = useFlag("review-changes");
  if (!scope)
    return (
      <PanelEmpty icon={FileDiff} title="No chat open">
        Open a chat to see the files it changed.
      </PanelEmpty>
    );
  if (!shown && !reviewing)
    return (
      <PanelEmpty icon={FileDiff} title="No file chosen">
        Choose a file under a reply to see what that turn changed.
      </PanelEmpty>
    );
  if (!shown)
    return (
      <ReviewSurface
        key={JSON.stringify([scope.nodeDid, scope.sessionId])}
        scope={scope}
      />
    );
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex items-center justify-between gap-2 border-b border-border px-3 py-1.5 text-xs text-muted-foreground">
        <span className="min-w-0 truncate">Changes from one turn</span>
        {reviewing && (
          <Button variant="ghost" size="sm" onClick={() => changesView.review(scope)}>
            Review all changes
          </Button>
        )}
      </div>
      <div className="min-h-0 flex-1">
        <TurnDiffs
          key={JSON.stringify([scope.nodeDid, scope.sessionId, shown.turn])}
          shown={shown}
          onChoose={(path) => changesView.choose(scope, path)}
        />
      </div>
    </div>
  );
}

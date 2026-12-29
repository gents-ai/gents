import { useLayoutEffect, useMemo, useState } from "react";
import { FileDiff } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import type { SurfaceContext } from "@/ui/app/surfaces";
import { useSelectedSessionValue } from "@/ui/hooks/useSelectedSession";
import { useFlag } from "@/ui/preferences";
import type { SessionScope } from "@/lib/recordedFiles";
import {
  changesView,
  preferShown,
  useLoadedTurns,
  useShownChanges,
  type ShownChanges,
} from "./changes";
import { PanelEmpty } from "./PanelEmpty";
import { ReviewSurface } from "./ReviewSurface";
import { TurnDiffs } from "./TurnDiffs";
import { TurnPicker } from "./TurnPicker";
import { WrapButton } from "./WrapButton";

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
  const key = JSON.stringify([scope.nodeDid, scope.sessionId]);
  if (!shown && reviewing) return <ReviewSurface key={key} scope={scope} />;
  return <TurnSurface key={key} scope={scope} chosen={shown} />;
}

/** One turn's changes: the one chosen, else the latest there was when the
    panel opened, which stays while later turns finish. */
function TurnSurface({
  scope,
  chosen,
}: {
  scope: SessionScope;
  chosen?: ShownChanges;
}) {
  const reviewing = useFlag("review-changes");
  const loaded = useLoadedTurns(scope);
  const latest = loaded?.turns[loaded.turns.length - 1];
  const [opened, setOpened] = useState<string | undefined>(latest?.turn);
  if (!opened && latest) setOpened(latest.turn);
  const live = chosen
    ? loaded?.turns.find((t) => t.turn === chosen.turn)
    : ((opened ? loaded?.turns.find((t) => t.turn === opened) : undefined) ?? latest);
  const liveTurn = live?.turn;
  const liveFiles = live?.files;
  const liveSequence = live?.sequence;
  const shown = useMemo<ShownChanges | undefined>(() => {
    if (chosen) {
      if (!liveFiles) return chosen;
      const path = liveFiles.some((f) => f.path === chosen.path)
        ? chosen.path
        : liveFiles[0]!.path;
      return {
        scope,
        turn: chosen.turn,
        files: liveFiles,
        path,
        sequence: liveSequence ?? chosen.sequence,
      };
    }
    if (liveTurn && liveFiles)
      return {
        scope,
        turn: liveTurn,
        files: liveFiles,
        path: liveFiles[0]!.path,
        sequence: liveSequence,
      };
    return undefined;
  }, [scope, chosen, liveTurn, liveFiles, liveSequence]);
  useLayoutEffect(() => {
    if (shown) preferShown(shown);
  }, [shown]);
  if (!shown)
    return (
      <PanelEmpty icon={FileDiff} title="No changes yet">
        {loaded?.earlier
          ? "Scroll up in the chat to load earlier turns."
          : "Files the agent changes will appear here when its turn ends."}
      </PanelEmpty>
    );
  return (
    <div className="@container flex h-full min-h-0 flex-col">
      <div className="flex items-center justify-between gap-2 border-b border-border py-1.5 pr-2 pl-3 text-xs text-muted-foreground">
        <TurnPicker scope={scope} turn={shown.turn} sequence={shown.sequence} />
        <WrapButton />
        {reviewing && (
          <Button variant="ghost" size="sm" onClick={() => changesView.review(scope)}>
            Review all changes
          </Button>
        )}
      </div>
      <div className="min-h-0 flex-1">
        <TurnDiffs
          key={shown.turn}
          shown={shown}
          onChoose={(path) => changesView.show({ ...shown, path })}
        />
      </div>
    </div>
  );
}

import { ChevronLeft, ChevronRight } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import { openAt } from "@/app/messagePlaces";
import type { ChangedTurn } from "@/lib/turnChanges";
import type { SessionScope } from "../../lib/recordedFiles";
import { changesView, useLoadedTurns } from "./changes";
import { Hint } from "./Hint";
import { Age } from "./time";

/** Names the turn the Changes panel shows by the message that began it, and
    steps between the chat's turns that changed files, taking the chat to
    each one's first edit. */
export function TurnPicker({ scope, turn }: { scope: SessionScope; turn: string }) {
  const { turns, earlier } = useLoadedTurns(scope) ?? { turns: [], earlier: false };
  const index = turns.findIndex((t) => t.turn === turn);
  const { label, at } = turns[index] ?? { label: "Changes from one turn", at: null };
  const before = turns[index - 1];
  /* a turn no longer loaded is older than all that are, so the first is next */
  const after = turns[index + 1];
  const go = (to: ChangedTurn) => {
    changesView.showTurn(scope, to);
    if (to.sequence !== null)
      openAt({ ...scope, sequence: to.sequence, itemKey: to.step });
  };
  const hint = !before && earlier ? "Scroll up in the chat for earlier turns" : null;
  const previous = (
    <Button
      variant="ghost"
      size="icon-sm"
      aria-label="Previous turn"
      aria-description={hint ?? undefined}
      disabled={!before}
      onClick={() => before && go(before)}
    >
      <ChevronLeft />
    </Button>
  );
  return (
    <>
      <span className="flex min-w-0 flex-1 gap-1.5">
        <span className="min-w-0 truncate" title={label}>
          {label}
        </span>
        {at && (
          <span className="hidden shrink-0 tabular-nums @xs:inline">
            · <Age iso={at} />
          </span>
        )}
      </span>
      {(before || after || earlier) && (
        <span className="flex shrink-0 items-center">
          {hint ? (
            /* a disabled button takes no hover of its own */
            <Hint label={hint}>
              <span>{previous}</span>
            </Hint>
          ) : (
            previous
          )}
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label="Next turn"
            disabled={!after}
            onClick={() => after && go(after)}
          >
            <ChevronRight />
          </Button>
        </span>
      )}
    </>
  );
}

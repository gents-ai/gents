import { ChevronLeft, ChevronRight } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import { openAt } from "@/ui/app/messagePlaces";
import type { ChangedTurn } from "@/ui/lib/turnChanges";
import type { SessionScope } from "@/lib/recordedFiles";
import { changesView, useLoadedTurns } from "./changes";
import { Hint } from "./Hint";
import { Age } from "./time";

function neighbors(
  turns: readonly ChangedTurn[],
  index: number,
  sequence: number | null | undefined,
  newer: boolean,
): { before?: ChangedTurn; after?: ChangedTurn } {
  if (index >= 0) return { before: turns[index - 1], after: turns[index + 1] };
  if (sequence != null) {
    let before: ChangedTurn | undefined;
    let after: ChangedTurn | undefined;
    for (const candidate of turns) {
      if (candidate.sequence === null) continue;
      if (candidate.sequence < sequence) before = candidate;
      else if (candidate.sequence > sequence && !after) after = candidate;
    }
    return { before, after };
  }
  return newer ? {} : { after: turns[0] };
}

/** Names the turn the Changes panel shows by the message that began it, and
    steps between the chat's turns that changed files, taking the chat to
    each one's first edit. */
export function TurnPicker({
  scope,
  turn,
  sequence = null,
}: {
  scope: SessionScope;
  turn: string;
  sequence?: number | null;
}) {
  const {
    turns,
    earlier,
    newer = false,
  } = useLoadedTurns(scope) ?? { turns: [], earlier: false, newer: false };
  const index = turns.findIndex((t) => t.turn === turn);
  const { label, at } = turns[index] ?? { label: "Changes from one turn", at: null };
  const { before, after } = neighbors(turns, index, sequence, newer);
  const go = (to: ChangedTurn) => {
    changesView.showTurn(scope, to);
    if (to.sequence !== null)
      openAt({ ...scope, sequence: to.sequence, itemKey: to.step, open: true });
  };
  const previousHint =
    !before && earlier ? "Scroll up in the chat for earlier turns" : null;
  const nextHint = !after && newer ? "Scroll down in the chat for later turns" : null;
  const previous = (
    <Button
      variant="ghost"
      size="icon-sm"
      aria-label="Previous turn"
      aria-description={previousHint ?? undefined}
      disabled={!before}
      onClick={() => before && go(before)}
    >
      <ChevronLeft />
    </Button>
  );
  const next = (
    <Button
      variant="ghost"
      size="icon-sm"
      aria-label="Next turn"
      aria-description={nextHint ?? undefined}
      disabled={!after}
      onClick={() => after && go(after)}
    >
      <ChevronRight />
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
      {(before || after || earlier || newer) && (
        <span className="flex shrink-0 items-center">
          {previousHint ? (
            /* a disabled button takes no hover of its own */
            <Hint label={previousHint}>
              <span>{previous}</span>
            </Hint>
          ) : (
            previous
          )}
          {nextHint ? (
            <Hint label={nextHint}>
              <span>{next}</span>
            </Hint>
          ) : (
            next
          )}
        </span>
      )}
    </>
  );
}

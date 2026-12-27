import { useCallback, useEffect, useMemo, useState } from "react";
import { FileDiff } from "lucide-react";
import { toast } from "sonner";
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@gents/ui/components/alert-dialog";
import { Button } from "@gents/ui/components/button";
import type { SessionReview } from "@source-inc/gents-desktop-client";
import { keptFiles } from "@/app/keptFiles";
import { useHomeDid } from "@/hooks/useClient";
import { useSelectedSessionValue } from "@/hooks/useSelectedSession";
import type { PendingFile } from "@/lib/sessionReview";
import {
  pendingUnder,
  usePendingReview,
  useReloadSessionReview,
  useReviewUndo,
} from "../../hooks/sessionReview";
import { errorText } from "../../lib/errorText";
import type { SessionScope } from "../../lib/recordedFiles";
import { TurnDiffs, type ReviewActions } from "./TurnDiffs";
import { PanelEmpty } from "./PanelEmpty";
import { fileName } from "./TurnChanges";
import { WrapButton } from "./WrapButton";

const plural = (count: number, one: string) =>
  `${count} ${one}${count === 1 ? "" : "s"}`;

const unreadableText = (edits: number) =>
  `The agent made ${plural(edits, "edit")} that this desktop has no access to, so ${
    edits === 1 ? "it" : "they"
  } can’t be shown or undone here.`;

/** Everything the session changed that nobody has kept or undone, across its
    turns, with Keep and Undo for each file and for all of them. */
export function ReviewSurface({ scope }: { scope: SessionScope }) {
  const { review, failed, files, commands = [] } = usePendingReview(scope);
  const reload = useReloadSessionReview(scope);
  useEffect(() => void reload(), [reload]);
  const [path, setPath] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  /* the panel moves on to the next file left, rather than back to the top */
  const decide = useCallback(
    (decided: readonly PendingFile[], lastCommand?: { edit: string; at: string }) => {
      const at = files.findIndex((pending) => pending === decided[0]);
      const left = (pending: PendingFile) => !decided.includes(pending);
      const next = files.slice(at + 1).find(left) ?? files.filter(left).pop();
      setPath(next?.file.path ?? null);
      keptFiles.keep(
        scope,
        decided.map(({ file, through, at }) => ({ path: file.path, through, at })),
        lastCommand,
      );
    },
    [scope, files],
  );
  const { undo, undoing } = useUndo(scope, reload, decide, review);
  const changed = useMemo(() => files.map((pending) => pending.file), [files]);
  const chosen = changed.find((file) => file.path === path) ?? changed[0];
  const chosenPath = chosen?.path;
  const shown = useMemo(
    () => (chosenPath ? { scope, turn: "", files: changed, path: chosenPath } : null),
    [scope, changed, chosenPath],
  );
  const home = useHomeDid();
  const blocked = undoing
    ? "Undoing…"
    : home !== null && scope.nodeDid !== home
      ? "These files are on another computer. Undo works only where the agent runs."
      : review?.working
        ? "The agent is still working. Undo when it finishes."
        : null;
  const actions = useMemo<ReviewActions>(() => {
    const of = (wanted: string) =>
      files.filter((pending) => pending.file.path === wanted);
    return {
      keep: (wanted) => decide(of(wanted)),
      undo: (wanted) => void undo(of(wanted)),
      blocked,
    };
  }, [files, decide, undo, blocked]);

  if (!review)
    return (
      <PanelEmpty icon={FileDiff} title={failed ? "Couldn’t load changes" : "Changes"}>
        {failed
          ? "The runtime that ran this chat could not be read. Reconnect it, then open this again."
          : "Files the agent changes will appear here to review."}
      </PanelEmpty>
    );
  const latest = commands[commands.length - 1];
  const lastCommand = latest && { edit: latest.toolCallDocId, at: latest.ranAt };
  const notes = <ReviewNotes review={review} commands={commands} />;
  const noted = commands.length > 0 || review.sessionsElsewhere > 0;
  if (!shown && review.unreadableEdits > 0)
    return (
      <PanelEmpty icon={FileDiff} title="Can’t show these changes">
        {unreadableText(review.unreadableEdits)}
      </PanelEmpty>
    );
  if (!shown)
    return (
      <div className="flex h-full min-h-0 flex-col">
        {noted && (
          <div className="flex items-start justify-between gap-2 border-b border-border px-3 py-2">
            {notes}
            {commands.length > 0 && (
              <Button variant="ghost" size="sm" onClick={() => decide([], lastCommand)}>
                Dismiss
              </Button>
            )}
          </div>
        )}
        <div className="min-h-0 flex-1">
          <PanelEmpty icon={FileDiff} title="Nothing to review">
            Files the agent changes will appear here. Choose a file under a reply to see
            one turn again.
          </PanelEmpty>
        </div>
      </div>
    );
  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="review">
      <div className="grid gap-1 border-b border-border px-3 py-2">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-sm">{plural(files.length, "file")} to review</span>
          <span className="flex items-center gap-1">
            <WrapButton />
            <Button
              variant="ghost"
              size="sm"
              disabled={blocked !== null}
              title={blocked ?? undefined}
              onClick={() => setConfirming(true)}
            >
              Undo all
            </Button>
            <Button
              variant="secondary"
              size="sm"
              onClick={() => decide(files, lastCommand)}
            >
              Keep all
            </Button>
          </span>
        </div>
        {notes}
      </div>
      <div className="min-h-0 flex-1">
        <TurnDiffs shown={shown} onChoose={setPath} review={actions} />
      </div>
      <AlertDialog open={confirming} onOpenChange={setConfirming}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Undo {plural(files.length, "file")}?</AlertDialogTitle>
            <AlertDialogDescription>
              Each file goes back to how it was before the changes shown here. A file
              that changed since is left as it is.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <Button
              variant="destructive"
              onClick={() => {
                setConfirming(false);
                void undo(files);
              }}
            >
              Undo all
            </Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
}

/* Undoes files one at a time, so one that can't be undone stops no other.
   Each is undone only while it still stands as this window showed it: a file
   another window kept or undid since is left alone. */
function useUndo(
  scope: SessionScope,
  reload: () => Promise<void>,
  decide: (files: readonly PendingFile[]) => void,
  review: SessionReview | null,
) {
  const { undo: apply, noteUndone } = useReviewUndo(scope);
  const [undoing, setUndoing] = useState(false);
  const undo = useCallback(
    async (files: readonly PendingFile[]) => {
      if (!apply || !review) return;
      setUndoing(true);
      const undone: PendingFile[] = [];
      const refused: string[] = [];
      for (const pending of files) {
        const { path } = pending.file;
        const now = pendingUnder(review, keptFiles.current()).find(
          (left) => left.file.path === path,
        );
        if (now?.from !== pending.from || now.through !== pending.through) {
          refused.push(`${fileName(path)}: reviewed in another window`);
          continue;
        }
        if (!now.undoable) {
          refused.push(
            `${fileName(path)}: its earlier review was cleared to save space, so Undo could reach changes you kept`,
          );
          continue;
        }
        try {
          await apply(pending);
          undone.push(pending);
        } catch (error) {
          refused.push(`${fileName(path)}: ${errorText(error)}`);
        }
      }
      if (undone.length) decide(undone);
      noteUndone(undone.map(({ file }) => file.path));
      setUndoing(false);
      if (undone.length)
        toast(
          undone.length === 1
            ? `Undid changes to ${fileName(undone[0]!.file.path)}`
            : `Undid changes to ${undone.length} files`,
        );
      if (refused.length) {
        toast("Some changes were not undone", { description: refused.join("\n") });
        void reload();
      }
    },
    [apply, noteUndone, review, reload, decide],
  );
  return { undo, undoing };
}

/** What the list cannot show: files that commands changed, and files changed
    on another runtime. */
function ReviewNotes({
  review,
  commands,
}: {
  review: SessionReview;
  commands: readonly { toolCallDocId: string }[];
}) {
  const ran = useMemo(
    () => new Set(commands.map((command) => command.toolCallDocId)),
    [commands],
  );
  const texts = useSelectedSessionValue((session) =>
    JSON.stringify(
      (session?.timelineItems ?? []).flatMap((item) =>
        item.kind === "toolGroup"
          ? item.tools.flatMap((tool) =>
              tool.toolCallDocId &&
              ran.has(tool.toolCallDocId) &&
              tool.presentation.kind === "command"
                ? [tool.presentation.command]
                : [],
            )
          : [],
      ),
    ),
  );
  const listed = JSON.parse(texts) as string[];
  const elsewhere = review.sessionsElsewhere;
  const unreadable = review.unreadableEdits;
  if (!commands.length && !elsewhere && !unreadable) return null;
  return (
    <div className="min-w-0 text-xs text-muted-foreground">
      {commands.length > 0 && (
        <details>
          <summary className="cursor-default">
            {plural(commands.length, "command")} also ran. Files{" "}
            {commands.length === 1 ? "it" : "they"} changed are not listed.
          </summary>
          <ul className="max-h-40 overflow-y-auto py-1 font-mono">
            {listed.map((command, i) => (
              <li key={i} className="truncate" title={command}>
                {command}
              </li>
            ))}
            {listed.length < commands.length && (
              <li className="font-sans">
                {commands.length - listed.length} not loaded here
              </li>
            )}
          </ul>
        </details>
      )}
      {unreadable > 0 && <p>{unreadableText(unreadable)}</p>}
      {elsewhere > 0 && (
        <p>
          {plural(elsewhere, "session")} ran on another runtime. Files changed there are
          not listed.
        </p>
      )}
    </div>
  );
}

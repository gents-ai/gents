import type { ReviewedCommand, SessionReview } from "@source-inc/gents-desktop-client";
import type { ChangedFile } from "./turnChanges";

/** A file with edits nobody has kept or undone yet, and the first and last
    of them. */
export type PendingFile = {
  file: ChangedFile;
  from: string;
  through: string;
};

/* a mark that names none of them reviews none of them */
function after<T extends { toolCallDocId: string }>(
  items: readonly T[],
  mark: string | null,
): readonly T[] {
  if (mark === null) return items;
  return items.slice(items.findIndex((item) => item.toolCallDocId === mark) + 1);
}

/** The files still to review, each with the agents other than the chat's own
    that edited it. */
export function pendingFiles(
  review: SessionReview,
  markOf: (path: string) => string | null,
): PendingFile[] {
  return review.files.flatMap(({ path, edits }) => {
    const pending = after(edits, markOf(path));
    const first = pending[0];
    const last = pending[pending.length - 1];
    if (!first || !last) return [];
    const helpers = pending
      .filter((edit) => edit.sessionId !== review.sessionId)
      .map((edit) => edit.agentDid);
    return [
      {
        from: first.toolCallDocId,
        through: last.toolCallDocId,
        file: {
          path,
          added: 0,
          removed: 0,
          whole: false,
          edits: pending.map((edit) => ({
            path,
            sessionId: edit.sessionId,
            requestId: edit.requestId,
            toolCallDocId: edit.toolCallDocId,
            added: 0,
            removed: 0,
          })),
          ...(helpers.length && { helpers: [...new Set(helpers)] }),
        },
      },
    ];
  });
}

export const pendingCommands = (
  review: SessionReview,
  mark: string | null,
): readonly ReviewedCommand[] => after(review.commands, mark);

const UNDID = "I undid your changes to ";

/** `draft` with a line telling the agent which files were undone, so it does
    not go on as if its edits were still there; a person can edit it or
    delete it before sending. */
export function withUndoNote(draft: string, paths: readonly string[]): string {
  if (!paths.length) return draft;
  /* quoted, so the composer does not read a path as a slash command */
  const quoted = paths.map((path) => `\`${path}\``);
  const lines = draft.split("\n");
  const at = lines.findIndex((line) => line.startsWith(UNDID));
  if (at < 0) {
    const note = `${UNDID}${quoted.join(", ")}`;
    return draft ? `${note}\n\n${draft}` : note;
  }
  const named = lines[at]!.slice(UNDID.length).split(", ");
  lines[at] = UNDID + [...new Set([...named, ...quoted])].join(", ");
  return lines.join("\n");
}

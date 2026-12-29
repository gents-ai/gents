import { useStore } from "zustand";

import { sharedStore } from "@/ui/lib/sharedStore";
import type { SessionScope } from "@/lib/recordedFiles";
import { isLater } from "@/ui/lib/sessionReview";

/** How far a person has reviewed one file of a session on this device: its
    last edit they kept or undid, by tool call, and when the runtime made
    that edit. Later edits are unreviewed. */
type Kept = { node: string; file: string; edit: string; at: string };

/** The marks, and per runtime the latest edit time a dropped mark had
    reached: a file whose pending edits begin by then is listed but not
    undone, since a dropped mark may have kept some of them. */
type KeptFiles = { kept: Kept[]; horizon: Record<string, string> };

export const MARKS_KEPT = 5000;

/* the session's commands share its marks, under a name no file has */
const COMMANDS = "";

const keyOf = (scope: SessionScope, path: string) =>
  [scope.nodeDid, scope.sessionId, path].join("\0");

const later = isLater;

function restore(stored: unknown): KeptFiles {
  const value = stored as { kept?: unknown; horizon?: unknown } | null;
  const kept = (Array.isArray(value?.kept) ? (value.kept as unknown[]) : []).filter(
    (entry): entry is Kept =>
      typeof entry === "object" &&
      entry !== null &&
      ["node", "file", "edit", "at"].every(
        (field) => typeof (entry as Record<string, unknown>)[field] === "string",
      ),
  );
  const horizon = Object.fromEntries(
    Object.entries(
      value?.horizon && typeof value.horizon === "object" ? value.horizon : {},
    ).filter((entry): entry is [string, string] => typeof entry[1] === "string"),
  );
  return capped({ kept, horizon });
}

/* the latest mark per file wins: one file's edits are made in order, so a
   later edit is a further review, whichever window kept it */
function capped({ kept, horizon }: KeptFiles): KeptFiles {
  const byFile = new Map<string, Kept>();
  for (const mark of kept) {
    const held = byFile.get(mark.file);
    if (!held || later(mark.at, held.at)) byFile.set(mark.file, mark);
  }
  const marks = [...byFile.values()].sort((a, b) =>
    later(a.at, b.at) ? -1 : later(b.at, a.at) ? 1 : 0,
  );
  const raised = { ...horizon };
  for (const dropped of marks.slice(MARKS_KEPT)) {
    const reached = raised[dropped.node];
    if (!reached || later(dropped.at, reached)) raised[dropped.node] = dropped.at;
  }
  return { kept: marks.slice(0, MARKS_KEPT), horizon: raised };
}

function join(own: KeptFiles, stored: KeptFiles): KeptFiles {
  const horizon = { ...stored.horizon };
  for (const [node, at] of Object.entries(own.horizon)) {
    const reached = horizon[node];
    if (!reached || later(at, reached)) horizon[node] = at;
  }
  return capped({ kept: [...stored.kept, ...own.kept], horizon });
}

const shared = sharedStore<KeptFiles>({
  key: "gents-kept-files",
  initial: () => ({ kept: [], horizon: {} }),
  restore,
  join,
});

export type KeptView = KeptFiles;

export const useKeptFiles = (): KeptView => useStore(shared.store);

const markOf = (view: KeptView, scope: SessionScope, path: string) => {
  const key = keyOf(scope, path);
  return view.kept.find((entry) => entry.file === key)?.edit ?? null;
};

export const keptFiles = {
  markOf,
  commandMarkOf: (view: KeptView, scope: SessionScope) => markOf(view, scope, COMMANDS),
  horizonOf: (view: KeptView, scope: SessionScope) =>
    view.horizon[scope.nodeDid] ?? null,
  /** the marks as every window has left them by now */
  current(): KeptView {
    let view = shared.store.getState();
    shared.change((fresh) => {
      view = fresh;
      return null;
    });
    return view;
  },
  /** marks each file reviewed through its given edit, which the runtime
      made at `at` */
  keep(
    scope: SessionScope,
    files: readonly { path: string; through: string; at: string }[],
    lastCommand?: { edit: string; at: string },
  ) {
    const marks = files.map((file) => ({
      node: scope.nodeDid,
      file: keyOf(scope, file.path),
      edit: file.through,
      at: file.at,
    }));
    if (lastCommand)
      marks.push({ node: scope.nodeDid, file: keyOf(scope, COMMANDS), ...lastCommand });
    shared.change((fresh) =>
      capped({ kept: [...marks, ...fresh.kept], horizon: fresh.horizon }),
    );
  },
};

export const resetKeptFiles = () => shared.reset();

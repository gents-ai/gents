import { createJSONStorage, persist } from "zustand/middleware";
import { createStore } from "zustand/vanilla";
import { useStore } from "zustand";

import { browserStorage } from "@/lib/storage";
import type { SessionScope } from "../../lib/recordedFiles";

/** How far a person has reviewed one file of a session on this device: its
    last edit they kept or undid, by tool call. Later edits are unreviewed. */
type Kept = { file: string; edit: string };

type KeptFiles = { kept: Kept[] };

/* a mark that is dropped brings a file back for review, so many are held */
export const MARKS_KEPT = 5000;

/* the session's commands share its marks, under a name no file has */
const COMMANDS = "";

const keyOf = (scope: SessionScope, path: string) =>
  [scope.nodeDid, scope.sessionId, path].join("\0");

function restore(stored: unknown): KeptFiles {
  const kept = (stored as { kept?: unknown } | null)?.kept;
  return {
    kept: (Array.isArray(kept) ? kept : [])
      .filter(
        (entry): entry is Kept =>
          typeof entry?.file === "string" && typeof entry?.edit === "string",
      )
      .slice(0, MARKS_KEPT),
  };
}

const store = createStore<KeptFiles>()(
  persist(() => ({ kept: [] }), {
    name: "gents-kept-files",
    version: 1,
    storage: createJSONStorage(() => browserStorage),
    merge: (stored) => restore(stored),
  }),
);

export const useKeptFiles = () => useStore(store, (state) => state.kept);

const markOf = (kept: readonly Kept[], scope: SessionScope, path: string) => {
  const key = keyOf(scope, path);
  return kept.find((entry) => entry.file === key)?.edit ?? null;
};

export const keptFiles = {
  markOf,
  commandMarkOf: (kept: readonly Kept[], scope: SessionScope) =>
    markOf(kept, scope, COMMANDS),
  /** marks each file reviewed through its given edit */
  keep(
    scope: SessionScope,
    files: readonly { path: string; through: string }[],
    lastCommand?: string,
  ) {
    const marks = files.map((file) => ({
      file: keyOf(scope, file.path),
      edit: file.through,
    }));
    if (lastCommand) marks.push({ file: keyOf(scope, COMMANDS), edit: lastCommand });
    const replaced = new Set(marks.map((mark) => mark.file));
    store.setState((state) => ({
      kept: [
        ...marks,
        ...state.kept.filter((entry) => !replaced.has(entry.file)),
      ].slice(0, MARKS_KEPT),
    }));
  },
};

export const resetKeptFiles = () => store.setState({ kept: [] });

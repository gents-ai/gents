import { useStore } from "zustand";
import { createStore } from "zustand/vanilla";
import { preferEdits, preferFile } from "../../lib/fileReads";
import type { SessionScope } from "../../lib/recordedFiles";
import type { ChangedFile, ChangedTurn } from "@/lib/turnChanges";

/** The turn the Changes panel shows, and the file chosen in it. */
export type ShownChanges = {
  scope: SessionScope;
  turn: string;
  files: readonly ChangedFile[];
  path: string;
  sequence?: number | null;
};

const store = createStore<Record<string, ShownChanges>>(() => ({}));

/** The turns with changes in the chat's loaded messages, oldest first. */
export type LoadedTurns = {
  turns: readonly ChangedTurn[];
  /** the chat has earlier messages that are not loaded */
  earlier: boolean;
  /** the chat has newer messages that are not loaded */
  newer?: boolean;
};

/* held only while the chat is drawn, which is what knows its turns */
const loaded = createStore<Record<string, LoadedTurns>>(() => ({}));

const sameTurns = (a: LoadedTurns, b: LoadedTurns) =>
  a.earlier === b.earlier &&
  Boolean(a.newer) === Boolean(b.newer) &&
  a.turns.length === b.turns.length &&
  a.turns.every((turn, i) => {
    const other = b.turns[i]!;
    return (
      turn.turn === other.turn &&
      turn.label === other.label &&
      turn.at === other.at &&
      turn.step === other.step &&
      turn.sequence === other.sequence &&
      turn.files === other.files
    );
  });

const scopeKey = ({ nodeDid, sessionId }: SessionScope) =>
  JSON.stringify([nodeDid, sessionId]);

/** A turn, from its first file. */
export const firstOf = (
  scope: SessionScope,
  { turn, files, sequence }: ChangedTurn,
): ShownChanges => ({ scope, turn, files, path: files[0]!.path, sequence });

/** Puts the shown turn's chosen file, then its other edits, ahead in the queue. */
export function preferShown(shown: ShownChanges) {
  preferFile(shown.scope, shown.path);
  preferEdits(shown.files.flatMap((file) => file.edits));
}

export const changesView = {
  /** showing what is shown again brings its file back to the top and opens it */
  show(shown: ShownChanges) {
    preferShown(shown);
    store.setState({ [scopeKey(shown.scope)]: shown });
  },
  /** shows another of the chat's turns, from its first file */
  showTurn(scope: SessionScope, turn: ChangedTurn) {
    changesView.show(firstOf(scope, turn));
  },
  setLoadedTurns(scope: SessionScope, next: LoadedTurns) {
    const key = scopeKey(scope);
    const was = loaded.getState()[key];
    if (!was || !sameTurns(was, next)) loaded.setState({ [key]: next });
  },
  /** the chat was left; a turn chosen in it stays for the way back */
  dropLoadedTurns(scope: SessionScope) {
    const { [scopeKey(scope)]: _, ...others } = loaded.getState();
    loaded.setState(others, true);
  },
  /** leaves the turn shown, for everything still to review */
  review(scope: SessionScope) {
    const { [scopeKey(scope)]: _, ...others } = store.getState();
    store.setState(others, true);
  },
};

/* The panel's file list stays as the reader left it, across turns; its
   width, dragged, and whether long lines wrap, on this device. */
const WIDTH_KEY = "gents.changes.fileListWidth";
const savedWidth = () => {
  try {
    const width = Number(localStorage.getItem(WIDTH_KEY));
    return width > 0 ? width : null;
  } catch {
    return null;
  }
};
const WRAP_KEY = "gents.changes.wrap";
const savedWrap = () => {
  try {
    return localStorage.getItem(WRAP_KEY) !== "off";
  } catch {
    return true;
  }
};
const layout = createStore(() => ({
  fileList: true,
  wrap: savedWrap(),
  width: savedWidth() as number | null,
}));

export const toggleFileList = () => layout.setState((s) => ({ fileList: !s.fileList }));

export const useFileListOpen = () => useStore(layout, (s) => s.fileList);

export const useWrap = () => useStore(layout, (s) => s.wrap);

export function toggleWrap() {
  const wrap = !layout.getState().wrap;
  layout.setState({ wrap });
  try {
    if (wrap) localStorage.removeItem(WRAP_KEY);
    else localStorage.setItem(WRAP_KEY, "off");
  } catch {}
}

export const useFileListWidth = () => useStore(layout, (s) => s.width);

/** null returns the list to its own width */
export const setFileListWidth = (width: number | null) => layout.setState({ width });

/** Keeps the list's width for the next time, once a drag or step ends. */
export function keepFileListWidth() {
  const { width } = layout.getState();
  try {
    if (width === null) localStorage.removeItem(WIDTH_KEY);
    else localStorage.setItem(WIDTH_KEY, String(Math.round(width)));
  } catch {}
}

export const useShownChanges = (scope: SessionScope | null) =>
  useStore(store, (s) => (scope ? s[scopeKey(scope)] : undefined));

export const useLoadedTurns = (scope: SessionScope) =>
  useStore(loaded, (s) => s[scopeKey(scope)]);

/** The file chosen in the panel when it shows `turn`, else null: a card
    follows only its own turn, so choosing a file redraws no other card. */
export const useChosenPath = (scope: SessionScope, turn: string) =>
  useStore(store, (s) => {
    const shown = s[scopeKey(scope)];
    return shown?.turn === turn ? shown.path : null;
  });

export const resetChangesView = () => {
  preferEdits([]);
  store.setState({}, true);
  loaded.setState({}, true);
  layout.setState({ fileList: true, wrap: true, width: null });
};

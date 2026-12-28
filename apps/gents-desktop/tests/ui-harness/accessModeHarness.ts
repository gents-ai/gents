import type {
  AccessMode,
  AccessModeScope,
  AccessModeState,
  DesktopApiAdapter,
} from "@source-inc/gents-desktop-client";

type Entry = { mode: AccessMode; revision: number; remembered: number };

const SUPPORT = {
  contractVersion: 1,
  workspaceSandbox: true,
  rememberedCommands: true,
  sessionScoped: true,
};

const MODES: readonly AccessMode[] = ["ask", "autoReview", "fullAccess"];

export type AccessModeSeed = { mode: AccessMode; remembered: number };

/** `?access=autoReview&remembered=3`: every folder starts with that default
    and that many remembered commands; without it, no folder has a mode. */
export function accessModeSeed(params: URLSearchParams): AccessModeSeed | undefined {
  const mode = MODES.find((known) => known === params.get("access"));
  if (!mode) return undefined;
  const remembered = Number(params.get("remembered") ?? 0);
  return { mode, remembered: Number.isSafeInteger(remembered) ? remembered : 0 };
}

/** Folder access modes as a node this desktop hosts keeps them: a default
    per agent and folder, and a chat's own entry once it chooses one. A node
    for which `hosted` is false answers as a remote one. */
export function createAccessModeHarness({
  seed,
  hosted,
}: {
  seed?: AccessModeSeed;
  hosted: (nodeDid: string) => boolean;
}): Pick<
  DesktopApiAdapter,
  "readAccessMode" | "saveAccessMode" | "forgetRememberedCommands"
> {
  const entries = new Map<string, Entry>();
  const seeded = new Set<string>();
  const keyOf = (scope: AccessModeScope, sessionId: string | null) =>
    JSON.stringify([scope.nodeDid, scope.agentDid, scope.workspacePath, sessionId]);

  function resolve(scope: AccessModeScope) {
    const folderKey = keyOf(scope, null);
    if (seed && !seeded.has(folderKey)) {
      seeded.add(folderKey);
      entries.set(folderKey, { ...seed, revision: 1 });
    }
    const chatKey = scope.sessionId ? keyOf(scope, scope.sessionId) : null;
    const own = chatKey ? entries.get(chatKey) : undefined;
    const key = own && chatKey ? chatKey : folderKey;
    const entry = own ?? entries.get(folderKey);
    return { key, chatKey, entry, inherited: chatKey !== null && !own && !!entry };
  }

  function view(scope: AccessModeScope): AccessModeState {
    if (!hosted(scope.nodeDid)) return { kind: "remoteUnavailable", support: SUPPORT };
    const { entry, inherited } = resolve(scope);
    return {
      kind: "local",
      support: SUPPORT,
      mode: entry?.mode ?? null,
      rememberedCommands: entry?.remembered ?? 0,
      workspacePath: scope.workspacePath,
      revision: String(entry?.revision ?? 0),
      scope: scope.sessionId
        ? { kind: "session", sessionId: scope.sessionId }
        : { kind: "default" },
      inherited,
    };
  }

  /** the entry a write for one chat goes against, as the node checks it: a
      write names a chat, and a revision counts only within the entry it was
      read from */
  function current(
    scope: AccessModeScope,
    expectedRevision: string,
    expectedWorkspacePath: string,
    expectedInherited: boolean,
  ) {
    if (!scope.sessionId?.trim())
      throw new Error("Start the chat before choosing its permissions.");
    if (!hosted(scope.nodeDid))
      throw new Error(
        "Workspace permissions for this runtime cannot be changed from here.",
      );
    const resolved = resolve(scope);
    if (scope.workspacePath !== expectedWorkspacePath)
      throw new Error("The workspace changed. Reopen permissions before saving.");
    if (
      resolved.inherited !== expectedInherited ||
      String(resolved.entry?.revision ?? 0) !== expectedRevision
    )
      throw new Error("Workspace permissions changed. Reload them and try again.");
    return resolved;
  }

  return {
    async readAccessMode(scope) {
      return view(scope);
    },
    async saveAccessMode({
      scope,
      expectedRevision,
      expectedWorkspacePath,
      expectedInherited,
      mode,
    }) {
      const { key, chatKey, entry, inherited } = current(
        scope,
        expectedRevision,
        expectedWorkspacePath,
        expectedInherited,
      );
      /* a chat's first choice starts its own entry; any change drops what
         the entry remembered */
      entries.set(chatKey ?? key, {
        mode,
        revision: inherited || !entry ? 1 : entry.revision + 1,
        remembered: 0,
      });
      return view(scope);
    },
    async forgetRememberedCommands({ scope, expectedRevision, expectedWorkspacePath }) {
      /* only what the chat's own entry remembers is forgotten */
      if (resolve(scope).key !== keyOf(scope, scope.sessionId))
        throw new Error("This chat has no remembered commands of its own to forget.");
      const { key, entry } = current(
        scope,
        expectedRevision,
        expectedWorkspacePath,
        false,
      );
      if (entry)
        entries.set(key, { ...entry, remembered: 0, revision: entry.revision + 1 });
      return view(scope);
    },
  };
}

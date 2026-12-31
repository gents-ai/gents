import type { AccessMode, AccessModeState } from "@source-inc/gents-desktop-client";

/** Short names for the three modes. An attached editor and the runtime's own
    messages say "Ask for approval" and "Approve for me" for the first two.
    Each line says what the runtime does in that mode: Ask asks before every
    action; Auto runs the ones inside what the agent is already allowed and
    passes each one that reaches past it to a reviewer, which allows it,
    asks or refuses; Full access runs both, under the agent's own limits. */
export const ACCESS_MODES: readonly {
  mode: AccessMode;
  name: string;
  explains: string;
}[] = [
  {
    mode: "ask",
    name: "Ask",
    explains: "Asks before commands and file changes.",
  },
  {
    mode: "autoReview",
    name: "Auto",
    explains: "Runs routine actions; reviews the rest.",
  },
  {
    mode: "fullAccess",
    name: "Full access",
    explains: "Runs without asking, within agent limits.",
  },
];

export const NOT_SET = { name: "Not set", explains: "Runs without asking." };

export const FULL_ACCESS_WARNING = "Runs commands and edits without asking.";

export const accessModeName = (mode: AccessMode | null) =>
  ACCESS_MODES.find((known) => known.mode === mode)?.name ?? NOT_SET.name;

/** What was read for one chat: its own entry, else the folder's default it
    follows; for a chat that has not started, the folder's default alone. */
export type AccessRead = AccessModeState | { failed: string };

export type LocalAccess = Extract<AccessModeState, { kind: "local" }>;

export type AccessChip =
  | { kind: "disabled"; hint: string }
  /** the read did not answer: nothing is known about the mode */
  | { kind: "failed"; hint: string }
  | { kind: "mode"; mode: AccessMode | null; name: string };

export const NO_FOLDER_HINT = "Pick a folder to set access";
export const REMOTE_HINT = "Set on the computer that runs this node";

/** What the chip shows for one chat: nothing while the first read is out.
    The node answers whether this desktop hosts it; `local` stands in only
    while there is no folder to ask it about. */
export function accessChip(
  folder: string | null,
  read: AccessRead | null,
  local = true,
): AccessChip | null {
  if (!folder) return { kind: "disabled", hint: local ? NO_FOLDER_HINT : REMOTE_HINT };
  if (!read) return null;
  if ("failed" in read) return { kind: "failed", hint: read.failed };
  if (read.kind === "remoteUnavailable") return { kind: "disabled", hint: REMOTE_HINT };
  if (read.kind === "unsupportedRuntime")
    return { kind: "disabled", hint: "Update the runtime to set access" };
  return { kind: "mode", mode: read.mode, name: accessModeName(read.mode) };
}

/** Whether two reads are of one entry at one revision. A revision counts
    within the entry it belongs to: a folder default and the entry a chat
    starts for itself can both stand at 1, so a revision is compared only
    together with whose it is. */
export const sameEntry = (one: LocalAccess, other: LocalAccess) =>
  one.revision === other.revision &&
  one.inherited === other.inherited &&
  one.workspacePath === other.workspacePath &&
  (one.scope.kind === "session" ? one.scope.sessionId : null) ===
    (other.scope.kind === "session" ? other.scope.sessionId : null);

/** A mode is chosen per chat, as an attached editor does it: on a runtime
    that keeps one per chat, and once the chat's first message started it. */
export const canChooseAccess = (read: LocalAccess) =>
  read.support.sessionScoped && read.scope.kind === "session";

/** Why the mode shown is not this chat's own. A short reason sits beside
    the mode's name; a long one takes the place of its description, so the
    two never need more room than a name and one line. */
export function accessNote(
  read: LocalAccess,
): { beside: string } | { instead: string } | null {
  if (!read.support.sessionScoped)
    return { instead: "Update the runtime to choose permissions for this chat." };
  const followed = read.scope.kind === "default" ? read.mode !== null : read.inherited;
  return followed ? { beside: "from the folder default" } : null;
}

/** Why no mode can be picked yet: the node keeps one for a chat it knows,
    which its first message starts. That message runs under what is shown. */
export const awaitsFirstMessage = (read: LocalAccess) =>
  read.support.sessionScoped && read.scope.kind === "default";

export const AFTER_FIRST_MESSAGE =
  "You can choose a mode once you’ve sent the first message.";

export const rememberedLine = (count: number) =>
  `${count} remembered command${count === 1 ? "" : "s"}`;

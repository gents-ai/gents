import { isTerminalTurnState } from "./turnState.js";
import type { DesktopSessionSnapshot, SessionLiveDeltaView } from "./types.js";

const utf8 = new TextEncoder();

function liveTextHash(bytes: Uint8Array) {
  let hash = 0x811c9dc5;
  for (const byte of bytes) {
    hash ^= byte;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

export function sessionLiveDeltaRequest(
  session: DesktopSessionSnapshot,
  requestId: string,
) {
  const revision = session.projectionRevision;
  if (!revision || session.latestRequestId !== requestId) return null;
  const live = session.timelineItems.find(
    (item) => item.kind === "liveAssistant",
  );
  const content = live?.content ?? "";
  const reasoning = live?.reasoning ?? "";
  if (!session.liveCursor) {
    if (
      !session.turnState ||
      isTerminalTurnState(session.turnState) ||
      content !== "" ||
      reasoning !== ""
    ) {
      return null;
    }
  }
  // A session the client follows but has no live cursor for yet starts from
  // an empty base: the runtime answers with the live text and the cursor the
  // client adopts, so the first token costs no snapshot.
  const contentBytes = utf8.encode(content);
  const reasoningBytes = utf8.encode(reasoning);
  return {
    sessionId: session.sessionId,
    nodeDid: session.nodeDid,
    requestId,
    baseLiveCursor: session.liveCursor ?? "",
    baseContentByteLen: contentBytes.byteLength,
    baseContentHash: liveTextHash(contentBytes),
    baseReasoningByteLen: reasoningBytes.byteLength,
    baseReasoningHash: liveTextHash(reasoningBytes),
  };
}

function applyLiveTextPatch(
  current: string | null | undefined,
  patch: NonNullable<SessionLiveDeltaView["content"]>,
) {
  const base = current ?? "";
  const next =
    patch.mode === "unchanged"
      ? base
      : patch.mode === "append"
        ? `${base}${patch.value}`
        : patch.mode === "replace"
          ? patch.value
          : null;
  if (next == null) return undefined;
  const bytes = utf8.encode(next);
  if (
    bytes.byteLength !== patch.byteLen ||
    liveTextHash(bytes) !== patch.hash
  ) {
    return undefined;
  }
  return next || null;
}

export function acceptsLiveCursor(
  base: string | null | undefined,
  current: string | null | undefined,
  terminal: boolean,
): boolean {
  return !terminal && base != null && base === current;
}

export function applySessionLiveDelta(
  current: DesktopSessionSnapshot,
  delta: SessionLiveDeltaView,
): DesktopSessionSnapshot | null {
  const terminal =
    (!!delta.turnState && isTerminalTurnState(delta.turnState)) ||
    (!!current.turnState && isTerminalTurnState(current.turnState));
  const cursorAccepted =
    current.liveCursor == null
      ? !terminal &&
        (delta.outcome === "unchanged"
          ? delta.liveCursor == null
          : delta.liveCursor != null)
      : acceptsLiveCursor(current.liveCursor, delta.liveCursor, terminal);
  if (
    delta.outcome === "snapshotRequired" ||
    delta.requestId !== current.latestRequestId ||
    !current.projectionRevision ||
    delta.revision.provenanceVersion !==
      current.projectionRevision.provenanceVersion ||
    !cursorAccepted ||
    delta.revision.storeVersion < current.projectionRevision.storeVersion
  ) {
    return null;
  }
  if (delta.outcome === "unchanged") {
    return {
      ...current,
      turnState: delta.turnState,
      inferenceActivity: delta.inferenceActivity ?? null,
      inferenceRefusedModel: delta.inferenceRefusedModel ?? null,
      projectionRevision: delta.revision,
    };
  }
  if (delta.outcome !== "delta" || !delta.content || !delta.reasoning) {
    return null;
  }

  const liveIndex = current.timelineItems.findIndex(
    (item) => item.kind === "liveAssistant",
  );
  if (liveIndex < 0 && current.liveCursor != null) return null;
  const live =
    liveIndex < 0
      ? ({
          kind: "liveAssistant",
          itemKey: `live-assistant-${delta.requestId}`,
          content: null,
          reasoning: null,
        } as const)
      : current.timelineItems[liveIndex];
  if (live.kind !== "liveAssistant") return null;
  const content = applyLiveTextPatch(live.content, delta.content);
  const reasoning = applyLiveTextPatch(live.reasoning, delta.reasoning);
  if (content === undefined || reasoning === undefined) return null;

  const timelineItems = current.timelineItems.slice();
  const liveTailCleared = content === null && reasoning === null;
  if (liveTailCleared) {
    if (liveIndex >= 0) timelineItems.splice(liveIndex, 1);
  } else if (liveIndex < 0) {
    timelineItems.push({
      kind: "liveAssistant",
      itemKey: live.itemKey,
      content,
      reasoning,
    });
  } else {
    timelineItems[liveIndex] = {
      kind: "liveAssistant",
      itemKey: timelineItems[liveIndex].itemKey,
      content,
      reasoning,
    };
  }
  return {
    ...current,
    turnState: delta.turnState,
    inferenceActivity: delta.inferenceActivity ?? null,
      inferenceRefusedModel: delta.inferenceRefusedModel ?? null,
    liveCursor: delta.liveCursor ?? null,
    timelineItems,
    projectionRevision: delta.revision,
  };
}

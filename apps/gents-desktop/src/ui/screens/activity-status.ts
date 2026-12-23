import {
  lastActivity,
  readableReasoning,
  turnActivityStatus,
} from "@source-inc/gents-desktop-chat";
import type {
  DesktopSessionSnapshot,
  RenderedTimelineItem,
  RenderedToolCallView,
} from "@source-inc/gents-desktop-client";
import { liveRequestId } from "./stream-reveal";

export function acceptsEscape(
  handled: boolean,
  composing: boolean,
  modified: boolean,
  repeated: boolean,
) {
  return !(handled || composing || modified || repeated);
}

type Signal = "quiet" | "output" | "tool";

export function activityLine(
  turn: string | null | undefined,
  stopping: boolean,
  activity: string | null | undefined,
  signal: Signal,
) {
  if (turn !== "running" && turn !== "waitingForClaim") return "hidden";
  if (stopping) return "stopping";
  if (turn === "waitingForClaim") return "observed";
  if (activity === "waiting" && signal === "tool") return "tool_wait";
  if (activity && activity !== "working") return "observed";
  return signal === "tool" ? "calling" : signal === "output" ? "generating" : "working";
}

type Session = Partial<
  Pick<
    DesktopSessionSnapshot,
    "latestRequestId" | "latestRequestDocId" | "turnState" | "inferenceActivity"
  >
>;

function toolLabel(tools: RenderedToolCallView[], waiting: boolean) {
  if (tools.length > 1)
    return waiting
      ? `Waiting for ${tools.length} tools…`
      : `Running ${tools.length} tools…`;
  const tool = tools[0]!;
  if (waiting)
    return tool.presentation.kind === "command"
      ? "Waiting for command…"
      : "Waiting for tool…";
  if (tool.reconstruction.state !== "ready") return "Calling tool…";
  const view = tool.presentation;
  switch (view.kind) {
    case "command":
      return "Running command…";
    case "fileRead":
      return view.operation === "read" ? "Reading file…" : "Searching files…";
    case "fileEdit":
      return view.created ? "Writing file…" : "Editing file…";
    case "agent":
      return "Working with agent…";
    default:
      return "Calling tool…";
  }
}

export function activityStatus(
  items: readonly RenderedTimelineItem[],
  stopping: boolean,
  session: Session,
) {
  const {
    latestRequestId: request,
    latestRequestDocId: doc,
    turnState,
    inferenceActivity,
  } = session;
  const last = lastActivity(items);
  const tools =
    last?.kind === "toolGroup" && request
      ? last.tools.filter(
          (t) =>
            t.statusKind === "running" &&
            !t.cancelCause &&
            !t.denial &&
            t.awaitMode !== "background" &&
            !t.requestTurn?.settled &&
            (t.requestTurn?.requestId ?? t.requestId) === request &&
            (!doc || !t.requestTurn || t.requestTurn.requestDocId === doc),
        )
      : [];
  const live =
    last?.kind === "liveAssistant" &&
    request &&
    (liveRequestId(last.itemKey) ?? request) === request
      ? last
      : null;
  const output = live && (live.content?.trim() || readableReasoning(live.reasoning));
  const line = activityLine(
    turnState,
    stopping,
    inferenceActivity,
    tools.length ? "tool" : output ? "output" : "quiet",
  );
  switch (line) {
    case "hidden":
      return null;
    case "observed":
      return turnActivityStatus(turnState, inferenceActivity);
    case "stopping":
      return { label: "Stopping…", animated: true };
    case "generating":
      return {
        label: live?.content?.trim() ? "Generating response…" : "Generating…",
        animated: true,
      };
    case "tool_wait":
    case "calling":
      return { label: toolLabel(tools, line === "tool_wait"), animated: true };
    case "working":
      return { label: "Working…", animated: true };
  }
}

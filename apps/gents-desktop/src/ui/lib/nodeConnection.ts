import {
  projectRuntimeConnectionStatus,
  runtimeConnectionBlocksAdmission,
  type OperationalStatus,
} from "@source-inc/gents-desktop-client";
import type { NodeView } from "../../hooks/fleetStore";

export function connectionLine(name: string, status: OperationalStatus) {
  switch (status.reason) {
    case "connected":
      return `Connected to ${name}`;
    case "connecting":
      return `Connecting to ${name}`;
    /* the observer keeps retrying a lost connection by itself */
    case "disconnected":
      return `Reconnecting to ${name}`;
    case "refused":
      return `${name} doesn’t accept this app`;
    case "no_endpoint":
      return `${name} has no address`;
    default:
      return `${name} · ${status.shortLabel}`;
  }
}

export type ConnectionLink = "connected" | "connecting" | "refused" | "idle";

export function showsOperatorAccess(
  node: Pick<NodeView, "operatorAccess" | "runtimeConnection">,
): boolean {
  return node.operatorAccess && node.runtimeConnection !== "refused";
}

export function nodeConnectionState(
  node: Pick<NodeView, "runtimeConnection">,
  stopped: boolean,
): { status: OperationalStatus; label: string; detail: string; link: ConnectionLink } {
  const status = projectRuntimeConnectionStatus(node.runtimeConnection);
  if (stopped)
    return {
      status,
      label: "Stopped",
      detail: "The local node isn’t running.",
      link: "idle",
    };
  const link: ConnectionLink =
    status.reason === "connected"
      ? "connected"
      : status.reason === "connecting" || status.reason === "disconnected"
        ? "connecting"
        : status.reason === "refused"
          ? "refused"
          : "idle";
  return { status, label: status.shortLabel, detail: status.detail, link };
}

export type PageConnection = {
  kind: "loading" | "unavailable" | "stale";
  name: string;
  status: OperationalStatus;
  node: NodeView;
};

export function pageConnection(
  node: NodeView | null,
  hasData: boolean,
): PageConnection | null {
  if (!node || !runtimeConnectionBlocksAdmission(node.runtimeConnection)) return null;
  const status = projectRuntimeConnectionStatus(node.runtimeConnection);
  const name = node.node.displayName ?? node.label;
  if (status.reason === "connecting")
    return hasData ? null : { kind: "loading", name, status, node };
  return { kind: hasData ? "stale" : "unavailable", name, status, node };
}

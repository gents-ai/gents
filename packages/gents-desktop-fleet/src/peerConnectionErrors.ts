import { asBridgeErrorPayload } from "@source-inc/gents-desktop-client";

import {
  DEFAULT_CLI_BINARY_NAME,
  DEFAULT_RUNTIME_PRODUCT_NAME,
  type FleetCopy,
} from "./copy.js";

export type PeerConnectionAction =
  | "add-peer"
  | "create-invite"
  | "local-runtime"
  | "peer-status"
  | "remove-peer"
  | "rename-peer"
  | "repair-p2p";

export function formatPeerConnectionError(
  error: unknown,
  action: PeerConnectionAction,
  copy: Pick<FleetCopy, "runtimeProductName" | "cliBinaryName"> = {},
): string {
  const payload = asBridgeErrorPayload(error);
  const message = payload?.message ?? errorMessage(error);
  if (payload?.code !== "endpointUnreachable" || !payload.endpoint) {
    return message;
  }

  const endpoint = endpointLabel(payload.endpoint);
  if (action === "local-runtime") {
    const productName =
      copy.runtimeProductName?.trim() || DEFAULT_RUNTIME_PRODUCT_NAME;
    const cliBinaryName = copy.cliBinaryName?.trim() || DEFAULT_CLI_BINARY_NAME;
    return `Could not reach the local ${productName} runtime at ${endpoint}. Start \`${cliBinaryName} server\` and try again.`;
  }

  if (action === "peer-status") {
    return `Could not fetch runtime connection details from ${endpoint}. Check that the runtime is running and the address is reachable.`;
  }

  if (action === "create-invite") {
    return `Could not create an invitation at ${endpoint}. Check that the runtime is running and the address is reachable.`;
  }

  return message;
}

function errorMessage(error: unknown): string {
  if (error instanceof Error) {
    return error.message;
  }
  return String(error);
}

function endpointLabel(url: string): string {
  try {
    const parsed = new URL(url);
    return parsed.origin;
  } catch {
    return url;
  }
}

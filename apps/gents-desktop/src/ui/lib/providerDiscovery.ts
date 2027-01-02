import type { InferenceDiscoveryResult } from "@source-inc/gents-desktop-client";

export function inferenceDiscoveryKey(
  revision: number,
  nodeDid: string,
  provider: string,
  authMethod: string,
  endpoint: string,
) {
  return `${revision}:${nodeDid}:${provider}:${authMethod}:${endpoint.trim()}`;
}

export function currentInferenceDiscovery(
  currentKey: string,
  result: InferenceDiscoveryResult,
) {
  return result.requestKey === currentKey ? result : null;
}

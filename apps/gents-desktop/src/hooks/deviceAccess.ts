import type {
  ClientAccessRequestView,
  RuntimeAccessDecisionRequest,
} from "@source-inc/gents-desktop-client";

type Decision = RuntimeAccessDecisionRequest["decision"];

/** Owner: Lean `DeviceAccess` (`Proofs/Clients/ClientShell/DeviceAccess.lean`). */
export type DeviceAccess = {
  clientDid: string;
  requests: ClientAccessRequestView[];
};

export type DeviceStanding = {
  waiting: DeviceAccess[];
  admitted: DeviceAccess[];
  past: DeviceAccess[];
};

const approved = (row: ClientAccessRequestView) => row.state === "approved";
const pending = (row: ClientAccessRequestView) => row.state === "pending";

export function devicesOf(rows: readonly ClientAccessRequestView[]): DeviceStanding {
  const devices = new Map<string, DeviceAccess>();
  for (const row of rows) {
    const device = devices.get(row.clientDid);
    if (device) device.requests.push(row);
    else devices.set(row.clientDid, { clientDid: row.clientDid, requests: [row] });
  }
  const standing: DeviceStanding = { waiting: [], admitted: [], past: [] };
  for (const device of devices.values()) {
    if (device.requests.some(approved)) standing.admitted.push(device);
    else if (device.requests.some(pending)) standing.waiting.push(device);
    else standing.past.push(device);
  }
  return standing;
}

export function pastStateOf(device: DeviceAccess): string {
  if (device.requests.some((row) => row.state === "revoked")) return "revoked";
  return device.requests[device.requests.length - 1]?.state ?? "";
}

export type DeviceDecision = { requestId: string; decision: Decision };

export function approvalOf(device: DeviceAccess): DeviceDecision[] {
  const first = device.requests.find(pending);
  if (!first) return [];
  return [
    { requestId: first.requestId, decision: "approve" },
    ...device.requests
      .filter((row) => pending(row) && row.requestId !== first.requestId)
      .map((row) => ({ requestId: row.requestId, decision: "reject" as const })),
  ];
}

export function denialOf(device: DeviceAccess): DeviceDecision[] {
  return device.requests
    .filter(pending)
    .map((row) => ({ requestId: row.requestId, decision: "reject" as const }));
}

export function revocationOf(device: DeviceAccess): DeviceDecision[] {
  return [
    ...device.requests
      .filter(approved)
      .map((row) => ({ requestId: row.requestId, decision: "revoke" as const })),
    ...denialOf(device),
  ];
}

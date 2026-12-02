import { describe, expect, it } from "vitest";
import type { ClientAccessRequestView } from "@source-inc/gents-desktop-client";

import {
  approvalOf,
  denialOf,
  devicesOf,
  pastStateOf,
  revocationOf,
  type DeviceAccess,
  type DeviceDecision,
} from "../../src/hooks/deviceAccess";
import { loadLeanFamilyCases } from "./leanGenerator";

type Row = { request: number; device: number; state: string };
type Planned = { request: number; decision: string };

const rowsOf = (rows: Row[]): ClientAccessRequestView[] =>
  rows.map((row) => ({
    requestId: `r${row.request}`,
    nodeDid: "node",
    clientDid: `d${row.device}`,
    state: row.state,
  }));

const deviceOf = (device: DeviceAccess) => Number(device.clientDid.slice(1));
const plannedOf = (decisions: DeviceDecision[]): Planned[] =>
  decisions.map((d) => ({
    request: Number(d.requestId.slice(1)),
    decision: d.decision,
  }));

describe("generated device access", () => {
  it("sorts every request list into devices as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: Row[];
      expected: {
        waiting: number[];
        admitted: number[];
        past: { device: number; state: string }[];
      };
    }>("families::device_access_contracts_standings::cases()");
    expect(cases).toHaveLength(61);
    for (const { input, expected } of cases) {
      const { waiting, admitted, past } = devicesOf(rowsOf(input));
      expect(
        {
          waiting: waiting.map(deviceOf),
          admitted: admitted.map(deviceOf),
          past: past.map((device) => ({
            device: deviceOf(device),
            state: pastStateOf(device),
          })),
        },
        JSON.stringify(input),
      ).toEqual(expected);
    }
  }, 600_000);

  it("plans Approve, Deny and Revoke for a device as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { rows: Row[]; device: number };
      expected: { approval: Planned[]; denial: Planned[]; revocation: Planned[] };
    }>("families::device_access_contracts_decisions::cases()");
    expect(cases).toHaveLength(61);
    for (const { input, expected } of cases) {
      const device: DeviceAccess = {
        clientDid: `d${input.device}`,
        requests: rowsOf(input.rows).filter(
          (row) => row.clientDid === `d${input.device}`,
        ),
      };
      expect(
        {
          approval: plannedOf(approvalOf(device)),
          denial: plannedOf(denialOf(device)),
          revocation: plannedOf(revocationOf(device)),
        },
        JSON.stringify(input),
      ).toEqual(expected);
    }
  }, 600_000);
});

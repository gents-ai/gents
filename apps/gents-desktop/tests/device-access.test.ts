import { describe, expect, it } from "vitest";
import type { ClientAccessRequestView } from "@source-inc/gents-desktop-client";

import {
  approvalOf,
  denialOf,
  devicesOf,
  pastStateOf,
  revocationOf,
} from "../src/hooks/deviceAccess";

const row = (
  requestId: string,
  clientDid: string,
  state: string,
): ClientAccessRequestView => ({
  requestId,
  nodeDid: "did:key:node",
  clientDid,
  state,
});

const dids = (devices: { clientDid: string }[]) => devices.map((d) => d.clientDid);

describe("access requests as devices", () => {
  it("makes one device of every request one device sent", () => {
    const { admitted } = devicesOf([
      row("r1", "phone", "approved"),
      row("r2", "laptop", "approved"),
      row("r3", "phone", "approved"),
    ]);
    expect(dids(admitted)).toEqual(["phone", "laptop"]);
    expect(admitted[0].requests.map((r) => r.requestId)).toEqual(["r1", "r3"]);
  });

  it("admits a device while any one of its requests is approved", () => {
    const { waiting, admitted, past } = devicesOf([
      row("r1", "phone", "revoked"),
      row("r2", "phone", "approved"),
      row("r3", "phone", "pending"),
    ]);
    expect(dids(admitted)).toEqual(["phone"]);
    expect(waiting).toEqual([]);
    expect(past).toEqual([]);
  });

  it("has a device wait while none is approved and one is pending", () => {
    const { waiting } = devicesOf([
      row("r1", "phone", "rejected"),
      row("r2", "phone", "pending"),
    ]);
    expect(dids(waiting)).toEqual(["phone"]);
  });

  it("puts a device that holds nothing among the past, with what its access came to", () => {
    const denied = devicesOf([row("r1", "phone", "rejected")]).past;
    expect(dids(denied)).toEqual(["phone"]);
    expect(pastStateOf(denied[0])).toBe("rejected");
    /* revoked, though the request it still had waiting was denied after */
    const revoked = devicesOf([
      row("r1", "phone", "revoked"),
      row("r2", "phone", "rejected"),
    ]).past;
    expect(pastStateOf(revoked[0])).toBe("revoked");
  });
});

describe("decisions about a device", () => {
  const device = devicesOf([
    row("a1", "phone", "approved"),
    row("p1", "phone", "pending"),
    row("a2", "phone", "approved"),
    row("x1", "phone", "rejected"),
    row("p2", "phone", "pending"),
  ]).admitted[0];

  it("revokes every approval and denies every waiting request", () => {
    expect(revocationOf(device)).toEqual([
      { requestId: "a1", decision: "revoke" },
      { requestId: "a2", decision: "revoke" },
      { requestId: "p1", decision: "reject" },
      { requestId: "p2", decision: "reject" },
    ]);
  });

  it("approves one waiting request and denies the others it has waiting", () => {
    expect(approvalOf(device)).toEqual([
      { requestId: "p1", decision: "approve" },
      { requestId: "p2", decision: "reject" },
    ]);
  });

  it("denies every waiting request", () => {
    expect(denialOf(device)).toEqual([
      { requestId: "p1", decision: "reject" },
      { requestId: "p2", decision: "reject" },
    ]);
  });

  it("leaves no approval standing once the revocation lands", () => {
    const decided = new Map(revocationOf(device).map((d) => [d.requestId, d.decision]));
    const after = device.requests.map((r) =>
      row(
        r.requestId,
        r.clientDid,
        decided.get(r.requestId) === "revoke"
          ? "revoked"
          : decided.get(r.requestId) === "reject"
            ? "rejected"
            : r.state,
      ),
    );
    const { admitted, waiting, past } = devicesOf(after);
    expect(admitted).toEqual([]);
    expect(waiting).toEqual([]);
    expect(dids(past)).toEqual(["phone"]);
  });
});

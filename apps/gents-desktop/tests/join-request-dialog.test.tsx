import { cleanup, fireEvent, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { Toaster } from "@gents/ui/components/sonner";
import { toast } from "sonner";
import type { JoinRequestView } from "@source-inc/gents-desktop-client";
import { JoinRequestAlerts } from "../src/ui/app/JoinRequestAlerts";
import {
  JoinRequestDialog,
  resetJoinRequestReview,
} from "../src/ui/screens/sharing/JoinRequestDialog";
import { resetPreferences } from "../src/ui/preferences";
import { node, renderIn, testApp, withFlags } from "./app-fixture";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";

const OWN = deployment.nodeDid;

const request = (id: string, did: string): JoinRequestView => ({
  requestId: id,
  networkId: "network-1",
  candidateDid: did,
  candidatePeer: "peer-1",
  candidateName: null,
  ownerNodeDid: OWN,
  expiresAt: new Date(Date.now() + 4 * 60_000).toISOString(),
  profile: "client",
  issuedAt: new Date().toISOString(),
});

function show(listed: JoinRequestView[]) {
  withFlags({ sharing: true });
  const api = {
    listJoinRequests: vi.fn(async () => listed),
    decideJoinRequest: vi.fn(async (decision: { requestId: string }) => {
      listed = listed.filter((r) => r.requestId !== decision.requestId);
      return { requestId: decision.requestId, state: "denied", deliveryPending: false };
    }),
    listJoinMembers: vi.fn(async () => []),
    readJoinHistory: vi.fn(async () => ({
      history: [],
      observedCount: 0,
      limit: 50,
      omitsSuperseded: false,
      conflictsOmitted: false,
    })),
  };
  const app = testApp({
    api,
    snapshot: {
      bootstrap: { ...bootstrap, initNodeDid: OWN },
      client: { deployments: [node()] },
    },
  });
  renderIn(
    app,
    <>
      <Toaster />
      <JoinRequestAlerts route={{ name: "sessions" }} />
      <JoinRequestDialog />
    </>,
  );
  return api;
}

afterEach(() => {
  toast.dismiss();
  cleanup();
  resetJoinRequestReview();
  resetPreferences();
});

describe("JoinRequestDialog", () => {
  it("shows profile and issue time when reported", async () => {
    const pending = request("r1", "did:key:z6MkLaptopAAAA1111");
    show([pending]);
    fireEvent.click(await screen.findByRole("button", { name: "Review" }));
    const dialog = within(await screen.findByRole("dialog"));
    expect(dialog.getByText("Requested profile")).toBeTruthy();
    expect(dialog.getByText("client")).toBeTruthy();
    expect(dialog.getByText(/^Asked /).getAttribute("datetime")).toBe(pending.issuedAt);
    expect(dialog.getByText(/^Expires in /)).toBeTruthy();
    expect(
      dialog.getByRole("button", { name: `Copy ${pending.candidateDid}` }),
    ).toBeTruthy();
  });

  it("reviews a request that has no reported profile or issue time", async () => {
    show([
      { ...request("r1", "did:key:z6MkLaptopAAAA1111"), profile: null, issuedAt: null },
    ]);
    fireEvent.click(await screen.findByRole("button", { name: "Review" }));
    const dialog = within(await screen.findByRole("dialog"));
    expect(dialog.queryByText("Requested profile")).toBeNull();
    expect(dialog.queryByText(/^Asked /)).toBeNull();
    expect(dialog.getByText(/^Expires in /)).toBeTruthy();
    expect(dialog.getByRole("button", { name: "Approve" })).toBeTruthy();
  });
});

import { act, cleanup, fireEvent, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { Toaster } from "@gents/ui/components/sonner";
import { toast } from "sonner";
import type { JoinRequestView } from "@source-inc/gents-desktop-client";
import { JoinRequestAlerts } from "@/ui/app/JoinRequestAlerts";
import {
  JoinRequestDialog,
  resetJoinRequestReview,
} from "@/ui/screens/sharing/JoinRequestDialog";
import type { Route } from "@/ui/lib/router";
import { resetPreferences } from "@/ui/preferences";
import { node, renderIn, testApp, withFlags } from "./app-fixture";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";

const navigate = vi.hoisted(() => vi.fn());
vi.mock("@/ui/lib/router", async (actual) => ({
  ...(await actual<typeof import("@/ui/lib/router")>()),
  navigate,
}));

const OWN = deployment.nodeDid;

const request = (id: string, did: string): JoinRequestView => ({
  requestId: id,
  networkId: "network-1",
  candidateDid: did,
  candidatePeer: "peer-1",
  candidateName: null,
  ownerNodeDid: OWN,
  expiresAt: "2026-11-05T12:00:00Z",
  profile: "client",
  issuedAt: "2026-11-05T11:55:00Z",
});

function show(
  route: Route = { name: "sessions" },
  sharing = true,
  initial: JoinRequestView[] = [request("r1", "did:key:z6MkLaptopAAAA1111")],
) {
  withFlags({ sharing });
  let listed: JoinRequestView[] = initial;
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
      <JoinRequestAlerts route={route} />
      <JoinRequestDialog />
    </>,
  );
  return { api, set: (next: JoinRequestView[]) => (listed = next) };
}

afterEach(() => {
  toast.dismiss();
  cleanup();
  resetJoinRequestReview();
  resetPreferences();
  vi.useRealTimers();
});

describe("telling the person about requests to join", () => {
  it("tells once about a request, and Review opens it to decide where the person is", async () => {
    const { api } = show();
    const notice = await screen.findByRole("status", { name: /asks to join/ });
    expect(screen.getAllByRole("status", { name: /asks to join/ })).toHaveLength(1);
    expect(notice.textContent).toContain("A device asks to join");
    fireEvent.click(screen.getByRole("button", { name: "Review" }));
    const dialog = await screen.findByTestId("join-request-dialog");
    expect(dialog.textContent).toContain("A device asks to join Local Agent");
    const user = userEvent.setup();
    await user.click(within(dialog).getByRole("combobox", { name: "Access level" }));
    await user.click(await screen.findByRole("option", { name: /^Operator/ }));
    expect(dialog.textContent).toContain("This gives full access to Local Agent");
    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    await vi.waitFor(() =>
      expect(api.decideJoinRequest).toHaveBeenCalledWith(
        expect.objectContaining({ requestId: "r1" }),
      ),
    );
    await vi.waitFor(() =>
      expect(screen.queryByTestId("join-request-dialog")).toBeNull(),
    );
    expect(navigate).not.toHaveBeenCalled();
    expect(
      await screen.findByText("Approved: a device can use Local Agent for 30 days"),
    ).toBeTruthy();
  });

  it("counts requests in one notice once a few are waiting", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { set } = show();
    await screen.findByRole("status", { name: /asks to join/ });
    set([
      request("r1", "did:key:z6MkLaptopAAAA1111"),
      request("r2", "did:key:z6MkPhoneBBBB2222"),
      request("r3", "did:key:z6MkTabletCCC3333"),
    ]);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20_000);
    });
    expect(await screen.findByText("3 requests to join Local Agent")).toBeTruthy();
    await vi.waitFor(() =>
      expect(screen.queryByRole("status", { name: /asks to join/ })).toBeNull(),
    );
  });

  it("says when a request it's showing is no longer waiting", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { set } = show();
    await screen.findByRole("status", { name: /asks to join/ });
    fireEvent.click(screen.getByRole("button", { name: "Review" }));
    await screen.findByTestId("join-request-dialog");
    set([]);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20_000);
    });
    expect(await screen.findByText(/isn't waiting any more/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Approve" })).toBeNull();
    const dialog = screen.getByTestId("join-request-dialog");
    const close = within(dialog)
      .getAllByRole("button", { name: "Close" })
      .find((b) => b.textContent === "Close")!;
    fireEvent.click(close);
    await vi.waitFor(() =>
      expect(screen.queryByTestId("join-request-dialog")).toBeNull(),
    );
  });

  it("denies straight from the notice", async () => {
    const { api } = show();
    await screen.findByRole("status", { name: /asks to join/ });
    fireEvent.click(screen.getByRole("button", { name: "Deny" }));
    await vi.waitFor(() =>
      expect(api.decideJoinRequest).toHaveBeenCalledWith(
        expect.objectContaining({ requestId: "r1" }),
      ),
    );
    expect(await screen.findByText("Denied: that device won't get in")).toBeTruthy();
  });

  it("takes the notice away once the request is no longer waiting", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { set } = show();
    expect(await screen.findByRole("status", { name: /asks to join/ })).toBeTruthy();
    set([]);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20_000);
    });
    await vi.waitFor(() =>
      expect(screen.queryByRole("status", { name: /asks to join/ })).toBeNull(),
    );
  });

  it("says nothing while Sharing is open, or with the feature off", async () => {
    const { api } = show({ name: "agent", nodeDid: OWN, section: "sharing" });
    await vi.waitFor(() => expect(api.listJoinRequests).toHaveBeenCalled());
    await act(async () => {});
    expect(screen.queryByRole("status", { name: /asks to join/ })).toBeNull();
    cleanup();
    const off = show({ name: "sessions" }, false);
    await new Promise((r) => setTimeout(r, 50));
    expect(off.api.listJoinRequests).not.toHaveBeenCalled();
    expect(screen.queryByRole("status", { name: /asks to join/ })).toBeNull();
  });

  it("shows profile and issue time in the dialog when reported", async () => {
    const pending = request("r1", "did:key:z6MkLaptopAAAA1111");
    show({ name: "sessions" }, true, [pending]);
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
    show({ name: "sessions" }, true, [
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

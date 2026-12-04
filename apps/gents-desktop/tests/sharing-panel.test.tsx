import { act, cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  ClientAccessRequestView,
  RuntimeAccessDecisionRequest,
  DesktopApiAdapter,
} from "@source-inc/gents-desktop-client";

import { AgentScreen } from "../src/ui/screens/agent/AgentScreen";
import { DEVICE_ACCESS_REFRESH_MS } from "../src/ui/screens/agent/SharingPanel";
import { node, publish, renderIn, testApp } from "./app-fixture";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";

const NODE = deployment.nodeDid;
const PHONE = "did:key:z6MksNbQGcQVSxpkw9ycE6seZMH3oQCwmkNij";
const LAPTOP = "did:key:z6MkrrzpCandidateLaptopXYZ123";
const THIS_APP = "did:key:z6MkThisDesktopAppQRS456";

const request = (requestId: string, clientDid: string, state: string) => ({
  requestId,
  nodeDid: NODE,
  clientDid,
  state,
});

const NEXT_STATE: Record<string, string> = {
  approve: "approved",
  reject: "rejected",
  revoke: "revoked",
};

/* the node's access requests, decided as the node would */
function show(
  rows: ClientAccessRequestView[],
  {
    operatorAccess = true,
    refuse = false,
    sharedHome = {},
  }: {
    operatorAccess?: boolean;
    refuse?: boolean;
    sharedHome?: Pick<
      DesktopApiAdapter,
      "readSharedHome" | "recoverSharedHome" | "removeSharedHomeDevice"
    >;
  } = {},
) {
  let held = rows;
  const api = {
    ...sharedHome,
    listRuntimeAccess: vi.fn(async () => held),
    decideRuntimeAccess: vi.fn(async (decision: RuntimeAccessDecisionRequest) => {
      if (refuse)
        throw new Error("the selected runtime refused this client access operation");
      held = held.map((row) =>
        row.requestId === decision.requestId
          ? { ...row, state: NEXT_STATE[decision.decision] }
          : row,
      );
      return held.find((row) => row.requestId === decision.requestId)!;
    }),
  };
  const app = testApp({
    api,
    snapshot: {
      bootstrap,
      client: { clientDid: THIS_APP, deployments: [node({ operatorAccess })] },
    },
  });
  renderIn(app, <AgentScreen nodeDid={NODE} section="sharing" />);
  return { ...api, app };
}

const list = (name: string) => screen.findByRole("list", { name });

afterEach(cleanup);

describe("the Sharing page", () => {
  it("is on without a flag, and lists devices", async () => {
    show([]);
    const header = (await screen.findByRole("heading", { name: "Sharing" }))
      .parentElement!;
    expect(header.textContent).toContain("and how they got in.");
    expect(await screen.findByText(/No device has access to .* yet\./)).toBeTruthy();
  });

  it("requires explicit consent before recovering a shared backup", async () => {
    let active = false;
    const recoverSharedHome = vi.fn(async () => {
      active = true;
    });
    show([], {
      sharedHome: {
        readSharedHome: async () => ({ active, otherDeviceDids: [PHONE] }),
        recoverSharedHome,
      },
    });
    const open = await screen.findByRole("button", { name: "Recover on this device" });
    await userEvent.click(open);
    const dialog = screen.getByRole("alertdialog", { name: "Recover this home?" });
    expect(
      within(dialog).getByText(/Changes this backup never received may be lost/),
    ).toBeTruthy();
    await userEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(recoverSharedHome).not.toHaveBeenCalled();

    await userEvent.click(open);
    await userEvent.click(screen.getByRole("button", { name: "Recover home" }));
    expect(recoverSharedHome).toHaveBeenCalledExactlyOnceWith(NODE, true);
    expect(await screen.findByText("This device is active.")).toBeTruthy();
  });

  it("removes the selected shared-home device after confirmation", async () => {
    let otherDeviceDids = [PHONE, LAPTOP];
    const removeSharedHomeDevice = vi.fn(
      async (_nodeDid: string, deviceDid: string) => {
        otherDeviceDids = otherDeviceDids.filter((did) => did !== deviceDid);
      },
    );
    show([], {
      sharedHome: {
        readSharedHome: async () => ({ active: true, otherDeviceDids }),
        removeSharedHomeDevice,
      },
    });
    const group = await screen.findByRole("group", { name: "Shared home devices" });
    const selected = within(group).getByTitle(PHONE).closest("li")!;
    await userEvent.click(
      within(selected).getByRole("button", { name: /^Remove device/ }),
    );
    expect(removeSharedHomeDevice).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Remove device" }));
    expect(removeSharedHomeDevice).toHaveBeenCalledExactlyOnceWith(NODE, PHONE);
    await waitFor(() => expect(within(group).queryByTitle(PHONE)).toBeNull());
    expect(within(group).getByTitle(LAPTOP)).toBeTruthy();
  });

  it("lists a device that asked three times once, and says so", async () => {
    show([
      request("r1", PHONE, "approved"),
      request("r2", PHONE, "approved"),
      request("r3", PHONE, "approved"),
      request("r4", LAPTOP, "approved"),
    ]);
    const admitted = await list("Devices with access");
    const rows = within(admitted).getAllByRole("listitem");
    expect(rows).toHaveLength(2);
    expect(rows[0].textContent).toContain("asked 3 times");
    expect(within(rows[0]).getByTitle(PHONE).textContent).toBe("did:key:z6MksN…wmkNij");
  });

  it("revokes every approval a device holds, after asking, and the device holds none", async () => {
    const api = show([
      request("r1", PHONE, "approved"),
      request("r2", PHONE, "approved"),
      request("r3", PHONE, "pending"),
    ]);
    const row = within(await list("Devices with access")).getByRole("listitem");
    await userEvent.click(within(row).getByRole("button", { name: "Revoke" }));
    expect(row.textContent).toContain("It was approved 2 times; all of them end.");
    expect(api.decideRuntimeAccess).not.toHaveBeenCalled();

    await userEvent.click(within(row).getByRole("button", { name: "Revoke access" }));
    await waitFor(() =>
      expect(
        api.decideRuntimeAccess.mock.calls.map(([d]) => [d.requestId, d.decision]),
      ).toEqual([
        ["r1", "revoke"],
        ["r2", "revoke"],
        ["r3", "reject"],
      ]),
    );
    const past = await list("Devices denied or revoked");
    expect(within(past).getByRole("listitem").textContent).toContain("revoked");
    expect(await screen.findByText(/No device has access to .* yet\./)).toBeTruthy();
  });

  it("keeps access when told to", async () => {
    const api = show([request("r1", PHONE, "approved")]);
    const row = within(await list("Devices with access")).getByRole("listitem");
    await userEvent.click(within(row).getByRole("button", { name: "Revoke" }));
    expect(row.textContent).toContain("Revoke this device's access?");
    await userEvent.click(within(row).getByRole("button", { name: "Keep" }));
    expect(within(row).queryByRole("button", { name: "Revoke access" })).toBeNull();
    expect(api.decideRuntimeAccess).not.toHaveBeenCalled();
  });

  it("approves a waiting device once, denies its other waiting requests, and lists it with access", async () => {
    const api = show([
      request("r1", LAPTOP, "pending"),
      request("r2", LAPTOP, "pending"),
    ]);
    const row = within(await list("Devices waiting")).getByRole("listitem");
    expect(row.textContent).toContain("asked 2 times");
    await userEvent.click(within(row).getByRole("button", { name: "Approve" }));
    await waitFor(() =>
      expect(
        api.decideRuntimeAccess.mock.calls.map(([d]) => [d.requestId, d.decision]),
      ).toEqual([
        ["r1", "approve"],
        ["r2", "reject"],
      ]),
    );
    expect(within(await list("Devices with access")).getByTitle(LAPTOP)).toBeTruthy();
  });

  it("denies every request a waiting device made", async () => {
    const api = show([
      request("r1", LAPTOP, "pending"),
      request("r2", LAPTOP, "pending"),
    ]);
    const row = within(await list("Devices waiting")).getByRole("listitem");
    await userEvent.click(within(row).getByRole("button", { name: "Deny" }));
    await waitFor(() =>
      expect(api.decideRuntimeAccess.mock.calls.map(([d]) => d.decision)).toEqual([
        "reject",
        "reject",
      ]),
    );
    expect(
      within(await list("Devices denied or revoked")).getByTitle(LAPTOP),
    ).toBeTruthy();
  });

  it("names this app and doesn't offer to revoke it", async () => {
    show([request("r1", THIS_APP, "approved")]);
    const row = within(await list("Devices with access")).getByRole("listitem");
    expect(row.textContent).toContain("This app");
    expect(within(row).queryByRole("button", { name: "Revoke" })).toBeNull();
  });

  it("shows a refused decision in the device's row", async () => {
    show([request("r1", PHONE, "approved")], { refuse: true });
    const row = within(await list("Devices with access")).getByRole("listitem");
    await userEvent.click(within(row).getByRole("button", { name: "Revoke" }));
    await userEvent.click(within(row).getByRole("button", { name: "Revoke access" }));
    expect((await within(row).findByRole("alert")).textContent).toContain("refused");
  });

  it("reads the node again while open, so a new request shows by itself", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const api = show([request("r1", PHONE, "approved")]);
      await list("Devices with access");
      api.listRuntimeAccess.mockResolvedValue([
        request("r1", PHONE, "approved"),
        request("r2", LAPTOP, "pending"),
      ]);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(DEVICE_ACCESS_REFRESH_MS);
      });
      expect(within(await list("Devices waiting")).getByTitle(LAPTOP)).toBeTruthy();
    } finally {
      vi.useRealTimers();
    }
  });

  it("says who can see it where this app doesn't administer the node", async () => {
    const api = show([request("r1", PHONE, "approved")], { operatorAccess: false });
    expect(await screen.findByText(/Only an app that administers/)).toBeTruthy();
    expect(api.listRuntimeAccess).not.toHaveBeenCalled();
  });

  it("clears the device list when the runtime refuses this app", async () => {
    const { app } = show([request("r1", PHONE, "approved")]);
    expect(within(await list("Devices with access")).getByTitle(PHONE)).toBeVisible();

    act(() =>
      publish(app, [node({ runtimeConnection: "refused", operatorAccess: true })]),
    );

    expect(await screen.findByText(/Only an app that administers/)).toBeVisible();
    expect(screen.queryByRole("list", { name: "Devices with access" })).toBeNull();
  });
});

describe("the Node page", () => {
  it("leads to Sharing for device access", async () => {
    const app = testApp({
      api: {
        listRuntimeAccess: vi.fn(async () => []),
        fetchOperationsSnapshot: vi.fn(async () => null),
      },
      snapshot: { bootstrap, client: { clientDid: THIS_APP, deployments: [node()] } },
    });
    renderIn(app, <AgentScreen nodeDid={NODE} section="agent" />);
    const link = await screen.findByRole("link", { name: "Open Sharing" });
    expect(link.getAttribute("href")).toContain("sharing");
  });
});

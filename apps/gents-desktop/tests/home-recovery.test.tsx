import { cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

import { AgentScreen } from "../src/ui/screens/agent/AgentScreen";
import { node, renderIn, testApp } from "./app-fixture";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";

const NODE = deployment.nodeDid;
const THIS_APP = "did:key:z6MkThisDesktopAppQRS456";

function show({
  refuse,
  available = true,
}: { refuse?: string; available?: boolean } = {}) {
  const api = {
    listRuntimeAccess: vi.fn(async () => []),
    decideRuntimeAccess: vi.fn(),
    homeRecoveryAvailable: vi.fn<(nodeDid: string) => Promise<boolean>>(
      async () => available,
    ),
    recoverHome: vi.fn<(nodeDid: string) => Promise<void>>(async () => {
      if (refuse) throw new Error(refuse);
    }),
  };
  const app = testApp({
    api,
    snapshot: {
      bootstrap,
      client: {
        clientDid: THIS_APP,
        deployments: [node({ operatorAccess: true, local: true })],
      },
    },
  });
  renderIn(app, <AgentScreen nodeDid={NODE} section="sharing" />);
  return api;
}

afterEach(cleanup);

describe("recovering the home on this device", () => {
  it("is offered only where this device keeps the home as a backup", async () => {
    const api = show({ available: false });
    await screen.findByTestId("sharing-panel");
    await waitFor(() => expect(api.homeRecoveryAvailable).toHaveBeenCalledWith(NODE));
    expect(screen.queryByTestId("home-recovery")).toBeNull();
  });

  it("asks first, then has the account key take the home over here", async () => {
    const api = show();
    const section = await screen.findByTestId("home-recovery");
    await userEvent.click(
      within(section).getByRole("button", { name: "Recover here…" }),
    );
    expect(section.textContent).toContain(
      "Only do this when the other device is gone for good.",
    );
    expect(api.recoverHome).not.toHaveBeenCalled();

    await userEvent.click(
      within(section).getByRole("button", { name: /on this device$/ }),
    );
    expect(api.recoverHome).toHaveBeenCalledWith(NODE);
    expect((await within(section).findByRole("status")).textContent).toMatch(
      /^This device now runs .+\.$/,
    );
  });

  it("does nothing when told to cancel", async () => {
    const api = show();
    const section = await screen.findByTestId("home-recovery");
    await userEvent.click(
      within(section).getByRole("button", { name: "Recover here…" }),
    );
    await userEvent.click(within(section).getByRole("button", { name: "Cancel" }));
    expect(within(section).getByRole("button", { name: "Recover here…" })).toBeTruthy();
    expect(api.recoverHome).not.toHaveBeenCalled();
  });

  it("says why a refused recovery failed and lets it be tried again", async () => {
    const api = show({ refuse: "This device already runs the home." });
    const section = await screen.findByTestId("home-recovery");
    await userEvent.click(
      within(section).getByRole("button", { name: "Recover here…" }),
    );
    await userEvent.click(
      within(section).getByRole("button", { name: /on this device$/ }),
    );
    expect((await within(section).findByRole("alert")).textContent).toContain(
      "This device already runs the home.",
    );
    expect(
      within(section).getByRole("button", { name: /on this device$/ }),
    ).toBeTruthy();
    expect(api.recoverHome).toHaveBeenCalledTimes(1);
  });

  it("speaks of devices and the home, never of how the switch is certified", async () => {
    show();
    const section = await screen.findByTestId("home-recovery");
    await userEvent.click(
      within(section).getByRole("button", { name: "Recover here…" }),
    );
    expect(section.textContent).not.toMatch(
      /\b(term|validator|vera|consensus|genesis)\b/i,
    );
  });
});

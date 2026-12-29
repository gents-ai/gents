import {
  act,
  cleanup,
  screen,
  waitForElementToBeRemoved,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { unavailableSharing } from "@/hooks/sharing";
import { SharedWith } from "@/ui/screens/SharedWith";
import { node, renderIn, testApp } from "./app-fixture";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";

const OWN = deployment.nodeDid;
const access = (clientDid: string, state = "approved") => ({
  requestId: `request-${clientDid}`,
  clientDid,
  state,
});

function show(rows: unknown[], overrides: Record<string, unknown> = {}) {
  const listRuntimeAccess = vi.fn(async () => rows);
  const shown = node({ operatorAccess: true, ...overrides });
  let changed = () => {};
  const stop = vi.fn();
  const app = testApp({
    api: { listRuntimeAccess },
    sharing: {
      ...unavailableSharing,
      subscribe: (_nodeDid: string, onChange: () => void) => {
        changed = onChange;
        return stop;
      },
    },
    snapshot: { bootstrap, client: { clientDid: "this-app", deployments: [shown] } },
  } as never);
  const view = renderIn(app, <SharedWith node={shown as never} />);
  /* what the node answers from now on, and the adapter saying so */
  const change = (read: () => Promise<unknown[]>) => {
    listRuntimeAccess.mockImplementation(read);
    act(() => changed());
  };
  return { listRuntimeAccess, change, stop, view };
}

afterEach(cleanup);

describe("how many devices a node is shared with", () => {
  it("counts the devices let in, once each, without this app", async () => {
    show([
      access("this-app"),
      access("phone"),
      access("phone"),
      access("laptop"),
      access("waiting", "pending"),
      access("gone", "revoked"),
    ]);
    const link = await screen.findByRole("link", { name: "Shared with 2 devices" });
    expect(link.getAttribute("href")).toContain(encodeURIComponent(OWN));
    expect(link.getAttribute("href")).toContain("sharing");
  });

  it("follows a change, and says nothing once only this app is left", async () => {
    const { change } = show([access("this-app"), access("phone"), access("laptop")]);
    await screen.findByRole("link", { name: "Shared with 2 devices" });
    change(async () => [access("this-app"), access("phone")]);
    const link = await screen.findByRole("link", { name: "Shared with 1 device" });
    change(async () => [access("this-app"), access("phone", "revoked")]);
    await waitForElementToBeRemoved(link);
    expect(screen.queryByRole("link", { name: /Shared with/ })).toBeNull();
  });

  it("keeps the last count when a later read fails, and stops with the page", async () => {
    const { change, stop, view } = show([access("phone")]);
    const link = await screen.findByRole("link", { name: "Shared with 1 device" });
    const failed = Promise.reject(new Error("unreachable"));
    change(() => failed);
    await act(() => failed.catch(() => {}));
    expect(link).toBeVisible();
    change(async () => [access("phone"), access("laptop")]);
    await screen.findByRole("link", { name: "Shared with 2 devices" });
    view.unmount();
    expect(stop).toHaveBeenCalledOnce();
  });

  it("doesn't ask a node this app can't administer", () => {
    const { listRuntimeAccess } = show([access("phone")], { operatorAccess: false });
    expect(listRuntimeAccess).not.toHaveBeenCalled();
  });
});

import { cleanup, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { SharedWith } from "../src/ui/screens/SharedWith";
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
  const app = testApp({
    api: { listRuntimeAccess },
    snapshot: { bootstrap, client: { clientDid: "this-app", deployments: [shown] } },
  } as never);
  renderIn(app, <SharedWith node={shown as never} />);
  return listRuntimeAccess;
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

  it("says nothing when only this app is let in", async () => {
    const read = show([access("this-app")]);
    await waitFor(() => expect(read).toHaveBeenCalled());
    await Promise.resolve();
    expect(screen.queryByRole("link")).toBeNull();
  });

  it("doesn't ask a node this app can't administer", () => {
    expect(show([access("phone")], { operatorAccess: false })).not.toHaveBeenCalled();
  });
});

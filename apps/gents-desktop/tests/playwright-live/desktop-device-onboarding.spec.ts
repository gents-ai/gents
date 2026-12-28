import type { BrowserContext } from "@playwright/test";
import { LiveBridgeRunner } from "../live-bridge-runner";
import { startTwoIndependentNodes } from "../live-bridge-runner/two-node";
import {
  expect,
  gotoLiveHarness,
  openConfig,
  openConfigSection,
  openNodes,
  test,
} from "../playwright/desktopTest";

test("a second device resumes a pending request and needs fresh approval after revocation", async ({
  browser,
}, testInfo) => {
  const nodes = await startTwoIndependentNodes(() => LiveBridgeRunner.start());
  const contexts: BrowserContext[] = [];
  try {
    const open = async (runner: LiveBridgeRunner) => {
      const context = await browser.newContext({
        baseURL: testInfo.project.use.baseURL,
      });
      contexts.push(context);
      const page = await context.newPage();
      await gotoLiveHarness(page, runner.baseUrl);
      return page;
    };
    const owner = await open(nodes.first);
    const device = await open(nodes.second);
    const ownerNode = nodes.first.nodeDid;
    const [ownerSnapshot, deviceSnapshot] = await Promise.all([
      nodes.first.fetchSnapshot(),
      nodes.second.fetchSnapshot(),
    ]);
    const deviceDid = deviceSnapshot.client?.clientDid;
    const ownerDeployment = ownerSnapshot.client?.deployments.find(
      (node) => node.nodeDid === ownerNode,
    );
    const address = ownerDeployment?.graphql;
    if (!address || !deviceDid)
      throw new Error("Missing device onboarding fixture identity or address");
    expect(deviceDid).not.toBe(ownerSnapshot.client?.clientDid);

    await openConfig(owner);
    await openConfigSection(owner, /^Sharing$/);
    const sharing = owner.getByTestId("sharing-panel");
    const access = async () => {
      const rows = await nodes.first.adapter.listRuntimeAccess!(ownerNode);
      return rows.filter((request) => request.clientDid === deviceDid);
    };
    expect(await access()).toEqual([]);

    await openNodes(device);
    const requestAccess = async () => {
      await device.getByRole("button", { name: "Add node" }).click();
      const dialog = device.getByRole("dialog", { name: "Add node" });
      await dialog.getByRole("textbox", { name: "Node server address" }).fill(address);
      await dialog.getByRole("button", { name: "Request access" }).click();
    };
    await requestAccess();
    const pending = device.getByTestId("pending-node");
    await expect(pending).toContainText(/Waiting for .* to accept/);
    const [request] = await access();
    expect(request).toMatchObject({
      nodeDid: ownerNode,
      clientDid: deviceDid,
      state: "pending",
    });

    await device.reload();
    await openNodes(device);
    await expect(pending).toContainText(request.requestId);
    expect(await access()).toEqual([request]);
    const deployment = async () =>
      (await nodes.second.fetchSnapshot()).client?.deployments.find(
        (node) => node.nodeDid === ownerNode,
      );
    await expect
      .poll(async () => (await deployment())?.runtimeConnection)
      .toBe("refused");

    await expect(
      nodes.second.adapter.decideRuntimeAccess!({
        nodeDid: ownerNode,
        requestId: request.requestId,
        decision: "approve",
      }),
    ).rejects.toThrow("the selected runtime refused this client access operation");
    expect(await access()).toEqual([request]);

    await sharing.getByRole("button", { name: "Refresh" }).click();
    await sharing
      .getByRole("listitem", { name: `Request from ${deviceDid}` })
      .getByRole("button", { name: "Approve" })
      .click();
    const admitted = sharing.getByRole("listitem", {
      name: `${deviceDid}: has access`,
    });
    await expect(admitted).toBeVisible();
    expect(await access()).toEqual([{ ...request, state: "approved" }]);
    await expect.poll(deployment).toMatchObject({
      runtimeConnection: "connected",
    });
    await expect(pending).toHaveCount(0);
    await admitted.getByRole("button", { name: "Revoke", exact: true }).click();
    await admitted.getByRole("button", { name: "Revoke access" }).click();
    await expect(
      sharing.getByRole("listitem", { name: `${deviceDid}: revoked` }),
    ).toBeVisible();
    expect(await access()).toEqual([{ ...request, state: "revoked" }]);
    await expect(pending).toContainText("Access revoked");
    await expect
      .poll(async () => (await deployment())?.runtimeConnection)
      .toBe("refused");

    await requestAccess();
    await expect(pending).toContainText(/Waiting for .* to accept/);
    const requests = await access();
    expect(requests).toHaveLength(2);
    expect(requests).toContainEqual({ ...request, state: "revoked" });
    const fresh = requests.find((row) => row.requestId !== request.requestId);
    expect(fresh).toMatchObject({
      nodeDid: ownerNode,
      clientDid: deviceDid,
      state: "pending",
    });
    const replay = await nodes.first.adapter.decideRuntimeAccess!({
      nodeDid: ownerNode,
      requestId: request.requestId,
      decision: "approve",
    });
    expect(replay).toEqual({ ...request, state: "revoked" });
    expect(await access()).toEqual(expect.arrayContaining(requests));
    await device.reload();
    await openNodes(device);
    await expect(pending).toContainText(fresh!.requestId);
    await expect
      .poll(async () => (await deployment())?.runtimeConnection)
      .toBe("refused");
  } finally {
    try {
      await Promise.all(contexts.map((context) => context.close()));
    } finally {
      await nodes.dispose();
    }
  }
});

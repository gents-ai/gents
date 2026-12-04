import { act, cleanup, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { SharedHomeJoinRequest } from "@source-inc/gents-desktop-client";
import { afterEach, expect, it, vi } from "vitest";

import { OnboardingWizard } from "../src/ui/screens/setup/OnboardingWizard";
import { SharedHomeSetup } from "../src/ui/screens/setup/SharedHomeSetup";
import { renderIn, testApp } from "./app-fixture";

const candidate = "did:key:z6MkJoiningDevice";
const account = "did:key:z6MkHomeAccount";

afterEach(cleanup);

it("shows the signed device while waiting and starts the backup without pairing again", async () => {
  let complete: (nodeDid: string) => void = () => undefined;
  const joined = new Promise<string>((resolve) => {
    complete = resolve;
  });
  const joinSharedHome = vi.fn(
    async (_request: SharedHomeJoinRequest, onRequest: (nodeDid: string) => void) => {
      onRequest(candidate);
      return joined;
    },
  );
  const startBackup = vi
    .fn<(name: string, nodeDid: string) => Promise<true | void>>()
    .mockRejectedValueOnce(new Error("The service could not start."))
    .mockResolvedValueOnce(true);
  const app = testApp({ api: { joinSharedHome } });
  const user = userEvent.setup();

  renderIn(app, <SharedHomeSetup onBack={() => undefined} startBackup={startBackup} />);
  await user.clear(screen.getByLabelText("Device name"));
  await user.type(screen.getByLabelText("Device name"), "Backup");
  await user.type(screen.getByLabelText("Account DID"), account);
  await user.type(screen.getByLabelText("Invitation"), "signed-invitation");
  await user.click(screen.getByRole("button", { name: "Request to join" }));

  expect(
    await screen.findByText(/On the active device, approve the request/),
  ).toHaveTextContent(candidate);
  expect(joinSharedHome).toHaveBeenCalledExactlyOnceWith(
    { nodeName: "Backup", accountDid: account, invitation: "signed-invitation" },
    expect.any(Function),
  );
  expect(startBackup).not.toHaveBeenCalled();

  await act(async () => complete(candidate));
  const start = await screen.findByRole("button", { name: "Start backup" });
  await user.click(start);
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "The service could not start.",
  );
  await user.click(start);
  expect(startBackup.mock.calls).toEqual([
    ["Backup", candidate],
    ["Backup", candidate],
  ]);
  expect(joinSharedHome).toHaveBeenCalledTimes(1);
  expect(await screen.findByText("Vera backup running")).toBeVisible();
  expect(screen.getByText(/Set up a local agent separately/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Start backup" })).toBeNull();
});

it("enables the verified backup at login before reporting it ready", async () => {
  const joinSharedHome = vi.fn(async () => candidate);
  const app = testApp({
    api: { joinSharedHome, sharedHomeJoinSupported: async () => true },
  });
  const status = {
    state: "running" as const,
    autoStart: false,
    nodeDid: candidate,
    nodeName: "Backup",
    graphql: null,
    effectiveToolCeiling: null,
    effectiveToolRoot: null,
    suggestedToolRoot: null,
    pairingReady: false,
    runtimeBooting: false,
    agentConfigurationRequired: true,
    approvalRequired: false,
    error: null,
    errorCode: null,
  };
  const start = vi
    .spyOn(app.actions, "startLocalServer")
    .mockResolvedValueOnce({ ...status, nodeDid: "did:key:DifferentDevice" })
    .mockResolvedValue(status);
  const commit = vi
    .spyOn(app.actions, "commitLocalServerAutoStart")
    .mockResolvedValueOnce(status)
    .mockResolvedValue({ ...status, autoStart: true });
  const init = vi.spyOn(app.actions, "initLocalRuntime");
  const onDone = vi.fn();
  const user = userEvent.setup();
  renderIn(app, <OnboardingWizard onDone={onDone} />);

  await user.click(await screen.findByRole("button", { name: "Join a shared home" }));
  await user.clear(screen.getByLabelText("Device name"));
  await user.type(screen.getByLabelText("Device name"), "Backup");
  await user.type(screen.getByLabelText("Account DID"), account);
  await user.type(screen.getByLabelText("Invitation"), "signed-invitation");
  await user.click(screen.getByRole("button", { name: "Request to join" }));

  const startBackup = await screen.findByRole("button", { name: "Start backup" });
  await user.click(startBackup);
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "The local service started a different device.",
  );
  expect(commit).not.toHaveBeenCalled();

  await user.click(startBackup);
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "Start at login could not be enabled.",
  );
  expect(screen.queryByText("Vera backup running")).not.toBeInTheDocument();

  await user.click(startBackup);
  expect(await screen.findByText("Vera backup running")).toBeVisible();
  expect(start).toHaveBeenLastCalledWith("Backup", {
    toolCeiling: "meta-only",
    toolRoot: null,
  });
  expect(commit.mock.calls).toEqual([["Backup"], ["Backup"]]);
  expect(joinSharedHome).toHaveBeenCalledTimes(1);
  expect(init).not.toHaveBeenCalled();
  expect(onDone).not.toHaveBeenCalled();
});

import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ManagedServerResetResult } from "@source-inc/gents-desktop-client";

import { renderIn, testApp } from "./app-fixture";
import { IncompatibleHomeScreen } from "../src/components/IncompatibleHomeScreen";
import { useStartup } from "../src/ui/hooks/useClient";
import { DeveloperPanel } from "../src/ui/screens/settings/DeveloperPanel";
import { StartFreshRow } from "../src/ui/screens/settings/StartFreshRow";

vi.mock("../src/lib/nativeShell", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/lib/nativeShell")>()),
  inNativeShell: () => true,
}));
vi.mock("../src/lib/shellPlatform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/lib/shellPlatform")>()),
  supportsLocalManagedServer: () => false,
  isMacTauriShell: () => false,
  isMobileTauriShell: () => true,
}));

const APP_DATA = "/data/user/0/com.source-inc.gents/files/desktop";

function clientPreview(
  overrides: Partial<ManagedServerResetResult> = {},
): ManagedServerResetResult {
  return {
    managedHome: null,
    desktopHome: APP_DATA,
    stores: [],
    confirmation: `RESET ${APP_DATA} AND ARCHIVE LOCAL HISTORY [abc]`,
    deleteConfirmation: `DELETE ${APP_DATA} PERMANENTLY [def]`,
    consequence:
      "This app's identity, its connections to nodes and its local history are moved into a timestamped backup.",
    completed: false,
    disposition: null,
    backupPath: null,
    plannedPaths: [`${APP_DATA}/node`, `${APP_DATA}/runtimes.json`],
    deletePaths: [`${APP_DATA}/node`, `${APP_DATA}/runtimes.json`],
    retiredPaths: [],
    browserPaths: ["webview:main"],
    clearedBrowserPaths: [],
    retainedPaths: [],
    reason: "clientReset",
    retiredPairings: 0,
    ...overrides,
  };
}

function Settings() {
  const startup = useStartup();
  return startup.incompatibleHome.report ? (
    <IncompatibleHomeScreen home={startup.incompatibleHome} error={startup.error} />
  ) : (
    <>
      <StartFreshRow />
      <DeveloperPanel />
    </>
  );
}

function resetApis() {
  const resetClient = vi.fn(
    async (confirmation?: string, disposition?: "archive" | "delete") =>
      confirmation
        ? clientPreview({
            completed: true,
            disposition: disposition ?? "archive",
            retiredPaths: clientPreview().deletePaths,
            clearedBrowserPaths: ["webview:main"],
          })
        : clientPreview(),
  );
  const resetManagedServer = vi.fn();
  const quitDesktop = vi.fn();
  return { resetClient, resetManagedServer, quitDesktop };
}

const realLocation = window.location;
afterEach(() => {
  Object.defineProperty(window, "location", {
    value: realLocation,
    configurable: true,
  });
});

describe("starting fresh where no node runs beside the app", () => {
  it("offers Start fresh in Settings instead of the Mac reset", async () => {
    renderIn(testApp({ api: resetApis() }), <Settings />);

    expect(await screen.findByTestId("settings-start-fresh")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Reset…" })).not.toBeInTheDocument();
  });

  it("previews only this app's state and never touches the managed reset", async () => {
    const user = userEvent.setup();
    const api = resetApis();
    renderIn(testApp({ api }), <Settings />);

    await user.click(await screen.findByTestId("settings-start-fresh"));

    expect(api.resetClient).toHaveBeenCalledExactlyOnceWith(undefined, undefined);
    expect(api.resetManagedServer).not.toHaveBeenCalled();
    expect(
      await screen.findByRole("heading", { name: "Start fresh on this device" }),
    ).toBeInTheDocument();
    expect(screen.getByTestId("client-reset-summary")).toHaveTextContent(
      "connect to a node again",
    );
    expect(screen.getByTestId("reset-browser-clear")).toHaveTextContent(
      "cleared permanently",
    );
    expect(screen.getByTestId("reset-browser-paths")).toHaveTextContent("webview:main");
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(await screen.findByTestId("settings-start-fresh")).toBeInTheDocument();
    expect(api.quitDesktop).not.toHaveBeenCalled();
  });

  it("deletes after confirmation and reloads into connecting to a node", async () => {
    const user = userEvent.setup();
    const reload = vi.fn();
    Object.defineProperty(window, "location", {
      value: { ...realLocation, reload },
      configurable: true,
    });
    const api = resetApis();
    renderIn(testApp({ api }), <Settings />);

    await user.click(await screen.findByTestId("settings-start-fresh"));
    await user.click(
      await screen.findByRole("button", { name: "Delete and start fresh" }),
    );
    await user.click(screen.getByRole("button", { name: "Delete permanently" }));

    expect(api.resetClient).toHaveBeenLastCalledWith(
      clientPreview().deleteConfirmation,
      "delete",
    );
    expect(
      await screen.findByRole("heading", { name: "This app was reset" }),
    ).toBeInTheDocument();
    expect(screen.queryByText(/Quit and reopen/)).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Connect to a node" }));
    expect(reload).toHaveBeenCalledOnce();
    expect(api.quitDesktop).not.toHaveBeenCalled();
  });
});

import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type {
  ClientAccessRequestView,
  DesktopClientSnapshot,
} from "@source-inc/gents-desktop-client";
import { renderIn, testApp } from "./app-fixture";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";
import { SetupScreen } from "../src/ui/screens/setup/SetupScreen";

const phone = vi.hoisted(() => ({ mobile: true }));
const camera = vi.hoisted(() => ({
  checkPermissions: vi.fn<() => Promise<string>>(),
  requestPermissions: vi.fn<() => Promise<string>>(),
  scan: vi.fn<() => Promise<{ content: string; format: string; bounds: unknown }>>(),
}));

vi.mock("../src/lib/shellPlatform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/lib/shellPlatform")>()),
  supportsLocalManagedServer: () => false,
  isMobileTauriShell: () => phone.mobile,
}));
vi.mock("@tauri-apps/plugin-barcode-scanner", () => ({
  Format: { QRCode: "QR_CODE" },
  ...camera,
}));

const request: ClientAccessRequestView = {
  requestId: "request-phone",
  nodeDid: "did:key:target",
  clientDid: "did:key:client",
  state: "pending",
};
const snapshot = {
  bootstrap,
  client: { deployments: [deployment], accessRequests: [] },
} as unknown as DesktopClientSnapshot;

beforeEach(() => {
  phone.mobile = true;
  camera.checkPermissions.mockReset().mockResolvedValue("granted");
  camera.requestPermissions.mockReset().mockResolvedValue("granted");
  camera.scan.mockReset();
});

describe("connecting a phone by scanning the node's QR code", () => {
  it("requests access at the address the code holds", async () => {
    camera.scan.mockResolvedValue({
      content: "http://192.168.99.26:9191\n",
      format: "QR_CODE",
      bounds: null,
    });
    const app = testApp({ snapshot, supportsManagedServer: false });
    const enroll = vi
      .spyOn(app.actions, "requestRuntimeAccess")
      .mockResolvedValue(request);
    renderIn(app, <SetupScreen onDone={vi.fn()} />);

    await userEvent.click(screen.getByRole("button", { name: "Scan QR code" }));

    expect(enroll).toHaveBeenCalledWith("http://192.168.99.26:9191");
  });

  it("asks for the camera before scanning and says how to recover when refused", async () => {
    camera.checkPermissions.mockResolvedValue("prompt");
    camera.requestPermissions.mockResolvedValue("denied");
    const app = testApp({ snapshot, supportsManagedServer: false });
    const enroll = vi.spyOn(app.actions, "requestRuntimeAccess");
    renderIn(app, <SetupScreen onDone={vi.fn()} />);

    await userEvent.click(screen.getByRole("button", { name: "Scan QR code" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Allow it in the phone's settings for Gents, or type the address.",
    );
    expect(camera.scan).not.toHaveBeenCalled();
    expect(enroll).not.toHaveBeenCalled();
  });

  it("requests nothing when the person closes the scanner", async () => {
    camera.scan.mockRejectedValue("cancelled");
    const app = testApp({ snapshot, supportsManagedServer: false });
    const enroll = vi.spyOn(app.actions, "requestRuntimeAccess");
    renderIn(app, <SetupScreen onDone={vi.fn()} />);

    await userEvent.click(screen.getByRole("button", { name: "Scan QR code" }));

    expect(camera.scan).toHaveBeenCalled();
    expect(enroll).not.toHaveBeenCalled();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("says when the camera fails to scan", async () => {
    camera.scan.mockRejectedValue("No camera available on this device");
    const app = testApp({ snapshot, supportsManagedServer: false });
    const enroll = vi.spyOn(app.actions, "requestRuntimeAccess");
    renderIn(app, <SetupScreen onDone={vi.fn()} />);

    await userEvent.click(screen.getByRole("button", { name: "Scan QR code" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "No camera available on this device",
    );
    expect(enroll).not.toHaveBeenCalled();
  });

  it("offers no scanner on a computer", () => {
    phone.mobile = false;
    renderIn(
      testApp({ snapshot, supportsManagedServer: false }),
      <SetupScreen onDone={vi.fn()} />,
    );

    expect(
      screen.queryByRole("button", { name: "Scan QR code" }),
    ).not.toBeInTheDocument();
  });
});

import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DesktopClientSnapshot } from "@source-inc/gents-desktop-client";

import { GeneralPanel } from "../src/ui/screens/settings/GeneralPanel";
import * as nativeShell from "../src/lib/nativeShell";
import * as shellPlatform from "../src/lib/shellPlatform";
import { publishSnapshot, renderIn, testApp } from "./app-fixture";

afterEach(() => vi.restoreAllMocks());

const onMac = () => vi.spyOn(shellPlatform, "isMacTauriShell").mockReturnValue(true);

const menuBarSwitch = () => screen.getByRole("switch", { name: "Show in menu bar" });

const read = () =>
  waitFor(() => expect(menuBarSwitch()).not.toHaveAttribute("aria-disabled", "true"));

const groupTitles = () =>
  Array.from(
    document.querySelectorAll("[data-slot=field-legend]"),
    (l) => l.textContent,
  );

const APP_DID = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";

const withAppDid = () =>
  testApp({
    snapshot: { bootstrap: {}, client: { clientDid: APP_DID, deployments: [] } },
  });

const rowOf = (label: string) =>
  screen.getByText(label).closest("[data-slot=field-row]") as HTMLElement;

describe("this app's identity", () => {
  it("closes the Nodes group, on every platform", () => {
    renderIn(withAppDid(), <GeneralPanel />);
    const nodes = rowOf("This app's identity").closest("fieldset") as HTMLElement;
    expect(within(nodes).getByText("Nodes")).toBeVisible();
    expect(
      rowOf("Hidden").compareDocumentPosition(rowOf("This app's identity")) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("shows short, and copies whole", () => {
    const writeText = vi.fn(async () => {});
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    try {
      renderIn(withAppDid(), <GeneralPanel />);
      const row = rowOf("This app's identity");
      expect(row).toHaveTextContent("How nodes recognize this app.");
      const shown = within(row).getByText("did:key:z6Mkha…ta2doK");
      expect(shown).toHaveAttribute("title", APP_DID);
      expect(row).not.toHaveTextContent(APP_DID);
      fireEvent.click(
        within(row).getByRole("button", { name: "Copy this app's identity" }),
      );
      expect(writeText).toHaveBeenCalledWith(APP_DID);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("stays hidden until it is known", () => {
    const app = testApp();
    renderIn(app, <GeneralPanel />);
    expect(screen.queryByText("This app's identity")).toBeNull();
    act(() =>
      publishSnapshot(app, {
        bootstrap: {},
        client: { clientDid: APP_DID, deployments: [] },
      } as unknown as DesktopClientSnapshot),
    );
    expect(screen.getByText("This app's identity")).toBeVisible();
  });
});

describe("the System settings", () => {
  it("are not offered outside the macOS app", () => {
    const reading = vi.spyOn(nativeShell, "menuBarShown").mockResolvedValue(true);
    renderIn(withAppDid(), <GeneralPanel />);
    expect(groupTitles()).toEqual(["Nodes", "Sessions", "Privacy"]);
    expect(screen.queryByRole("switch", { name: "Show in menu bar" })).toBeNull();
    expect(reading).not.toHaveBeenCalled();
  });

  it("sit on General after Sessions, with the menu bar icon read from the app and changed at once", async () => {
    onMac();
    vi.spyOn(nativeShell, "menuBarShown").mockResolvedValue(false);
    const save = vi.spyOn(nativeShell, "setMenuBarShown").mockResolvedValue();
    const user = userEvent.setup();
    renderIn(testApp(), <GeneralPanel />);
    expect(groupTitles()).toEqual(["Nodes", "Sessions", "System", "Privacy"]);
    expect(
      screen.getByText(
        "Keep the Gents icon in the menu bar. The Dock still opens the app.",
      ),
    ).toBeVisible();
    await read();
    expect(menuBarSwitch()).not.toBeChecked();
    await user.click(menuBarSwitch());
    expect(save).toHaveBeenCalledWith(true);
    expect(menuBarSwitch()).toBeChecked();
  });

  it("put the switch back and say so when the change fails", async () => {
    onMac();
    vi.spyOn(nativeShell, "menuBarShown").mockResolvedValue(true);
    vi.spyOn(nativeShell, "setMenuBarShown").mockRejectedValue(new Error("denied"));
    const user = userEvent.setup();
    renderIn(testApp(), <GeneralPanel />);
    await read();
    await user.click(menuBarSwitch());
    const error = await screen.findByText("Couldn't change this setting.");
    expect(error.closest("[data-slot=field-row]")).toContainElement(menuBarSwitch());
    expect(menuBarSwitch()).toBeChecked();
  });

  it("say when the setting can't be read, leaving the switch alone", async () => {
    onMac();
    vi.spyOn(nativeShell, "menuBarShown").mockRejectedValue(new Error("denied"));
    const save = vi.spyOn(nativeShell, "setMenuBarShown").mockResolvedValue();
    renderIn(testApp(), <GeneralPanel />);
    expect(await screen.findByText("Couldn't read this setting.")).toBeVisible();
    expect(menuBarSwitch()).toHaveAttribute("aria-disabled", "true");
    expect(save).not.toHaveBeenCalled();
  });
});

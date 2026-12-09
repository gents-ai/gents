import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

import { GeneralPanel } from "../src/ui/screens/settings/GeneralPanel";
import * as nativeShell from "../src/lib/nativeShell";
import * as shellPlatform from "../src/lib/shellPlatform";
import { renderIn, testApp } from "./app-fixture";

afterEach(() => vi.restoreAllMocks());

const onMac = () => vi.spyOn(shellPlatform, "isMacTauriShell").mockReturnValue(true);

const menuBarSwitch = () => screen.getByRole("switch", { name: "Show in menu bar" });

const read = () =>
  waitFor(() => expect(menuBarSwitch()).not.toHaveAttribute("aria-disabled", "true"));

describe("the Desktop app settings", () => {
  it("are not offered outside the macOS app", () => {
    const reading = vi.spyOn(nativeShell, "menuBarShown").mockResolvedValue(true);
    renderIn(testApp(), <GeneralPanel />);
    expect(screen.queryByText("Desktop app")).toBeNull();
    expect(screen.queryByRole("switch", { name: "Show in menu bar" })).toBeNull();
    expect(reading).not.toHaveBeenCalled();
  });

  it("open General with the menu bar icon, read from the app and changed at once", async () => {
    onMac();
    vi.spyOn(nativeShell, "menuBarShown").mockResolvedValue(false);
    const save = vi.spyOn(nativeShell, "setMenuBarShown").mockResolvedValue();
    const user = userEvent.setup();
    renderIn(testApp(), <GeneralPanel />);
    const group = screen.getByText("Desktop app");
    expect(
      group.compareDocumentPosition(screen.getByText("Appearance")) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(screen.getByText("Keep the Gents icon in the menu bar.")).toBeVisible();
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

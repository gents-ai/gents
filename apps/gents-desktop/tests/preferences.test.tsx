import { act, within, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

import { AppearancePanel } from "../src/ui/screens/settings/AppearancePanel";
import { GeneralPanel } from "../src/ui/screens/settings/GeneralPanel";
import { renderIn, testApp } from "./app-fixture";
import * as nativeShell from "../src/lib/nativeShell";
import { usePlatformSetup } from "../src/ui/app/platform";
import { preferences, resetPreferences, zoomLevel } from "../src/ui/preferences";

/* jsdom has no constructed style sheets, which the drawn sample needs */
vi.mock("../src/ui/screens/InlineDiff", () => ({ default: () => null }));

afterEach(() => {
  vi.restoreAllMocks();
  resetPreferences();
});

describe("the viewer's preferences", () => {
  it("apply the theme to the document as the appearance settings change it", async () => {
    const user = userEvent.setup();
    renderIn(testApp(), <AppearancePanel />);
    const theme = screen.getByRole("group", { name: "Theme" });
    await user.click(within(theme).getByRole("button", { name: "Dark" }));
    expect(document.documentElement.dataset.theme).toBe("dark");
    expect(within(theme).getByRole("button", { name: "Dark" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    /* the arrow keys move between the three */
    await user.keyboard("{ArrowLeft}");
    expect(within(theme).getByRole("button", { name: "Light" })).toHaveFocus();
    await user.keyboard("{Enter}");
    expect(document.documentElement.dataset.theme).toBeUndefined();
  });

  it("reduce motion on the document as the appearance settings choose it", async () => {
    const user = userEvent.setup();
    renderIn(testApp(), <AppearancePanel />);
    const choice = screen.getByRole("combobox", { name: "Reduce motion" });
    expect(choice).toHaveTextContent("Match system");
    expect(document.documentElement.dataset.reduceMotion).toBeUndefined();
    await user.click(choice);
    await user.click(await screen.findByRole("option", { name: "Always reduce" }));
    expect(document.documentElement.dataset.reduceMotion).toBe("");
    await user.click(choice);
    await user.click(await screen.findByRole("option", { name: "Match system" }));
    expect(document.documentElement.dataset.reduceMotion).toBeUndefined();
  });

  it("allows a saved opt-in to be turned off when telemetry is unconfigured", async () => {
    vi.spyOn(nativeShell, "productTelemetryStatus").mockResolvedValue({
      configured: false,
      enabled: true,
    });
    const save = vi
      .spyOn(nativeShell, "setProductTelemetry")
      .mockResolvedValue({ configured: false, enabled: false });
    const user = userEvent.setup();
    renderIn(testApp(), <GeneralPanel />);
    await user.click(await screen.findByRole("combobox", { name: "Usage telemetry" }));
    await user.click(await screen.findByRole("option", { name: "Off" }));
    await waitFor(() => expect(save).toHaveBeenCalledWith(false));
    expect(
      await screen.findByText("Not set up in this build, so nothing is sent."),
    ).toBeVisible();
  });

  it("does not offer opt-in without a configured endpoint", async () => {
    vi.spyOn(nativeShell, "productTelemetryStatus").mockResolvedValue({
      configured: false,
      enabled: false,
    });
    renderIn(testApp(), <GeneralPanel />);
    expect(
      await screen.findByText("Not set up in this build, so nothing is sent."),
    ).toBeVisible();
    expect(screen.queryByRole("combobox", { name: "Usage telemetry" })).toBeNull();
  });

  it("shows a status that can't be read as the setting's row, not loose text", async () => {
    vi.spyOn(nativeShell, "productTelemetryStatus").mockRejectedValue(
      new Error("denied"),
    );
    renderIn(testApp(), <GeneralPanel />);
    const status = await screen.findByText("Couldn't read this setting.");
    expect(status.closest("[data-slot=field-row]")).toHaveTextContent(
      "Usage telemetry",
    );
    expect(screen.queryByText(/Couldn't save/)).toBeNull();
  });

  it("says a change didn't save on the setting itself", async () => {
    vi.spyOn(nativeShell, "productTelemetryStatus").mockResolvedValue({
      configured: true,
      enabled: false,
    });
    vi.spyOn(nativeShell, "setProductTelemetry").mockRejectedValue(new Error("denied"));
    const user = userEvent.setup();
    renderIn(testApp(), <GeneralPanel />);
    await user.click(await screen.findByRole("combobox", { name: "Usage telemetry" }));
    await user.click(await screen.findByRole("option", { name: "On" }));
    const error = await screen.findByText(
      "Couldn't save the change. It may not last after a restart.",
    );
    expect(error.closest("[data-slot=field-row]")).toContainElement(
      screen.getByRole("combobox", { name: "Usage telemetry" }),
    );
  });

  it("prevents overlapping consent changes while a save is pending", async () => {
    vi.spyOn(nativeShell, "productTelemetryStatus").mockResolvedValue({
      configured: true,
      enabled: false,
    });
    let complete!: (value: nativeShell.ProductTelemetryStatus) => void;
    const save = vi.spyOn(nativeShell, "setProductTelemetry").mockReturnValue(
      new Promise((resolve) => {
        complete = resolve;
      }),
    );
    const user = userEvent.setup();
    renderIn(testApp(), <GeneralPanel />);
    await user.click(await screen.findByRole("combobox", { name: "Usage telemetry" }));
    await user.click(await screen.findByRole("option", { name: "On" }));
    expect(save).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("combobox", { name: "Usage telemetry" })).toBeDisabled();
    complete({ configured: true, enabled: true });
    await waitFor(() =>
      expect(
        screen.getByRole("combobox", { name: "Usage telemetry" }),
      ).toHaveTextContent("On"),
    );
  });

  it("zoom every window a step at a time, and back to actual size", async () => {
    vi.spyOn(nativeShell, "inNativeShell").mockReturnValue(true);
    const user = userEvent.setup();
    renderIn(testApp(), <AppearancePanel />);
    const row = screen
      .getByText("Zoom")
      .closest("[data-slot=field-row]") as HTMLElement;
    const button = (name: string) => within(row).getByRole("button", { name });
    expect(row).toHaveTextContent("100%");
    expect(button("Reset")).toBeDisabled();

    await user.click(button("Zoom in"));
    await user.click(button("Zoom in"));
    expect(row).toHaveTextContent("125%");
    expect(zoomLevel()).toBe(1.25);
    expect(button("Reset")).toBeEnabled();
    await user.click(button("Zoom out"));
    expect(row).toHaveTextContent("110%");
    await user.click(button("Reset"));
    expect(row).toHaveTextContent("100%");
    expect(button("Reset")).toBeDisabled();

    /* the ends of the steps */
    const steps = (action: "in" | "out", times: number) =>
      act(() => {
        for (let i = 0; i < times; i++) preferences.zoom(action);
      });
    steps("in", 5);
    expect(row).toHaveTextContent("200%");
    expect(button("Zoom in")).toBeDisabled();
    expect(button("Zoom out")).toBeEnabled();
    steps("out", 9);
    expect(row).toHaveTextContent("67%");
    expect(button("Zoom out")).toBeDisabled();
    expect(button("Zoom in")).toBeEnabled();
  });

  it("offer no zoom outside the app's own windows", () => {
    renderIn(testApp(), <AppearancePanel />);
    expect(screen.getByText("Theme")).toBeVisible();
    expect(screen.queryByText("Zoom")).toBeNull();
  });

  it("show the zoom the keys set, which the setting steps the same way", async () => {
    vi.spyOn(nativeShell, "inNativeShell").mockReturnValue(true);
    const applied = vi
      .spyOn(nativeShell, "setWebviewZoom")
      .mockImplementation(() => {});
    const step = vi.spyOn(preferences, "zoom");
    function Shell() {
      usePlatformSetup();
      return <AppearancePanel />;
    }
    const user = userEvent.setup();
    renderIn(testApp(), <Shell />);
    const row = screen
      .getByText("Zoom")
      .closest("[data-slot=field-row]") as HTMLElement;
    const press = (key: string) =>
      act(() => {
        document.body.dispatchEvent(
          new KeyboardEvent("keydown", { key, ctrlKey: true, bubbles: true }),
        );
      });

    press("=");
    expect(row).toHaveTextContent("110%");
    await user.click(within(row).getByRole("button", { name: "Zoom in" }));
    expect(row).toHaveTextContent("125%");
    press("0");
    expect(row).toHaveTextContent("100%");
    expect(step.mock.calls).toEqual([["in"], ["in"], ["reset"]]);
    expect(applied.mock.calls.map(([zoom]) => zoom)).toEqual([1, 1.1, 1.25, 1]);
  });
});

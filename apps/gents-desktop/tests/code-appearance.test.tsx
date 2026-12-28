import { cleanup, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { getResolvedThemes, resolveThemes } from "@pierre/diffs";

import { CODE_THEMES } from "../src/ui/lib/codeAppearance";
import {
  applyChosenAppearance,
  preferences,
  resetPreferences,
  restorePreferences,
} from "../src/ui/preferences";
import { AppearancePanel } from "../src/ui/screens/settings/AppearancePanel";
import { renderIn, testApp } from "./app-fixture";

/* jsdom has no constructed style sheets, which the drawn sample needs */
vi.mock("../src/ui/screens/InlineDiff", () => ({ default: () => null }));

const root = document.documentElement;

afterEach(() => {
  cleanup();
  resetPreferences();
  applyChosenAppearance();
  localStorage.clear();
});

describe("how code looks", () => {
  it("offers only colors both highlighters have", async () => {
    const names = Object.values(CODE_THEMES).flatMap((themes) => Object.keys(themes));
    for (const highlighter of ["highlights", "shiki-js"] as const) {
      await resolveThemes(names, highlighter);
      expect(getResolvedThemes(names, highlighter)).toHaveLength(names.length);
    }
  });

  it("marks the page with a chosen size only, so the default leaves chats alone", () => {
    expect(root.dataset.codeSize).toBeUndefined();
    preferences.setCodeSize(14);
    expect(root.style.getPropertyValue("--code-size")).toBe("14px");
    preferences.setCodeSize(12);
    expect(root.dataset.codeSize).toBeUndefined();
    expect(root.style.getPropertyValue("--code-size")).toBe("");
  });

  it("drops a stored choice this build doesn't know", () => {
    const kept = restorePreferences(
      { codeThemes: { light: "gone", dark: "nord" }, codeSize: 99 },
      restorePreferences({}, {
        codeThemes: { light: "one-light", dark: "one-dark-pro" },
        codeSize: 13,
      } as never),
    );
    expect(kept.codeThemes).toEqual({ light: "one-light", dark: "nord" });
    expect(kept.codeSize).toBe(13);
  });

  it("is chosen on the Appearance page", async () => {
    const user = userEvent.setup();
    renderIn(testApp(), <AppearancePanel />);
    await user.click(screen.getByRole("combobox", { name: "Text size" }));
    await user.click(await screen.findByRole("option", { name: "16 px" }));
    expect(root.dataset.codeSize).toBe("16");
    /* the theme the app is in first, the other one behind the switch */
    expect(
      screen.getByRole("combobox", { name: "Colors in light: Default" }),
    ).toBeTruthy();
    const colors = screen.getByRole("group", { name: "Colors for" });
    await user.click(within(colors).getByRole("button", { name: "Dark" }));
    await user.click(screen.getByRole("combobox", { name: "Colors in dark: Default" }));
    await user.type(
      await screen.findByRole("combobox", { name: "Search colors" }),
      "nor",
    );
    await user.click(await screen.findByRole("option", { name: "Nord" }));
    expect(
      JSON.parse(localStorage.getItem("gents-preferences")!).state.codeThemes,
    ).toEqual({
      light: "pierre-light",
      dark: "nord",
    });
  });
});

import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  publishUxPlugin,
  resetUxPluginStore,
  type UxPluginRecord,
} from "../src/ui/contrib/plugins-store";
import { href } from "../src/ui/lib/router";
import { UxPluginsPanel } from "../src/ui/screens/agent/UxPluginsPanel";
import { renderIn, testApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";

const plugin = (id: string, over: Partial<UxPluginRecord> = {}): UxPluginRecord => ({
  id,
  name: `Plugin ${id}`,
  door: over.pack ? "pack" : "bundled",
  status: "loaded",
  ...over,
});

describe("UX plugins from packs", () => {
  const store = new Map<string, string>();
  beforeEach(() => {
    store.clear();
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => store.set(key, value),
      removeItem: (key: string) => store.delete(key),
    });
    resetUxPluginStore();
  });
  afterEach(() => {
    resetUxPluginStore();
    vi.unstubAllGlobals();
  });
  const show = () => renderIn(testApp(), <UxPluginsPanel deployment={deployment} />);

  it("lists the device's own first and folds each pack's under its header", async () => {
    const user = userEvent.setup();
    /* a fold chosen in another list is not this list's */
    store.set(
      "gents.config.packGroups.workflows",
      JSON.stringify({ "zeta/charts": true }),
    );
    publishUxPlugin(plugin("board", { pack: "acme/board" }));
    publishUxPlugin(plugin("charts", { pack: "zeta/charts" }));
    publishUxPlugin(plugin("notes"));
    publishUxPlugin(plugin("cards", { pack: "acme/board" }));
    show();

    expect(screen.getByText("Plugin notes")).toBeInTheDocument();
    expect(screen.queryByText("Plugin board")).toBeNull();
    expect(screen.queryByText("Plugin charts")).toBeNull();
    expect(
      screen
        .getAllByRole("button", { name: /from this pack/ })
        .map((header) => header.textContent),
    ).toEqual(["acme/board· 2 from this pack", "zeta/charts· 1 from this pack"]);
    for (const link of screen.getAllByRole("link", { name: /Packs/ }))
      expect(link).toHaveAttribute(
        "href",
        href({ name: "agent", nodeDid: deployment.nodeDid, section: "packs" }),
      );

    await user.click(screen.getByRole("button", { name: /acme\/board/ }));
    expect(screen.getByText("Plugin board")).toBeInTheDocument();
    expect(screen.getByText("Plugin cards")).toBeInTheDocument();
    expect(screen.queryByText("Plugin charts")).toBeNull();
    expect(screen.getAllByText(/acme\/board/)).toHaveLength(1);
    expect(JSON.parse(store.get("gents.config.packGroups.ux-plugins")!)).toEqual({
      "acme/board": true,
    });
  });

  it("says where a plugin came from on its row, except for a pack's under its header", async () => {
    const user = userEvent.setup();
    publishUxPlugin(plugin("notes", { description: "Keeps notes" }));
    publishUxPlugin(plugin("folder", { door: "dev" }));
    publishUxPlugin(
      plugin("board", { door: "pack", pack: "acme/board", description: "A board" }),
    );
    publishUxPlugin(plugin("cards", { door: "pack", pack: "acme/board" }));
    publishUxPlugin(plugin("page", { door: "document", pack: "acme/board" }));
    show();
    await user.click(screen.getByRole("button", { name: /acme\/board/ }));

    const says = (id: string) =>
      screen
        .getByTestId(`ux-plugin-row-${id}`)
        .parentElement!.querySelector("[data-slot=field-description]")?.textContent ??
      null;
    expect(says("notes")).toBe("Built in · Keeps notes");
    expect(says("folder")).toBe("Dev folder");
    expect(says("board")).toBe("A board");
    expect(says("cards")).toBeNull();
    expect(says("page")).toBe("Page on this node");
  });

  it("starts a pack open when one of its plugins failed", () => {
    publishUxPlugin(plugin("notes"));
    publishUxPlugin(plugin("fine", { pack: "acme/fine" }));
    publishUxPlugin(
      plugin("broken", { pack: "acme/broken", status: "error", error: "did not load" }),
    );
    show();

    expect(screen.getByText("did not load")).toBeInTheDocument();
    expect(screen.queryByText("Plugin fine")).toBeNull();
  });
});

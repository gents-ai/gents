import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ManagedServerStatus } from "@source-inc/gents-desktop-client";
import { describe, expect, it, vi } from "vitest";

const toast = vi.hoisted(() => vi.fn());
vi.mock("sonner", () => ({ toast }));
vi.mock("@/lib/nativeShell", () => ({
  canPickDirectory: () => true,
  pickDirectory: vi.fn().mockRejectedValue(new Error("dialog unavailable")),
  homeFolder: () => Promise.resolve(null),
}));

import { ChatFolderPicker, SelectedChatFolder } from "@/ui/screens/ChatFolderPicker";
import { failureText } from "@/lib/reasonText";
import { isWithin } from "@/ui/lib/paths";
import { node, publish, renderIn, renderRouted, testApp } from "./app-fixture";

const open = async (name: RegExp) => {
  fireEvent.click(screen.getByRole("button", { name }));
  return screen.findByRole("menuitem", { name: "Choose a folder…" });
};

describe("the chat folder picker", () => {
  it("reports a picker that failed to open", async () => {
    render(<ChatFolderPicker folder={null} onChange={vi.fn()} />);
    fireEvent.click(await open(/Agent's folder/));
    await waitFor(() =>
      expect(toast).toHaveBeenCalledWith(
        "Couldn’t choose a folder: dialog unavailable",
        { id: "Couldn’t choose a folder: dialog unavailable" },
      ),
    );
  });

  it("shows the current folder from ~, shortened from the left", async () => {
    render(
      <ChatFolderPicker
        folder="/Users/main/Projects/gents/gents-test-workspace"
        home="/Users/main"
        onChange={vi.fn()}
      />,
    );
    await open(/gents-test-workspace/);
    expect(screen.getByText("~/…/gents/gents-test-workspace")).toHaveAttribute(
      "title",
      "/Users/main/Projects/gents/gents-test-workspace",
    );
  });

  it("picks a recent folder again, or none", async () => {
    const onChange = vi.fn();
    render(
      <ChatFolderPicker
        folder="/work/notes"
        recent={["/work/notes", "/work/site"]}
        onChange={onChange}
      />,
    );
    await open(/notes/);
    expect(screen.getByRole("menuitemradio", { name: "notes" })).toHaveAttribute(
      "aria-checked",
      "true",
    );
    fireEvent.click(screen.getByRole("menuitemradio", { name: "site" }));
    expect(onChange).toHaveBeenLastCalledWith("/work/site");
    await open(/notes/);
    fireEvent.click(screen.getByRole("menuitemradio", { name: "Agent's folder" }));
    expect(onChange).toHaveBeenLastCalledWith(null);
  });

  /** New session with `folder` picked, on a node set up to work in `root`. */
  const pick = (
    root: string | null,
    {
      ceiling = "readwrite",
      folder = "/Users/main/site",
      links = {},
      running,
      managedServerStatus,
    }: {
      ceiling?: string;
      folder?: string | null;
      /** where a path really leads */
      links?: Record<string, string>;
      /** the folder the running node says it works in */
      running?: string;
      managedServerStatus?: () => Promise<unknown>;
    } = {},
  ) => {
    const app = testApp({
      api: {
        managedServerStatus,
        validateManagedServerRoot: async (path: string) => {
          if (path.includes("gone")) throw new Error("Cannot access it");
          return links[path] ?? path;
        },
      },
      snapshot: {
        bootstrap: { initToolRoot: root, initToolCeiling: ceiling },
        client: { deployments: [node()] },
      },
    });
    if (running)
      app.stores.localServer.setState({
        status: {
          state: "running",
          effectiveToolCeiling: "readwrite",
          effectiveToolRoot: running,
        } as ManagedServerStatus,
      });
    app.actions.setChatFolder(folder);
    const shown = renderRouted(app, { name: "session", sessionId: null }, (route) => (
      <>
        <output>{JSON.stringify(route)}</output>
        <SelectedChatFolder />
      </>
    ));
    return { ...shown, app };
  };
  const refused = async () => {
    await act(async () => {});
    return screen.queryByRole("button", { name: /the node won't start here/ }) !== null;
  };

  it("says when the node won't start in the folder, and leads to its access", async () => {
    /* a folder within, by whole names, and a node with no limit */
    for (const root of ["/Users/main", "/Users/main/site/", null]) {
      const { unmount } = pick(root);
      expect(await refused()).toBe(false);
      unmount();
    }
    /* a node without file access holds agents to no folder */
    const { unmount } = pick("/Users/main/sit", { ceiling: "meta_only" });
    expect(await refused()).toBe(false);
    unmount();
    pick("/Users/main/sit");
    expect(await refused()).toBe(true);
    await open(/site/);
    const change = screen.getByRole("menuitem", { name: "Change host access…" });
    expect(change).toHaveAccessibleDescription(
      "The node won't start here. It starts only inside /Users/main/sit",
    );
    fireEvent.click(change);
    expect(screen.getByRole("status")).toHaveTextContent(
      JSON.stringify({ name: "localNodeSettings", item: "host-access" }),
    );
  });

  it("goes by where folders really are, as the node does", async () => {
    /* a link outside that leads inside, and a node folder that is a link */
    const inside = pick("/work", {
      folder: "/shortcut",
      links: { "/shortcut": "/work/site" },
    });
    expect(await refused()).toBe(false);
    inside.unmount();
    const linked = pick("/home/me", {
      folder: "/data/me/site",
      links: { "/home/me": "/data/me" },
    });
    expect(await refused()).toBe(false);
    linked.unmount();
    /* a folder that can't be followed goes by its name */
    pick("/work", { folder: "/gone/site" });
    expect(await refused()).toBe(true);
  });

  it("asks the running node before what it was set up with", async () => {
    const wider = pick("/work", { running: "/Users/main" });
    expect(await refused()).toBe(false);
    wider.unmount();
    pick("/Users/main", { running: "/work" });
    expect(await refused()).toBe(true);
  });

  it("reads what the running node says, again when it comes back", async () => {
    /* started outside the app, in a folder other than the one set up */
    let root = "/work";
    const managedServerStatus = vi.fn(async () => ({
      state: "external",
      effectiveToolCeiling: "readwrite",
      effectiveToolRoot: root,
    }));
    const { app } = pick("/Users/main", { managedServerStatus });
    expect(await refused()).toBe(true);
    root = "/Users/main";
    const connection = (runtimeConnection: "refused" | "connected") =>
      act(async () => publish(app, [node({ runtimeConnection })]));
    await connection("refused");
    await connection("connected");
    expect(await refused()).toBe(false);
    /* other news of the node asks nothing */
    const asked = managedServerStatus.mock.calls.length;
    await connection("connected");
    expect(managedServerStatus).toHaveBeenCalledTimes(asked);
  });

  it("asks nothing of the node before a folder is chosen", async () => {
    const managedServerStatus = vi.fn(async () => null);
    pick("/work", { folder: null, managedServerStatus });
    expect(await refused()).toBe(false);
    expect(managedServerStatus).not.toHaveBeenCalled();
  });

  it("is offered for this computer's node only", () => {
    const app = testApp({
      deployments: [node(), node({ nodeDid: "far", local: false })],
      selection: { nodeDid: node().nodeDid },
    });
    const { unmount } = renderIn(app, <SelectedChatFolder />);
    expect(screen.getByTestId("chat-folder")).toBeVisible();
    unmount();
    app.actions.selectNode("far");
    renderIn(app, <SelectedChatFolder />);
    expect(screen.queryByTestId("chat-folder")).toBeNull();
  });
});

it("knows a folder within another under either of its names on macOS", () => {
  expect(isWithin("/tmp/work/site", "/private/tmp/work")).toBe(true);
  expect(isWithin("/private/var/a", "/var/a")).toBe(true);
  expect(isWithin("/private/notes", "/notes")).toBe(false);
  expect(isWithin("/work", "/work/site")).toBe(false);
});

it("knows a folder within another as Windows writes a resolved path", () => {
  const root = String.raw`\\?\C:\Users\me\work`;
  expect(isWithin(String.raw`C:\Users\Me\work\site`, root)).toBe(true);
  expect(isWithin(String.raw`C:\Users\me\other`, root)).toBe(false);
  expect(isWithin(String.raw`\\host\share\site`, String.raw`\\?\UNC\host\share`)).toBe(
    true,
  );
});

it("says a turn failed for its folder, whatever the folder is called", () => {
  expect(
    failureText(
      "workspace placement /work/401 network escapes operator tool root /home",
    ),
  ).toMatch(/^Its folder is outside the one this node works in\./);
});

import { fireEvent, render, screen, waitFor } from "@testing-library/react";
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
import { node, renderIn, renderRouted, testApp } from "./app-fixture";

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

  it("says when the node can't work in the folder, and leads to its access", async () => {
    const pick = (root: string | null, ceiling = "readwrite") => {
      const app = testApp({
        snapshot: {
          bootstrap: { initToolRoot: root, initToolCeiling: ceiling },
          client: { deployments: [node()] },
        },
      });
      app.actions.setChatFolder("/Users/main/site");
      return renderRouted(app, { name: "session", sessionId: null }, (route) => (
        <>
          <output>{route.name}</output>
          <SelectedChatFolder />
        </>
      ));
    };
    /* a folder within, by whole names, and a node with no limit */
    for (const root of ["/Users/main", "/Users/main/site/", null]) {
      const { unmount } = pick(root);
      await open(/site/);
      expect(screen.queryByText("The node can't work here.")).toBeNull();
      unmount();
    }
    /* a node without file access holds agents to no folder */
    const { unmount } = pick("/Users/main/sit", "meta_only");
    await open(/site/);
    expect(screen.queryByText("The node can't work here.")).toBeNull();
    unmount();
    pick("/Users/main/sit");
    await open(/site ?, the node can't work here/);
    expect(screen.getByText("The node can't work here.")).toBeVisible();
    const change = screen.getByRole("menuitem", { name: "Change access…" });
    expect(change).toHaveAccessibleDescription(
      /^The node can't work here\. Its agents/,
    );
    fireEvent.click(change);
    expect(screen.getByRole("status")).toHaveTextContent("localNodeSettings");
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
  ).toMatch(/^Its folder is outside the one this node's agents may use\./);
});

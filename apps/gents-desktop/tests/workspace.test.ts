import { beforeEach, describe, expect, it, vi } from "vitest";
import { dockScope, restoreWorkspace, workspace } from "@/ui/app/workspace";
import { registerSurface } from "@/ui/app/surfaces";
const A = "session:a";

describe("the workspace store", () => {
  beforeEach(() => workspace.reset());

  it("opens a surface as a tab and shows it; opening it again only shows it", () => {
    workspace.openSurface(A, "trace");
    workspace.openSurface(A, "workers");
    workspace.openSurface(A, "trace");
    expect(workspace.dock(A)).toEqual({
      open: true,
      tabs: ["trace", "workers"],
      active: "trace",
    });
  });

  it("closing the showing tab shows its neighbour, and the last one closes the dock", () => {
    workspace.openSurface(A, "trace");
    workspace.openSurface(A, "workers");
    workspace.openSurface(A, "diagnostics");
    workspace.closeTab(A, "diagnostics");
    expect(workspace.dock(A)).toMatchObject({
      open: true,
      tabs: ["trace", "workers"],
      active: "workers",
    });
    workspace.closeTab(A, "trace");
    expect(workspace.dock(A)).toMatchObject({ tabs: ["workers"], active: "workers" });
    workspace.closeTab(A, "workers");
    expect(workspace.dock(A)).toEqual({ open: false, tabs: [], active: null });
  });

  it("moves a tab to another position, clamped, and keeps the one showing", () => {
    workspace.openSurface(A, "trace");
    workspace.openSurface(A, "workers");
    workspace.openSurface(A, "diagnostics");
    workspace.activate(A, "trace");
    workspace.moveTab(A, "trace", 2);
    expect(workspace.dock(A)).toMatchObject({
      tabs: ["workers", "diagnostics", "trace"],
      active: "trace",
    });
    workspace.moveTab(A, "diagnostics", -5);
    expect(workspace.dock(A).tabs).toEqual(["diagnostics", "workers", "trace"]);
    workspace.moveTab(A, "missing", 0);
    expect(workspace.dock(A).tabs).toEqual(["diagnostics", "workers", "trace"]);
  });

  it("reopens with no tabs, to show the panels it can open", () => {
    workspace.reopenDock(A);
    expect(workspace.dock(A)).toMatchObject({ open: true, tabs: [], active: null });
  });

  it("closing the dock keeps its tabs for reopening", () => {
    workspace.openSurface(A, "trace");
    workspace.closeDock(A);
    expect(workspace.dock(A)).toMatchObject({ open: false, tabs: ["trace"] });
    workspace.reopenDock(A);
    expect(workspace.dock(A).open).toBe(true);
  });
});

describe("each session's dock", () => {
  beforeEach(() => workspace.reset());

  it("finds a screen's dock from its route: a session's own, or the shared one", () => {
    expect(dockScope({ name: "session", sessionId: "a" })).toBe("session:a");
    expect(dockScope({ name: "session", sessionId: null })).toBe("session:new");
    expect(dockScope({ name: "sessions" })).toBe(dockScope({ name: "agents" }));
  });

  it("changes only the dock it names", () => {
    const shared = dockScope({ name: "sessions" });
    workspace.openSurface(A, "trace");
    workspace.openSurface("session:b", "workers");
    workspace.closeDock("session:b");
    expect(workspace.dock(A)).toEqual({ open: true, tabs: ["trace"], active: "trace" });
    expect(workspace.dock("session:b")).toMatchObject({
      open: false,
      tabs: ["workers"],
    });
    expect(workspace.dock(shared)).toEqual({ open: false, tabs: [], active: null });
  });

  it("gives a session created from the new-session screen the dock it was composed with", () => {
    workspace.openSurface("session:new", "trace");
    workspace.adoptNewSessionDock("created");
    expect(workspace.dock("session:created").tabs).toEqual(["trace"]);
    expect(workspace.dock("session:new").tabs).toEqual([]);
  });

  it("can forget the dock a created session adopted, as it can any visited one", () => {
    workspace.openSurface("session:new", "trace");
    workspace.adoptNewSessionDock("created");
    for (let i = 0; i < 200; i += 1) workspace.visit(`session:${i}`);
    expect(workspace.dock("session:created").tabs).toEqual([]);
  });

  it("remembers the tabs across runs but not that the dock was open", () => {
    const saved = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => saved.get(key) ?? null,
      setItem: (key: string, value: string) => saved.set(key, value),
      removeItem: (key: string) => saved.delete(key),
    });
    workspace.openSurface(A, "trace");
    vi.unstubAllGlobals();
    const persisted = JSON.parse(saved.get("gents-dock-by-scope") ?? "{}");
    expect(persisted.state.docks[A]).toEqual({
      open: false,
      tabs: ["trace"],
      active: "trace",
    });
  });

  it("forgets the docks of sessions not visited in a long while", () => {
    workspace.visit("session:first");
    workspace.openSurface("session:first", "trace");
    for (let i = 0; i < 200; i += 1) workspace.visit(`session:${i}`);
    expect(workspace.dock("session:first").tabs).toEqual([]);
    workspace.openSurface("session:199", "trace");
    workspace.visit("session:another");
    expect(workspace.dock("session:199").tabs).toEqual(["trace"]);
  });

  it("tells a forgotten dock's panels, even while another dock has them open", () => {
    const onClose = vi.fn();
    const remove = registerSurface({
      id: "kept",
      title: "Kept",
      icon: () => null,
      placements: ["dock"],
      render: () => null,
      onClose,
    });
    workspace.visit("session:first");
    workspace.openSurface("session:first", "kept");
    for (let i = 0; i < 199; i += 1) workspace.visit(`session:${i}`);
    workspace.openSurface("session:198", "kept");
    expect(onClose).not.toHaveBeenCalled();
    workspace.visit("session:another");
    expect(workspace.dock("session:first").tabs).toEqual([]);
    expect(onClose).toHaveBeenCalledOnce();
    remove();
  });
});

describe("restoring the docks from storage", () => {
  it("keeps what is well formed, closed", () => {
    expect(
      restoreWorkspace({
        docks: { [A]: { open: true, tabs: ["trace", "workers"], active: "workers" } },
        visited: [A],
      }),
    ).toEqual({
      docks: { [A]: { open: false, tabs: ["trace", "workers"], active: "workers" } },
      visited: [A],
    });
  });

  it("drops a scope whose dock is not one and tabs that are not ids", () => {
    expect(
      restoreWorkspace({
        docks: {
          [A]: { tabs: ["trace", 7, null, "trace", "workers"], active: "missing" },
          "session:b": { tabs: "trace" },
          "session:c": null,
          "session:d": ["trace"],
        },
        visited: [A, 3, A, "session:b"],
      }),
    ).toEqual({
      docks: { [A]: { open: false, tabs: ["trace", "workers"], active: "trace" } },
      visited: [A, "session:b"],
    });
  });

  it("starts empty from anything else", () => {
    for (const persisted of [
      undefined,
      null,
      "docks",
      [],
      { docks: [], visited: {} },
    ]) {
      expect(restoreWorkspace(persisted)).toEqual({ docks: {}, visited: [] });
    }
  });
});

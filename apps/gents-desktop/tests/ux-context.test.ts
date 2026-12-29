import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { resolveDirective } from "@/ui/contrib/directives";
import { emitUxEvent, listenerCount } from "@/ui/contrib/events";
import {
  createUxContext,
  installUxHost,
  isGentsUxPlugin,
  UndeclaredContributionError,
  type UxCaller,
  type UxHost,
} from "@/ui/contrib/plugin";
import { registry } from "@/ui/contrib/registry";
import {
  AGENT_SECTIONS_AREA,
  NAV_AREA,
  SESSION_HEADER_ACTIONS_AREA,
  TRANSCRIPT_DIRECTIVE_AREA,
} from "@/ui/contrib/types";

function fakeHost(): UxHost & {
  sent: string[];
  callers: UxCaller[];
  calls: Array<[string, unknown]>;
} {
  const sent: string[] = [];
  const callers: UxCaller[] = [];
  const calls: Array<[string, unknown]> = [];
  return {
    sent,
    callers,
    calls,
    shell: {
      route: () => ({ name: "sessions" }),
      navigate: () => {},
      deployments: () => [],
      selectedDeployment: () => null,
      selectedSessionId: () => null,
      send: async (content, caller) => {
        sent.push(content);
        callers.push(caller);
      },
    },
    os: {
      openExternal: async () => true,
      revealPath: async () => true,
      pickDirectory: async () => null,
    },
  };
}

let host: ReturnType<typeof fakeHost>;
beforeEach(() => {
  host = fakeHost();
  installUxHost(host);
  const store = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => store.set(key, value),
    removeItem: (key: string) => store.delete(key),
  });
});

const collected: Array<() => void> = [];
afterEach(() => {
  collected.splice(0).forEach((dispose) => dispose());
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("ux plugin context", () => {
  it("binds a data call to the expected runtime before dispatch", async () => {
    let node = "did:key:a";
    host.shell.selectedDeployment = () => ({ nodeDid: node }) as never;
    const call = vi.fn(async () => ({ kind: "create" as const, output: {} }));
    host.data = { call, surfaces: async () => [] };
    const ctx = createUxContext("docs", {
      onDispose: (dispose) => collected.push(dispose),
      listing: "gents/docs/docs",
    });
    expect(ctx.data.supportsExpectedNode).toBe(true);
    node = "did:key:b";
    await expect(ctx.data.call("docs", "save", {}, "did:key:a")).rejects.toThrow(
      "app’s data node changed",
    );
    expect(call).not.toHaveBeenCalled();
    await ctx.data.call("docs", "save", {}, "did:key:b");
    expect(call).toHaveBeenCalledWith(
      "gents/docs/docs",
      "did:key:b",
      "docs",
      "save",
      {},
    );
    let finish!: (value: { kind: "create"; output: object }) => void;
    call.mockReturnValueOnce(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    const pending = ctx.data.call("docs", "save", {}, "did:key:b");
    node = "did:key:c";
    finish({ kind: "create", output: {} });
    await pending;
    expect(call).toHaveBeenLastCalledWith(
      "gents/docs/docs",
      "did:key:b",
      "docs",
      "save",
      {},
    );
  });
  it("namespaces ids and stamps provenance", () => {
    const ctx = createUxContext("acme", { onDispose: (d) => collected.push(d) });
    ctx.register({ id: "row", area: SESSION_HEADER_ACTIONS_AREA, render: () => null });
    const [c] = registry.getArea(SESSION_HEADER_ACTIONS_AREA);
    expect(c?.id).toBe("acme:row");
    expect(c?.source).toBe("plugin:acme");
  });

  it("tears down every registration, event listener and timer through the disposers", () => {
    vi.useFakeTimers();
    const disposers: Array<() => void> = [];
    const ctx = createUxContext("acme", { onDispose: (d) => disposers.push(d) });
    ctx.register({ id: "row", area: SESSION_HEADER_ACTIONS_AREA, render: () => null });
    const heard = vi.fn();
    ctx.onEvent("client-updated", heard);
    const ticked = vi.fn();
    ctx.setInterval(ticked, 10);
    const listener = vi.fn();
    ctx.addEventListener(window, "resize", listener);
    expect(listenerCount("client-updated")).toBe(1);

    disposers.forEach((d) => d());

    expect(registry.getArea(SESSION_HEADER_ACTIONS_AREA)).toHaveLength(0);
    expect(listenerCount("client-updated")).toBe(0);
    emitUxEvent({ type: "client-updated", payload: {} });
    expect(heard).not.toHaveBeenCalled();
    vi.advanceTimersByTime(50);
    expect(ticked).not.toHaveBeenCalled();
    window.dispatchEvent(new Event("resize"));
    expect(listener).not.toHaveBeenCalled();
  });

  it("keeps two installations of a page on their own nodes across a selection change and unload", async () => {
    let selected = "local";
    host.shell.selectedDeployment = () => ({ nodeDid: selected }) as never;
    const stops = new Map<string, () => void>();
    const call = vi.fn(async () => ({ kind: "query" as const, output: {} }));
    host.data = {
      call,
      surfaces: async (_, node) => [node],
      watch: async (_, node) => {
        const stop = vi.fn();
        stops.set(node, stop);
        return stop;
      },
    };
    const listing = "example/pack/board";
    const open = async (dataNodeDid: string) => {
      const context = createUxContext("board", {
        listing,
        dataNodeDid,
        onDispose: (dispose) => collected.push(dispose),
      });
      await context.data.watch("board", "list", {}, () => {});
      return context.data;
    };
    const local = await open("local");
    const peer = await open("peer");
    selected = "peer";
    expect(await local.surfaces()).toEqual(["local"]);
    await local.call("board", "list");
    expect(call).toHaveBeenCalledWith(listing, "local", "board", "list", {});
    collected.shift()!();
    expect(stops.get("local")).toHaveBeenCalledTimes(1);
    expect(stops.get("peer")).not.toHaveBeenCalled();
    selected = "local";
    expect(await peer.surfaces()).toEqual(["peer"]);
    await peer.call("board", "list");
    expect(call).toHaveBeenLastCalledWith(listing, "peer", "board", "list", {});
  });

  it("releases stopped watches without accumulating plugin disposers", async () => {
    const disposers: Array<() => void> = [];
    const stop = vi.fn();
    host.shell.selectedDeployment = () => ({ nodeDid: "did:key:node" }) as never;
    host.data = {
      call: async () => ({ kind: "query", output: {} }),
      surfaces: async () => [],
      watch: async () => stop,
    };
    const ctx = createUxContext("board", {
      listing: "example/pack/board",
      onDispose: (dispose) => disposers.push(dispose),
    });
    for (let i = 0; i < 200; i++) {
      const close = await ctx.data.watch("board", "list", {}, () => {});
      close();
      close();
    }
    expect(stop).toHaveBeenCalledTimes(200);
    expect(disposers).toHaveLength(1);
    const active = await ctx.data.watch("board", "list", {}, () => {});
    disposers[0]();
    active();
    expect(stop).toHaveBeenCalledTimes(201);
    const afterUnload = await ctx.data.watch("board", "list", {}, () => {});
    afterUnload();
    expect(stop).toHaveBeenCalledTimes(202);
    expect(disposers).toHaveLength(1);
  });

  it("stops the remaining watches if one cleanup fails", async () => {
    const disposers: Array<() => void> = [];
    const bad = vi.fn(() => {
      throw new Error("cleanup failed");
    });
    const good = vi.fn();
    host.shell.selectedDeployment = () => ({ nodeDid: "did:key:node" }) as never;
    host.data = {
      call: async () => ({ kind: "query", output: {} }),
      surfaces: async () => [],
      watch: vi.fn().mockResolvedValueOnce(bad).mockResolvedValueOnce(good),
    };
    const ctx = createUxContext("board", {
      listing: "example/pack/board",
      onDispose: (dispose) => disposers.push(dispose),
    });
    await ctx.data.watch("board", "list", {}, () => {});
    await ctx.data.watch("board", "list", {}, () => {});
    expect(() => disposers[0]()).toThrow("cleanup failed");
    expect(bad).toHaveBeenCalledOnce();
    expect(good).toHaveBeenCalledOnce();
  });

  it("stops a watch whose startup completes after the context is retired", async () => {
    let retired = false;
    let complete: ((stop: () => void) => void) | undefined;
    const stop = vi.fn();
    host.shell.selectedDeployment = () => ({ nodeDid: "did:key:node" }) as never;
    host.data = {
      call: async () => ({ kind: "query", output: {} }),
      surfaces: async () => [],
      watch: () =>
        new Promise((resolve) => {
          complete = resolve;
        }),
    };
    const disposers: Array<() => void> = [];
    const ctx = createUxContext("board", {
      listing: "example/pack/board",
      onDispose: (dispose) => (retired ? dispose() : disposers.push(dispose)),
    });
    const pending = ctx.data.watch("board", "list", {}, () => {});
    retired = true;
    complete!(stop);
    const close = await pending;
    expect(stop).toHaveBeenCalledOnce();
    close();
    expect(stop).toHaveBeenCalledOnce();
    expect(disposers).toHaveLength(0);
  });

  it("refuses a contribution into an undeclared area, by name", () => {
    const ctx = createUxContext("acme", {
      onDispose: (d) => collected.push(d),
      declared: { areas: [NAV_AREA], directives: [] },
    });
    expect(() =>
      ctx.register({ id: "page", area: AGENT_SECTIONS_AREA, data: {} }),
    ).toThrow(UndeclaredContributionError);
    expect(() =>
      ctx.register({ id: "page", area: AGENT_SECTIONS_AREA, data: {} }),
    ).toThrow(/agent\.sections/);
    expect(registry.getArea(AGENT_SECTIONS_AREA)).toHaveLength(0);
  });

  it("refuses an undeclared directive name but admits a declared one", () => {
    const ctx = createUxContext("acme", {
      onDispose: (d) => collected.push(d),
      declared: { areas: [TRANSCRIPT_DIRECTIVE_AREA], directives: ["board"] },
    });
    expect(() =>
      ctx.register({
        id: "d",
        area: TRANSCRIPT_DIRECTIVE_AREA,
        data: { name: "other", render: () => null },
      }),
    ).toThrow(/not declared/);
    ctx.register({
      id: "d",
      area: TRANSCRIPT_DIRECTIVE_AREA,
      data: { name: "board", render: () => null },
    });
    expect(registry.getArea(TRANSCRIPT_DIRECTIVE_AREA)).toHaveLength(1);
  });

  it("leaves a plugin with no declaration ungated (bundled)", () => {
    const ctx = createUxContext("bundled", { onDispose: (d) => collected.push(d) });
    expect(() =>
      ctx.register({ id: "x", area: "anything.at.all", data: {} }),
    ).not.toThrow();
  });

  it("routes send through the installed host", async () => {
    const ctx = createUxContext("acme", {
      onDispose: (d) => collected.push(d),
      listing: "page/acme",
    });
    await ctx.send("hi");
    expect(host.sent).toEqual(["hi"]);
  });

  it("sends as the plugin it was made for, through ctx.send and ctx.shell.send alike", async () => {
    const named = createUxContext("board", { name: "Task Board" });
    await named.send("from ctx");
    await named.shell.send("from shell");
    await createUxContext("unnamed").send("no name");
    expect(host.sent).toEqual(["from ctx", "from shell", "no name"]);
    expect(host.callers).toEqual([
      { id: "board", name: "Task Board" },
      { id: "board", name: "Task Board" },
      { id: "unnamed", name: "unnamed" },
    ]);
  });

  it("offers no raw bridge verb: the host's names are the whole surface", () => {
    const ctx = createUxContext("acme", { onDispose: (d) => collected.push(d) });
    expect("bridge" in ctx).toBe(false);
    expect(Object.keys(ctx).sort()).toEqual(
      [
        "addEventListener",
        "data",
        "notify",
        "onDispose",
        "onEvent",
        "os",
        "pluginId",
        "register",
        "registerMany",
        "send",
        "setInterval",
        "setTimeout",
        "shell",
        "source",
        "storage",
      ].sort(),
    );
  });

  it("admits only a snake_case plugin id, as a pack name", () => {
    const plugin = (id: unknown) => ({ id, register() {} });
    for (const ok of ["a", "hello", "focus_timer", "b2", "x".repeat(64)]) {
      expect(isGentsUxPlugin(plugin(ok)), ok).toBe(true);
    }
    for (const bad of [
      "",
      "Hello",
      "a.b",
      "a:b",
      "a/b",
      "a b",
      "-a",
      "_a",
      "1a",
      "x".repeat(65),
      "decisions.v1",
      "../x",
      1,
      null,
    ]) {
      expect(isGentsUxPlugin(plugin(bad)), String(bad)).toBe(false);
    }
  });

  it("refuses a contribution id that could not be a route segment", () => {
    const ctx = createUxContext("acme", { onDispose: (d) => collected.push(d) });
    const data = { group: "g", label: "l", render: () => null };
    for (const bad of ["", "a/b", "a?b", "a#b", "a:b", "a b", "\t"]) {
      expect(
        () => ctx.register({ id: bad, area: AGENT_SECTIONS_AREA, data }),
        JSON.stringify(bad),
      ).toThrow("one segment");
    }
    expect(registry.getArea(AGENT_SECTIONS_AREA)).toHaveLength(0);
    ctx.register({ id: "page-2.v1", area: AGENT_SECTIONS_AREA, data });
    expect(registry.getArea(AGENT_SECTIONS_AREA).map((c) => c.id)).toEqual([
      "acme:page-2.v1",
    ]);
  });

  it("gives a directive name one owner: order and reload cannot move it", () => {
    const first = createUxContext("first", { onDispose: (d) => collected.push(d) });
    const second = createUxContext("second", { onDispose: (d) => collected.push(d) });
    const claim = (ctx: ReturnType<typeof createUxContext>, order?: number) =>
      ctx.register({
        id: "d",
        area: TRANSCRIPT_DIRECTIVE_AREA,
        order,
        data: { name: "dup", render: () => ctx.pluginId },
      });
    const resolved = () =>
      resolveDirective("dup")?.render({ attrs: {}, source: "", streaming: false });

    const release = claim(first);
    expect(() => claim(second, -1)).toThrow(
      'directive "dup" is already claimed by plugin:first',
    );
    expect(resolved()).toBe("first");

    /* a reload of the owner (dispose, register again) keeps it */
    release();
    expect(resolveDirective("dup")).toBeNull();
    const again = claim(first);
    expect(() => claim(second, -1)).toThrow("already claimed");
    expect(resolved()).toBe("first");

    /* once the owner is gone, the next claim takes the name */
    again();
    claim(second);
    expect(resolved()).toBe("second");
    expect(() => claim(first)).toThrow("already claimed by plugin:second");
  });

  it("serves the payload it checked, not the plugin's object afterwards", () => {
    const ctx = createUxContext("acme", {
      onDispose: (d) => collected.push(d),
      declared: { areas: [TRANSCRIPT_DIRECTIVE_AREA], directives: ["ok"] },
    });
    const data = { name: "ok", render: () => "ok" };
    ctx.register({ id: "d", area: TRANSCRIPT_DIRECTIVE_AREA, data });
    expect(() => {
      data.name = "undeclared";
    }).not.toThrow();
    expect(resolveDirective("undeclared")).toBeNull();
    expect(
      resolveDirective("ok")?.render({ attrs: {}, source: "", streaming: false }),
    ).toBe("ok");
    const served = registry.getArea(TRANSCRIPT_DIRECTIVE_AREA)[0]!.data as {
      name: string;
    };
    expect(Object.isFrozen(served)).toBe(true);
  });

  it("scopes storage under gents.ux.<id>", () => {
    const ctx = createUxContext("acme", { onDispose: (d) => collected.push(d) });
    ctx.storage.set("k", { v: 1 });
    expect(window.localStorage.getItem("gents.ux.acme.k")).toBe('{"v":1}');
    expect(ctx.storage.get("k", null)).toEqual({ v: 1 });
    ctx.storage.remove("k");
    expect(ctx.storage.get("k", "gone")).toBe("gone");
  });

  it("isolates a throwing event listener from the others", () => {
    const ctx = createUxContext("acme", { onDispose: (d) => collected.push(d) });
    const bad = vi.fn(() => {
      throw new Error("boom");
    });
    const good = vi.fn();
    ctx.onEvent("*", bad);
    ctx.onEvent("client-updated", good);
    const err = vi.spyOn(console, "error").mockImplementation(() => {});
    emitUxEvent({ type: "client-updated", payload: 1 });
    expect(good).toHaveBeenCalledTimes(1);
    err.mockRestore();
  });
});

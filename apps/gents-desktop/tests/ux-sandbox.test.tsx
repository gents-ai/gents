/* A plugin behind its frame, end to end over the in-process transport: what
   it registers lands in the shell's registry as data the shell draws, its
   pages draw in the frame, every verb it calls is answered under its own
   context, and a deactivation takes the frame with it. */
import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { isUxPluginLive } from "@/contrib/activate";
import {
  loadRuntimeUxPlugin,
  retireRuntimeUxPlugin,
  sandboxHostOf,
} from "@/contrib/loader";
import { navItems, navRowState } from "@/app/navRegistry";
import { installUxHost, type UxHost, type UxDataWatchEvent } from "@/contrib/plugin";
import {
  resetUxPluginStore,
  setUxPluginEnabled,
  uxPluginRecords,
} from "@/contrib/plugins-store";
import { registry } from "@/contrib/registry";
import { Slot } from "@/contrib/react/slot";
import {
  AGENT_SECTIONS_AREA,
  NAV_AREA,
  PLUGIN_PAGE_AREA,
  SESSION_HEADER_ACTIONS_AREA,
  TRANSCRIPT_DIRECTIVE_AREA,
  type TranscriptDirectiveContribution,
} from "@/contrib/types";
import {
  frameMount,
  frames,
  installInProcessSandbox,
  settle,
  uninstallInProcessSandbox,
} from "./sandbox-fixture";

const calls: Array<{ verb: string; args: unknown[] }> = [];
const host: UxHost = {
  shell: {
    route: () => ({ name: "sessions" }),
    navigate: (route) => void calls.push({ verb: "navigate", args: [route] }),
    deployments: () => [{ nodeDid: "did:key:a" } as never],
    selectedDeployment: () => ({ nodeDid: "did:key:a" }) as never,
    selectedSessionId: () => "s1",
    send: async (content) => void calls.push({ verb: "send", args: [content] }),
  },
  plugin: async (listing, name, input) => {
    calls.push({ verb: "plugin", args: [listing, name, input] });
    return { echoed: input };
  },
  data: {
    call: async (listing, nodeDid, surface, tool, args) => {
      calls.push({ verb: "data.call", args: [listing, nodeDid, surface, tool, args] });
      return { kind: "query", output: { rows: [{ title: "a task" }] } };
    },
    surfaces: async (listing, nodeDid) => {
      calls.push({ verb: "data.surfaces", args: [listing, nodeDid] });
      return [];
    },
  },
  os: {
    openExternal: async () => true,
    revealPath: async () => true,
    pickDirectory: async () => "/picked",
  },
};

const plugin = `
import { AGENT_SECTIONS_AREA, Button, NAV_AREA, PLUGIN_PAGE_AREA, SESSION_HEADER_ACTIONS_AREA, TRANSCRIPT_DIRECTIVE_AREA, toast } from '@gents/ux-sdk'
import { useState } from 'react'
import { jsx, jsxs } from 'react/jsx-runtime'

function Page({ ctx }) {
  const [draft, setDraft] = useState('')
  const [rows, setRows] = useState(null)
  return jsxs('div', { children: [
    jsx('input', { 'data-testid': 'draft', value: draft, onChange: (e) => setDraft(e.target.value) }),
    jsx('button', { 'data-testid': 'load', onClick: () => ctx.data.call('board', 'list_tasks', { limit: 5 }).then((r) => setRows(r.output.rows)) }),
    jsx('button', { 'data-testid': 'call', onClick: () => ctx.plugin('store', { action: 'list' }) }),
    jsx('button', { 'data-testid': 'toast', onClick: () => toast.success('saved') }),
    jsx('button', { 'data-testid': 'remember', onClick: () => ctx.storage.set('seen', 3) }),
    jsx('p', { 'data-testid': 'rows', children: rows ? rows.map((r) => r.title).join(',') : 'none' }),
  ] })
}

function Settings({ nodeDid }) {
  return jsx('p', { 'data-testid': 'settings', children: 'settings for ' + nodeDid })
}

export default {
  id: 'board',
  name: 'Board',
  register(ctx) {
    let clicks = 0
    ctx.registerMany([
      { id: 'nav', area: NAV_AREA, data: { id: 'board:nav', label: 'Board', icon: 'kanban', to: { name: 'plugin', pluginId: 'board' }, placement: 'footer', order: 7 } },
      { id: 'page', area: PLUGIN_PAGE_AREA, render: () => jsx(Page, { ctx }) },
      { id: 'settings', area: AGENT_SECTIONS_AREA, data: { group: 'Packs', label: 'Board', icon: 'kanban', render: (props) => jsx(Settings, props) } },
      { id: 'header', area: SESSION_HEADER_ACTIONS_AREA, data: { label: 'Open board', icon: 'kanban', onClick: () => { clicks += 1; ctx.shell.navigate({ name: 'plugin', pluginId: 'board' }) } } },
      { id: 'chip', area: TRANSCRIPT_DIRECTIVE_AREA, data: { name: 'board', label: 'Board · task #{id}', onClick: (attrs) => ctx.storage.set('highlight', attrs.id) } },
    ])
  },
}
`;

const load = (source = plugin, extra: Record<string, unknown> = {}) =>
  loadRuntimeUxPlugin(
    { source },
    {
      origin: "acme/kit/board",
      expectId: "board",
      door: "pack",
      file: "/packs/acme/kit/ux/board/plugin.js",
      listing: "acme/kit/board",
      declared: {
        areas: [
          NAV_AREA,
          PLUGIN_PAGE_AREA,
          AGENT_SECTIONS_AREA,
          SESSION_HEADER_ACTIONS_AREA,
          TRANSCRIPT_DIRECTIVE_AREA,
        ],
        directives: ["board"],
      },
      ...extra,
    },
  );

beforeEach(() => {
  installUxHost(host);
  resetUxPluginStore();
  installInProcessSandbox();
  calls.length = 0;
  vi.spyOn(console, "error").mockImplementation(() => {});
});
afterEach(() => {
  for (const id of Object.keys(uxPluginRecords())) retireRuntimeUxPlugin(id);
  uninstallInProcessSandbox();
  vi.restoreAllMocks();
});

describe("a plugin in its frame", () => {
  it("cancels the frame watch when the selected node changes", async () => {
    const previous = host.shell.selectedDeployment;
    let node = "did:key:a";
    let changed = () => {};
    host.shell.selectedDeployment = () => ({ nodeDid: node }) as never;
    host.onShellChange = (listener) => {
      changed = listener;
      return () => {};
    };
    const stop = vi.fn();
    host.data!.watch = async () => stop;
    const source = `export default { id: 'board', async register(ctx) {
      ctx.onEvent('shell-changed', event => ctx.storage.set('node', event.payload.nodeDid))
      await ctx.data.watch('board', 'list_tasks', {}, () => {})
    } }`;
    try {
      expect(await load(source)).toBe("board");
      await settle();
      node = "did:key:b";
      changed();
      await settle();
      expect(stop).toHaveBeenCalledOnce();
      expect(window.localStorage.getItem("gents.ux.board.node")).toBe('"did:key:b"');
    } finally {
      host.shell.selectedDeployment = previous;
      delete host.onShellChange;
      delete host.data!.watch;
    }
  });
  it("keeps the frame watch while the selection is briefly empty or unchanged", async () => {
    const previous = host.shell.selectedDeployment;
    host.shell.selectedDeployment = () => ({ nodeDid: "did:key:a" }) as never;
    const stop = vi.fn();
    const watch = vi.fn(async () => stop);
    host.data!.watch = watch;
    const source = `export default { id: 'board', async register(ctx) {
      let heard = 0
      ctx.onEvent('shell-changed', () => ctx.storage.set('heard', ++heard))
      await ctx.data.watch('board', 'list_tasks', {}, () => {})
    } }`;
    /* what the shell tells each frame when it changes */
    const shellChanged = (nodeDid: string | null) => {
      const shell = {
        route: {},
        deployments: [],
        selectedDeployment: nodeDid ? { nodeDid } : null,
        selectedSessionId: null,
      } as never;
      const frame = sandboxHostOf("board")!;
      frame.selectionChanged(shell);
      frame.post({ t: "shell", shell });
    };
    try {
      expect(await load(source)).toBe("board");
      await settle();
      /* a rebuild: the same node, then no node for a moment, then the node */
      shellChanged("did:key:a");
      shellChanged(null);
      shellChanged("did:key:a");
      await settle();
      expect(stop).not.toHaveBeenCalled();
      expect(watch).toHaveBeenCalledOnce();
      expect(window.localStorage.getItem("gents.ux.board.heard")).toBeNull();
      /* another node still closes it, and the page hears of it once */
      shellChanged("did:key:b");
      await settle();
      expect(stop).toHaveBeenCalledOnce();
      expect(window.localStorage.getItem("gents.ux.board.heard")).toBe("1");
    } finally {
      host.shell.selectedDeployment = previous;
      delete host.data!.watch;
    }
  });
  it("closes a watch on a node no longer kept, even while nothing is selected", async () => {
    const previous = host.shell.selectedDeployment;
    host.shell.selectedDeployment = () => ({ nodeDid: "did:key:a" }) as never;
    const stop = vi.fn();
    host.data!.watch = vi.fn(async () => stop);
    const source = `export default { id: 'board', async register(ctx) {
      let heard = 0
      ctx.onEvent('shell-changed', () => ctx.storage.set('heard', ++heard))
      await ctx.data.watch('board', 'list_tasks', {}, () => {})
    } }`;
    /* the last node removed: nothing is selected, and then it is not kept */
    const shellChanged = (knownNodes: readonly string[] | null) => {
      const shell = {
        route: {},
        deployments: [],
        selectedDeployment: null,
        selectedSessionId: null,
      } as never;
      const frame = sandboxHostOf("board")!;
      frame.selectionChanged(shell, knownNodes);
      frame.post({ t: "shell", shell });
    };
    try {
      expect(await load(source)).toBe("board");
      await settle();
      /* still kept, or the kept nodes not read yet: a gap, not a removal */
      shellChanged(["did:key:a"]);
      shellChanged(null);
      await settle();
      expect(stop).not.toHaveBeenCalled();
      shellChanged([]);
      await settle();
      expect(stop).toHaveBeenCalledOnce();
      expect(window.localStorage.getItem("gents.ux.board.heard")).toBeNull();
    } finally {
      host.shell.selectedDeployment = previous;
      delete host.data!.watch;
    }
  });
  it("cancels a watch that finishes starting after its frame is disposed", async () => {
    let resolveStart: ((stop: () => void) => void) | undefined;
    const stop = vi.fn();
    host.data!.watch = () =>
      new Promise((resolve) => {
        resolveStart = resolve;
      });
    const source = `export default { id: 'board', register(ctx) {
      void ctx.data.watch('board', 'list_tasks', {}, () => {}).catch(() => {})
    } }`;
    try {
      expect(await load(source)).toBe("board");
      await settle();
      expect(resolveStart).toBeDefined();
      retireRuntimeUxPlugin("board");
      resolveStart!(stop);
      await settle();
      expect(stop).toHaveBeenCalledOnce();
    } finally {
      delete host.data!.watch;
    }
  });
  it("delivers query watches only to their frame and cancels on node changes and disposal", async () => {
    const listeners = new Map<string, (event: UxDataWatchEvent) => void>();
    const stops = new Map<string, ReturnType<typeof vi.fn>>();
    host.data!.watch = async (listing, _node, _surface, _tool, _args, listener) => {
      listeners.set(listing, listener);
      const stop = vi.fn();
      stops.set(listing, stop);
      return stop;
    };
    const source = (id: string) => `export default { id: '${id}', async register(ctx) {
      await ctx.data.watch('board', 'list_tasks', {}, event => { if (event.kind === 'snapshot') ctx.storage.set('value', event.value.output); else ctx.storage.set('error', event.message) })
    } }`;
    try {
      expect(await load(source("board"))).toBe("board");
      expect(
        await loadRuntimeUxPlugin(
          { source: source("other") },
          {
            origin: "acme/kit/other",
            expectId: "other",
            door: "pack",
            file: "/other",
            listing: "acme/kit/other",
            declared: { areas: [], directives: [] },
          },
        ),
      ).toBe("other");
      await settle();
      listeners.get("acme/kit/board")!({
        kind: "snapshot",
        value: { kind: "query", output: "board-only" },
      });
      await settle();
      expect(window.localStorage.getItem("gents.ux.board.value")).toBe('"board-only"');
      expect(window.localStorage.getItem("gents.ux.other.value")).toBeNull();
      sandboxHostOf("board")!.selectionChanged({
        route: {},
        deployments: [],
        selectedDeployment: { nodeDid: "did:key:b" },
        selectedSessionId: null,
      });
      expect(stops.get("acme/kit/board")).toHaveBeenCalledOnce();
      listeners.get("acme/kit/board")!({
        kind: "snapshot",
        value: { kind: "query", output: "stale" },
      });
      await settle();
      expect(window.localStorage.getItem("gents.ux.board.value")).toBe('"board-only"');
      listeners.get("acme/kit/other")!({ kind: "error", message: "Unavailable" });
      await settle();
      expect(window.localStorage.getItem("gents.ux.other.error")).toBe('"Unavailable"');
      expect(stops.get("acme/kit/other")).toHaveBeenCalledOnce();
      retireRuntimeUxPlugin("other");
      expect(stops.get("acme/kit/other")).toHaveBeenCalledOnce();
    } finally {
      delete host.data!.watch;
    }
  });

  it("refuses a frame data call when its expected runtime is no longer selected", async () => {
    const source = `
import { PLUGIN_PAGE_AREA } from '@gents/ux-sdk'
import { useState } from 'react'
import { jsx, jsxs } from 'react/jsx-runtime'
function Page({ctx}) {
  const [error, setError] = useState('')
  return jsxs('div', {children: [
    jsx('button', { 'data-testid': 'save', onClick: () => ctx.data.call('board', 'move_task', {}, 'did:key:a').catch(e => setError(e.message)) }),
    jsx('p', { 'data-testid': 'error', children: error })
  ]})
}
export default { id: 'board', register(ctx) { ctx.register({ id: 'page', area: PLUGIN_PAGE_AREA, render: () => jsx(Page, {ctx}) }) } }`;
    expect(await load(source)).toBe("board");
    await settle();
    const page = registry.getArea(PLUGIN_PAGE_AREA)[0]!;
    render(<>{page.render!()}</>);
    await settle();
    vi.spyOn(host.shell, "selectedDeployment").mockReturnValue({
      nodeDid: "did:key:b",
    } as never);
    const mount = frameMount("acme/kit/board")!;
    fireEvent.click(mount.querySelector("[data-testid=save]")!);
    await settle();
    expect(mount.querySelector("[data-testid=error]")).toHaveTextContent(
      "app’s data node changed",
    );
    expect(calls.filter((call) => call.verb === "data.call")).toHaveLength(0);
  });
  it("registers shell-drawn rows as data, and the shell draws them", async () => {
    expect(await load()).toBe("board");
    await settle();
    expect(uxPluginRecords().board?.status).toBe("loaded");
    expect(isUxPluginLive("board")).toBe(true);

    /* the nav row: a route and an icon name became a row the rail reads */
    const row = navItems().find((i) => i.id === "board:nav");
    expect(row?.label).toBe("Board");
    const state = navRowState(
      row!,
      { name: "plugin", pluginId: "board" },
      {
        mailboxCount: 0,
        selectedNodeDid: "did:key:a",
      },
    );
    expect(state.to).toEqual({ name: "plugin", pluginId: "board" });
    expect(state.active).toBe(true);

    /* the header action: a button the shell draws; the click runs in the frame */
    render(<Slot area={SESSION_HEADER_ACTIONS_AREA} />);
    fireEvent.click(screen.getByTestId("ux-header-action"));
    await settle();
    expect(calls).toContainEqual({
      verb: "navigate",
      args: [{ name: "plugin", pluginId: "board" }],
    });

    /* the directive chip: a label template over the model's attributes */
    const chip = registry.getArea(TRANSCRIPT_DIRECTIVE_AREA)[0]!
      .data as TranscriptDirectiveContribution;
    expect(chip.name).toBe("board");
    render(
      <>
        {chip.render({ attrs: { id: "3" }, source: "::board{id=3}", streaming: false })}
      </>,
    );
    expect(screen.getByTestId("ux-directive-chip")).toHaveTextContent(
      "Board · task #3",
    );
    fireEvent.click(screen.getByTestId("ux-directive-chip"));
    await settle();
    expect(window.localStorage.getItem("gents.ux.board.highlight")).toBe('"3"');
  });

  it("draws a page in the frame, keeps its state across the shell's re-renders, and answers its verbs under its own context", async () => {
    await load();
    await settle();
    const page = registry.getArea(PLUGIN_PAGE_AREA)[0]!;
    const view = render(<>{page.render!()}</>);
    await settle();
    const mount = frameMount("acme/kit/board")!;
    expect(mount.querySelector("[data-testid=draft]")).not.toBeNull();

    /* a draft survives a re-render of the shell around the viewport */
    fireEvent.change(mount.querySelector("[data-testid=draft]")!, {
      target: { value: "half" },
    });
    view.rerender(<>{page.render!()}</>);
    await settle();
    expect((mount.querySelector("[data-testid=draft]") as HTMLInputElement).value).toBe(
      "half",
    );

    /* the data verb: the host fills the listing and the selected node */
    fireEvent.click(mount.querySelector("[data-testid=load]")!);
    await settle();
    expect(calls).toContainEqual({
      verb: "data.call",
      args: ["acme/kit/board", "did:key:a", "board", "list_tasks", { limit: 5 }],
    });
    expect(mount.querySelector("[data-testid=rows]")).toHaveTextContent("a task");

    /* the pack verb: the listing is the host's, never the message's */
    fireEvent.click(mount.querySelector("[data-testid=call]")!);
    await settle();
    expect(calls).toContainEqual({
      verb: "plugin",
      args: ["acme/kit/board", "store", { action: "list" }],
    });

    /* storage writes land in the shell's storage under the plugin's namespace */
    fireEvent.click(mount.querySelector("[data-testid=remember]")!);
    await settle();
    expect(window.localStorage.getItem("gents.ux.board.seen")).toBe("3");

    /* unmounting the viewport hides the surface; the frame stays */
    view.unmount();
    await settle();
    expect(frames.get("acme/kit/board")?.runtime.shown()).toEqual([]);
    expect(mount.querySelector("[data-testid=draft]")).toBeNull();
  });

  it("draws an agent section with the route's node as props", async () => {
    await load();
    await settle();
    const section = registry.getArea(AGENT_SECTIONS_AREA)[0]!.data as {
      group: string;
      label: string;
      render: (p: { nodeDid: string }) => React.ReactNode;
    };
    expect(section.group).toBe("Packs");
    render(<>{section.render({ nodeDid: "did:key:z" })}</>);
    await settle();
    expect(
      frameMount("acme/kit/board")!.querySelector("[data-testid=settings]"),
    ).toHaveTextContent("settings for did:key:z");
  });

  it("takes the frame down with the deactivation and builds a new one on enable", async () => {
    await load();
    await settle();
    expect(frames.has("acme/kit/board")).toBe(true);
    await setUxPluginEnabled("board", false);
    await settle();
    expect(frames.has("acme/kit/board")).toBe(false);
    expect(registry.getArea(NAV_AREA)).toEqual([]);
    expect(uxPluginRecords().board?.status).toBe("disabled");

    await setUxPluginEnabled("board", true);
    await settle();
    expect(frames.has("acme/kit/board")).toBe(true);
    expect(registry.getArea(NAV_AREA).map((c) => c.id)).toEqual(["board:nav"]);
    expect(sandboxHostOf("board")?.live).toBe(true);
  });

  it("fails the plugin on an undeclared area, with nothing left registered and no frame", async () => {
    await load(plugin, {
      declared: { areas: [NAV_AREA, PLUGIN_PAGE_AREA], directives: [] },
    });
    await settle();
    expect(uxPluginRecords().board?.status).toBe("error");
    expect(uxPluginRecords().board?.error).toContain(AGENT_SECTIONS_AREA);
    expect(registry.getArea(NAV_AREA)).toEqual([]);
    expect(registry.getArea(AGENT_SECTIONS_AREA)).toEqual([]);
    expect(frames.has("acme/kit/board")).toBe(false);
  });

  it("lands a module that fails, a register that throws and a page that throws on the right row", async () => {
    await load(
      `export default { id: 'board', register() { throw new Error('no thanks') } }`,
    );
    await settle();
    expect(uxPluginRecords().board?.status).toBe("error");
    expect(uxPluginRecords().board?.error).toContain("no thanks");
    expect(frames.has("acme/kit/board")).toBe(false);
    retireRuntimeUxPlugin("board");

    await load(`throw new Error('boom at load')`);
    await settle();
    expect(uxPluginRecords()["acme/kit/board"]?.status).toBe("error");
    expect(uxPluginRecords()["acme/kit/board"]?.error).toContain("boom at load");
    retireRuntimeUxPlugin("acme/kit/board");

    await load(`
      import { PLUGIN_PAGE_AREA } from '@gents/ux-sdk'
      export default { id: 'board', register(ctx) {
        ctx.register({ id: 'page', area: PLUGIN_PAGE_AREA, render: () => { throw new Error('render failed') } }) } }`);
    await settle();
    const page = registry.getArea(PLUGIN_PAGE_AREA)[0]!;
    render(<>{page.render!()}</>);
    await settle();
    expect(
      frameMount("acme/kit/board")!.querySelector("[data-testid=frame-surface-error]"),
    ).toHaveTextContent("render failed");
    expect(uxPluginRecords().board?.status).toBe("loaded");
  });

  it("refuses a module whose id is not the listing's", async () => {
    await load(`export default { id: 'other', register() {} }`);
    await settle();
    expect(uxPluginRecords()["acme/kit/board"]?.error).toContain('id "other"');
    expect(frames.size).toBe(0);
  });

  it("drops a pinned pack watch out of live when its installing node disappears and restarts when it returns", async () => {
    const stop = vi.fn();
    const watch = vi.fn(async () => stop);
    host.data!.watch = watch;
    const source = `
      import { PLUGIN_PAGE_AREA, useQuery } from '@gents/ux-sdk'
      import { jsx } from 'react/jsx-runtime'
      function Page({ ctx }) {
        const q = useQuery(ctx, 'board', 'list_tasks', { intervalMs: 0 })
        return jsx('p', { 'data-testid': 'stream-state', children: q.stream })
      }
      export default {
        id: 'board',
        register(ctx) {
          ctx.register({ id: 'page', area: PLUGIN_PAGE_AREA, render: () => jsx(Page, { ctx }) })
        },
      }
    `;
    const shellChanged = (knownNodes: readonly string[]) => {
      const shell = {
        route: {},
        deployments: knownNodes.map((nodeDid) => ({ nodeDid })),
        selectedDeployment: { nodeDid: "did:key:b" },
        selectedSessionId: null,
      } as never;
      const frame = sandboxHostOf("board")!;
      frame.selectionChanged(shell, knownNodes);
      frame.post({ t: "shell", shell });
    };
    try {
      expect(await load(source, { dataNodeDid: "did:key:a" })).toBe("board");
      await settle();
      const page = registry.getArea(PLUGIN_PAGE_AREA)[0]!;
      render(<>{page.render!()}</>);
      await settle();
      expect(watch).toHaveBeenCalledTimes(1);
      expect(
        frameMount("acme/kit/board")!.querySelector("[data-testid=stream-state]"),
      ).toHaveTextContent("live");

      shellChanged(["did:key:b"]);
      await settle();
      expect(stop).toHaveBeenCalledTimes(1);
      expect(
        frameMount("acme/kit/board")!.querySelector("[data-testid=stream-state]"),
      ).toHaveTextContent("unavailable");

      shellChanged(["did:key:a", "did:key:b"]);
      await settle();
      expect(watch).toHaveBeenCalledTimes(2);
      expect(
        frameMount("acme/kit/board")!.querySelector("[data-testid=stream-state]"),
      ).toHaveTextContent("live");
    } finally {
      delete host.data!.watch;
    }
  });
});

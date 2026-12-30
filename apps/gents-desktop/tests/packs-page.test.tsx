import {
  cleanup,
  act,
  fireEvent,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DeploymentView, InstalledPack } from "@source-inc/gents-desktop-client";
import {
  publishUxPlugin,
  resetUxPluginStore,
  uxDecisions,
  uxPluginRecords,
} from "@/ui/contrib/plugins-store";
import { registry } from "@/ui/contrib/registry";
import { PLUGIN_PAGE_AREA } from "@/ui/contrib/types";
import { parseRoute, pathFor } from "@/ui/lib/router";
import { resetPreferences } from "@/ui/preferences";
import { PacksScreen } from "@/ui/screens/PacksScreen";
import { openSearch, SearchPalette } from "@/ui/screens/SearchPalette";
import {
  byAttention,
  partLabel,
  partsOf,
  resetInstalledPacks,
  statusOf,
  sourceOf,
  publisherBadge,
  resourceTree,
  nodeLinks,
  rememberPacksQuery,
  rememberPacksView,
  rememberPacksAuthor,
  showPublisher,
  publisherOf,
} from "@/ui/screens/packs/model";
import { resetDefaultPacks } from "@/ui/screens/packs/useDefaultPacks";
import { bareOriginCount, packSettings } from "@/ui/screens/agent/packContents";
import { renderIn, testApp } from "./app-fixture";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";
import { deferred } from "./deferred";

const windows = vi.hoisted(() => ({ can: false, opened: [] as string[] }));
vi.mock("@/ui/screens/PluginPageScreen", async (original) => ({
  ...(await original<typeof import("@/ui/screens/PluginPageScreen")>()),
  canOpenPageWindows: () => windows.can,
  openPageWindow: (pluginId: string) => void windows.opened.push(pluginId),
}));
vi.mock("sonner", () => ({
  toast: Object.assign(vi.fn(), { error: vi.fn(), success: vi.fn() }),
}));

const RESEARCH = "demo/research";
const tag = ["gents:pack:demo/research"];
const node: DeploymentView = {
  ...deployment,
  agents: [
    ...deployment.agents,
    { ...deployment.agents[0]!, agentDid: "r1", tags: tag },
    { ...deployment.agents[0]!, agentDid: "r2", tags: tag },
  ],
  skills: deployment.skills.map((s) => ({ ...s, tags: tag })),
};
const research: InstalledPack = {
  pack: RESEARCH,
  installed: "1.0.0",
  latest: "1.1.0",
  outdated: true,
  error: null,
};

let undo: (() => void) | null = null;
function plugins() {
  publishUxPlugin(
    {
      id: "demo.board",
      name: "Board",
      door: "document",
      pack: RESEARCH,
      status: "loaded",
    },
    { activate: vi.fn(), deactivate: vi.fn() },
  );
  undo = registry.register({
    id: "demo.board:page",
    area: PLUGIN_PAGE_AREA,
    source: "plugin:demo.board",
    title: "Board",
    render: () => null,
  });
}

beforeEach(() => {
  resetInstalledPacks();
  resetDefaultPacks();
});
afterEach(() => {
  undo?.();
  undo = null;
  resetUxPluginStore();
  resetPreferences();
});

function show(item?: string, api: Record<string, unknown> = {}) {
  rememberPacksView("installed");
  rememberPacksQuery("");
  rememberPacksAuthor(null);
  plugins();
  const app = testApp({
    api: {
      listInstalledPacks: async () => ({ packs: [research] }),
      listDefaultPacks: async () => ({ packs: [] }),
      packInfo: async () => ({
        description: "Searches the web and writes a cited summary.",
        latest: "1.1.0",
        versions: [
          { version: "1.0.0", published_at: "2026-10-01T00:00:00Z" },
          { version: "1.1.0", published_at: "2026-11-01T00:00:00Z" },
        ],
      }),
      searchPacks: async () => ({
        packs: [
          { namespace: "demo", name: "research", description: "Research" },
          {
            namespace: "acme",
            name: "docs",
            description: "A documents page",
            latest: "1.0.0",
          },
        ],
        has_more: false,
      }),
      ...api,
    },
    snapshot: { bootstrap, client: { deployments: [node] } },
  });
  renderIn(app, <PacksScreen item={item} />);
  return app;
}

describe("with no packs installed", () => {
  it("leads to the registry", async () => {
    show(undefined, { listInstalledPacks: async () => ({ packs: [] }) });
    const empty = await screen.findByRole("region", { name: "No packs installed yet" });
    fireEvent.click(within(empty).getByRole("button", { name: "Browse the registry" }));
    expect(
      screen.getByRole("tab", { name: /Registry/ }).getAttribute("aria-selected"),
    ).toBe("true");
  });
});

describe("a pack's parts", () => {
  it("groups what a pack added by kind, its plugins' pages last", () => {
    plugins();
    const pages = registry.getArea(PLUGIN_PAGE_AREA);
    expect(partsOf(node, RESEARCH, uxPluginRecords(), pages).map(partLabel)).toEqual([
      "2 agents",
      `${deployment.skills.length} ${deployment.skills.length === 1 ? "skill" : "skills"}`,
      "1 page",
    ]);
  });

  it("names a pack's update as available", () => {
    expect(statusOf(research)).toEqual({ text: "1.0.0 · 1.1.0 available", warn: true });
  });

  it("names a newer version the store holds, after an update the registry has", () => {
    const stored: InstalledPack = {
      ...research,
      latest: "1.0.0",
      outdated: false,
      archive_missing: false,
      available_version: "1.1.0",
      other_stored_versions: [{ version: "1.1.0", digest: "sha256:b" }],
    };
    expect(statusOf(stored)).toEqual({
      text: "1.0.0 installed · 1.1.0 stored",
      warn: false,
    });
    expect(statusOf({ ...stored, latest: "1.2.0", outdated: true })).toEqual({
      text: "1.0.0 · 1.2.0 available",
      warn: true,
    });
    /* the installed version is the newest stored: nothing to say */
    expect(
      statusOf({
        ...stored,
        available_version: "1.0.0",
        other_stored_versions: [{ version: "0.9.0", digest: "sha256:a" }],
      }),
    ).toEqual({ text: "1.0.0", warn: false });
  });

  it("warns of an install whose archive is missing, before anything else", () => {
    expect(statusOf({ ...research, archive_missing: true })).toEqual({
      text: "1.0.0 · archive missing",
      warn: true,
    });
  });
});

describe("a pack installed before origins named its namespace", () => {
  it("counts the documents tagged with its bare name, not its coordinate's", () => {
    const bare: DeploymentView = {
      ...deployment,
      agents: [
        ...deployment.agents,
        { ...deployment.agents[0]!, agentDid: "b1", tags: ["gents:pack:research"] },
      ],
      skills: deployment.skills.map((s) => ({ ...s, tags: ["gents:pack:research"] })),
    };
    expect(bareOriginCount(bare, RESEARCH)).toBe(1 + deployment.skills.length);
    expect(bareOriginCount(node, RESEARCH)).toBe(0);
    expect(bareOriginCount(bare, "demo/other")).toBe(0);
  });
});

describe("the installed list's order", () => {
  it("puts packs with an update first, then sorts by the name the row shows", () => {
    const pack = (name: string, outdated = false): InstalledPack => ({
      pack: name,
      installed: "1.0.0",
      latest: outdated ? "1.1.0" : "1.0.0",
      outdated,
      error: null,
    });
    const order = [
      pack("zed/alpha"),
      pack("demo/tasks", true),
      pack("acme/board"),
      pack("demo/research", true),
    ]
      .sort(byAttention)
      .map((p) => p.pack);
    expect(order).toEqual(["demo/research", "demo/tasks", "zed/alpha", "acme/board"]);
  });
});

describe("what a pack added, as it fits together", () => {
  it("nests the tasks that run an agent and the tools its context gives it", () => {
    const agent = { ...deployment.agents[0]!, agentDid: "a1", contextId: "c1" };
    const fit = {
      ...deployment,
      agents: [agent],
      contexts: [{ node_did: deployment.nodeDid, context_id: "c1", tools_id: "t1" }],
      tasks: [{ ...deployment.tasks[0]!, taskId: "k1", agentDid: "a1" }],
    } as typeof deployment;
    const parts = [
      {
        one: "agent",
        many: "agents",
        count: 1,
        section: "agents",
        items: [{ id: "a1", name: "Worker" }],
      },
      {
        one: "task",
        many: "tasks",
        count: 1,
        section: "tasks",
        items: [{ id: "k1", name: "Run" }],
      },
      {
        one: "tool set",
        many: "tool sets",
        count: 2,
        section: "tools",
        items: [
          { id: "t1", name: "Its tools" },
          { id: "t2", name: "Spare" },
        ],
      },
    ];
    const { tree, other } = resourceTree(parts, [], nodeLinks(fit));
    expect(other).toEqual([]);
    expect(
      tree.map((r) => [r.name, r.children.map((c) => `${c.name} (${c.relation})`)]),
    ).toEqual([
      ["Worker", ["Run (runs it)", "Its tools (it uses)"]],
      ["Spare", []],
    ]);
  });
});

describe("what an installed pack added, its settings under what owns them", () => {
  it("folds contexts and their compaction into agents, and nests targets under their caller", () => {
    const pack = "gents/code_review";
    const tags = ["gents:pack:gents/code_review"];
    const lenses = ["recon", "scan", "verify", "triage"];
    const owner = deployment.nodeDid;
    const fit = {
      ...deployment,
      agents: lenses.map((l) => ({
        ...deployment.agents[0]!,
        agentDid: `review-${l}`,
        displayName: `Review ${l}`,
        contextId: `review-${l}-context`,
        tags,
      })),
      contexts: [
        ...lenses.map((l) => ({
          node_did: owner,
          context_id: `review-${l}-context`,
          tools_id: `review-${l}-tools`,
          compaction_id: "review-compaction",
          tags,
        })),
        { node_did: owner, context_id: "spare-context", tags },
      ],
      compactions: [{ node_did: owner, compaction_id: "review-compaction", tags }],
      tools: [
        ...lenses.map((l) => ({
          node_did: owner,
          tools_id: `review-${l}-tools`,
          display_name: `${l} tools`,
          tags,
        })),
        {
          node_did: owner,
          tools_id: "review-caller",
          display_name: "Review caller",
          agents: { target_ids: lenses.map((l) => `code-review-${l}`) },
          tags,
        },
      ],
      agentTargets: lenses.map((l) => ({
        node_did: owner,
        target_id: `code-review-${l}`,
        target_node_did: owner,
        agent_did: `review-${l}`,
        name: `code-review-${l}`,
        tags,
      })),
      skills: [],
      tasks: [],
    } as typeof deployment;
    const parts = partsOf(fit, pack, {}, []);
    expect(parts.map(partLabel)).toEqual(["4 agents", "5 tool sets"]);
    const { tree, other } = resourceTree(
      parts,
      packSettings(fit, pack),
      nodeLinks(fit),
    );
    expect(tree.map((r) => r.kind)).toEqual([
      "Agent",
      "Agent",
      "Agent",
      "Agent",
      "Tool set",
    ]);
    expect(tree[0]!.children.map((c) => `${c.name} (${c.relation})`)).toEqual([
      "recon tools (it uses)",
    ]);
    expect(
      tree[4]!.children.map((c) => `${c.name}: ${c.kind} · ${c.relation}`),
    ).toEqual(lenses.map((l) => `code-review-${l}: Agent target · calls Review ${l}`));
    expect(other.map((r) => `${r.kind} ${r.id}`)).toEqual([
      "Agent context spare-context",
    ]);
  });
});

describe("who published a pack", () => {
  it("says you, someone by name, or nothing when the registry has no word", () => {
    expect(publisherOf({ owner: "dave" }, "dave")).toEqual({
      name: "dave",
      yours: true,
    });
    expect(publisherOf({ owner: "gents" }, "dave")).toEqual({
      name: "gents",
      yours: false,
    });
    expect(publisherOf({ owner: "gents" }, null)).toEqual({
      name: "gents",
      yours: false,
    });
    expect(publisherOf("unread", "dave")).toBeNull();
    expect(publisherOf({}, "dave")).toBeNull();
    expect(publisherBadge({ owner: "dave" }, "dave")).toBe("Yours");
    expect(publisherBadge({ owner: "gents" }, "dave")).toBe("By gents");
    expect(publisherBadge({ owner: "gents" }, null)).toBeNull();
    expect(publisherBadge("unread", "dave")).toBeNull();
  });

  it("says where an installed pack came from, or nothing when its record predates sources", () => {
    const from = (source: InstalledPack["source"]) => sourceOf({ ...research, source });
    expect(from({ kind: "local", file_name: "research.pack" })).toBe(
      "From research.pack",
    );
    expect(from({ kind: "local", file_name: null })).toBe("From a file");
    expect(from({ kind: "store" })).toBe("From this node's pack store");
    expect(
      from({
        kind: "registry",
        namespace: "demo",
        name: "research",
        version: "1.0.0",
        artifact_digest: "sha256:0",
      }),
    ).toBe("From the registry");
    expect(from(undefined)).toBeNull();
  });
});

describe("the Packs page", () => {
  it("lists the node's packs with their update, then the registry's others when browsing", async () => {
    show();
    expect(screen.getByRole("heading", { name: "Packs" })).toBeInTheDocument();
    const installed = await screen.findByRole("list", { name: "Installed packs" });
    const card = within(installed).getByRole("link", { name: "research" });
    expect(card).toHaveAttribute("href", "/packs/demo%2Fresearch");
    expect(within(installed).getByText(/2 agents/)).toBeInTheDocument();
    expect(
      within(installed).getByRole("button", { name: "Update" }),
    ).toBeInTheDocument();
    expect(screen.queryByRole("list", { name: "Registry packs" })).toBeNull();
    fireEvent.click(screen.getByRole("tab", { name: "Registry" }));
    const registry = await screen.findByRole("list", { name: "Registry packs" });
    expect(await within(registry).findByText("docs")).toBeInTheDocument();
    expect(within(registry).getAllByRole("button", { name: "Install" })).toHaveLength(
      1,
    );
  });

  it("describes each installed pack from the list itself, asking the registry for none", async () => {
    const packInfo = vi.fn(async () => ({ description: "From its own page" }));
    show(undefined, {
      listInstalledPacks: async () => ({
        packs: [
          {
            ...research,
            description: "Searches the web and writes a cited summary.",
            owner: "me",
          },
          { ...research, pack: "acme/notes", outdated: false, owner: "acme" },
        ],
      }),
      readPackAccount: async () => ({ account: { username: "me" } }),
      packInfo,
    });
    const installed = await screen.findByRole("list", { name: "Installed packs" });
    const rows = within(installed).getAllByRole("listitem");
    expect(rows).toHaveLength(2);
    expect(
      within(rows[0]!).getByText("Searches the web and writes a cited summary."),
    ).toBeInTheDocument();
    expect(await within(rows[0]!).findByText("Yours")).toBeInTheDocument();
    expect(within(rows[1]!).getByText("By acme")).toBeInTheDocument();
    expect(within(rows[1]!).queryByText("Yours")).toBeNull();
    await act(async () => {});
    expect(packInfo).not.toHaveBeenCalled();
  });

  it("updates outdated packs sequentially and reloads the inventory once", async () => {
    const first = deferred();
    const second = deferred();
    const refresh = deferred<{ packs: InstalledPack[] }>();
    const packs = [
      research,
      { ...research, pack: "acme/notes" },
      { ...research, pack: "acme/current", latest: "1.0.0", outdated: false },
    ];
    const listInstalledPacks = vi
      .fn(() => refresh.promise)
      .mockResolvedValueOnce({ packs });
    const updatePack = vi
      .fn()
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    show(undefined, { listInstalledPacks, updatePack });
    const batch = await screen.findByRole("button", { name: "Update all" });
    fireEvent.click(batch);

    expect(updatePack.mock.calls).toEqual([[RESEARCH, "refuse"]]);
    expect(batch).toBeDisabled();
    await act(async () => first.resolve());
    expect(updatePack.mock.calls).toEqual([
      [RESEARCH, "refuse"],
      ["acme/notes", "refuse"],
    ]);
    expect(listInstalledPacks).toHaveBeenCalledTimes(1);
    expect(batch).toBeDisabled();

    await act(async () => second.reject(new Error("Could not update notes")));
    expect(listInstalledPacks).toHaveBeenCalledTimes(2);
    expect(batch).toBeDisabled();
    await act(async () =>
      refresh.resolve({
        packs: [
          { ...research, installed: "1.1.0", outdated: false },
          ...packs.slice(1),
        ],
      }),
    );
    expect(batch).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Update" })).toBeEnabled();
  });

  it("says a registry pack has no version yet, in place of Install", async () => {
    show(undefined, {
      searchPacks: async () => ({
        packs: [{ namespace: "acme", name: "draft" }],
        has_more: false,
      }),
    });
    fireEvent.click(await screen.findByRole("tab", { name: "Registry" }));
    const registry = await screen.findByRole("list", { name: "Registry packs" });
    expect(await within(registry).findByText("No version")).toBeInTheDocument();
    expect(within(registry).queryByRole("button", { name: "Install" })).toBeNull();
  });

  it("names the list each tab shows as that tab's panel", async () => {
    show();
    for (const name of ["Installed", "Registry"]) {
      const tab = await screen.findByRole("tab", { name: new RegExp(`^${name}`) });
      fireEvent.click(tab);
      await waitFor(() => expect(tab).toHaveAttribute("aria-selected", "true"));
      const panel = document.getElementById(tab.getAttribute("aria-controls") ?? "");
      expect(panel).toHaveAttribute("role", "tabpanel");
      expect(panel).toHaveAttribute("aria-labelledby", tab.id);
    }
  });

  it("returns to the list and search it left, while the app runs", async () => {
    const app = show();
    fireEvent.click(await screen.findByRole("tab", { name: "Registry" }));
    fireEvent.change(screen.getByRole("textbox", { name: "Search packs" }), {
      target: { value: "doc" },
    });
    cleanup();
    renderIn(app, <PacksScreen />);
    expect(screen.getByRole("tab", { name: "Registry" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    expect(screen.getByRole("textbox", { name: "Search packs" })).toHaveValue("doc");
  });

  it("shows every author's packs until one is chosen from the Author menu", async () => {
    const user = userEvent.setup();
    show();
    await user.click(await screen.findByRole("tab", { name: "Registry" }));
    const registry = await screen.findByRole("list", { name: "Registry packs" });
    expect(await within(registry).findByText("research")).toBeInTheDocument();
    expect(within(registry).getByText("docs")).toBeInTheDocument();
    const menu = screen.getByRole("combobox", { name: "Author" });
    expect(menu).toHaveTextContent("All authors");
    await user.click(menu);
    expect(
      (await screen.findAllByRole("option")).map((option) => option.textContent),
    ).toEqual(["All authors", "acme", "demo"]);
    await user.click(screen.getByRole("option", { name: "acme" }));
    expect(screen.getByRole("combobox", { name: "Author" })).toHaveTextContent("acme");
    await waitFor(() => expect(within(registry).queryByText("research")).toBeNull());
    expect(within(registry).getByText("docs")).toBeInTheDocument();
  });

  it("narrows the registry to one publisher's packs, until All authors is chosen", async () => {
    const user = userEvent.setup();
    show();
    act(() => showPublisher("acme"));
    const registry = await screen.findByRole("list", { name: "Registry packs" });
    expect(await within(registry).findByText("docs")).toBeInTheDocument();
    expect(within(registry).queryByText("research")).toBeNull();
    expect(screen.queryByRole("button", { name: /not only acme/ })).toBeNull();
    const menu = screen.getByRole("combobox", { name: "Author" });
    expect(menu).toHaveTextContent("acme");
    await user.click(menu);
    await user.click(await screen.findByRole("option", { name: "All authors" }));
    expect(await within(registry).findByText("research")).toBeInTheDocument();
    expect(screen.getByRole("combobox", { name: "Author" })).toHaveTextContent(
      "All authors",
    );
  });

  it("offers a pack's actions from its row's menu", async () => {
    show();
    const installed = await screen.findByRole("list", { name: "Installed packs" });
    await act(async () => {
      fireEvent.click(
        within(installed).getByRole("button", { name: `More for ${RESEARCH}` }),
      );
    });
    expect(
      (await screen.findAllByRole("menuitem")).map((item) => item.textContent),
    ).toEqual(["Open", "Update", "Remove"]);
  });

  it("points a search of your packs at the registry's matches", async () => {
    show();
    await screen.findByRole("list", { name: "Installed packs" });
    fireEvent.change(screen.getByRole("textbox", { name: "Search packs" }), {
      target: { value: "doc" },
    });
    expect(screen.queryByRole("list", { name: "Registry packs" })).toBeNull();
    fireEvent.click(
      await screen.findByRole("button", { name: /1 more in the registry/ }),
    );
    const registry = await screen.findByRole("list", { name: "Registry packs" });
    expect(await within(registry).findByText("docs")).toBeInTheDocument();
    expect(screen.getByRole("tab", { name: "Registry" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
  });

  it("opens a pack on its own page: what it adds, its pages, its plugins and versions", async () => {
    show(RESEARCH);
    expect(
      await screen.findByRole("heading", { name: "research" }),
    ).toBeInTheDocument();
    const adds = await screen.findByRole("region", { name: "What it adds" });
    expect(within(adds).getByText(/2 agents/)).toBeInTheDocument();
    const agents = within(adds)
      .getAllByRole("link")
      .map((link) => link.getAttribute("href"))
      .filter((href) => href?.includes("/agents/r"));
    expect(agents).toEqual([
      `/agents/${encodeURIComponent(node.nodeDid)}/agents/r1`,
      `/agents/${encodeURIComponent(node.nodeDid)}/agents/r2`,
    ]);
    const pages = screen.getByRole("region", { name: "Pages" });
    expect(within(pages).getByRole("link", { name: "Board" })).toHaveAttribute(
      "href",
      "/plugins/demo.board",
    );
    expect(
      screen.getByRole("region", { name: "Interface plugins" }),
    ).toBeInTheDocument();
    const versions = await screen.findByRole("region", { name: "Versions" });
    expect(within(versions).getByText(/Installed/)).toBeInTheDocument();
    expect(within(versions).getByText(/Latest/)).toBeInTheDocument();
  });

  it("lists the versions the node's store holds beside the installed one, each with Install", async () => {
    show(RESEARCH, {
      listInstalledPacks: async () => ({
        packs: [
          {
            ...research,
            latest: "1.0.0",
            outdated: false,
            archive_missing: false,
            available_version: "1.1.0",
            other_stored_versions: [
              { version: "1.1.0", digest: `sha256:${"b".repeat(64)}` },
              { version: "0.9.0", digest: `sha256:${"a".repeat(64)}` },
            ],
          },
        ],
      }),
    });
    const stored = await screen.findByRole("region", { name: "Stored on this node" });
    expect(within(stored).getByText("1.1.0")).toBeInTheDocument();
    expect(within(stored).getByText("0.9.0")).toBeInTheDocument();
    expect(within(stored).getByText("b".repeat(12))).toBeInTheDocument();
    expect(
      within(stored).getByRole("button", { name: "Install stored research 1.1.0" }),
    ).toBeInTheDocument();
    expect(screen.getByText(/1\.0\.0 installed · 1\.1\.0 stored/)).toBeInTheDocument();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("warns on a pack's page when the store no longer holds its archive", async () => {
    show(RESEARCH, {
      listInstalledPacks: async () => ({
        packs: [{ ...research, archive_missing: true, other_stored_versions: [] }],
      }),
    });
    expect(await screen.findByRole("alert")).toHaveTextContent(
      /no longer holds the archive of the installed version/,
    );
    expect(screen.getByText(/1\.0\.0 · archive missing/)).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Stored on this node" })).toBeNull();
  });

  it("names the file an installed pack came from when the registry has no record of it", async () => {
    show(RESEARCH, {
      listInstalledPacks: async () => ({
        packs: [{ ...research, source: { kind: "local", file_name: "research.pack" } }],
      }),
      packInfo: async () => {
        throw new Error("not in the registry");
      },
    });
    expect(await screen.findByText(/From research\.pack/)).toBeInTheDocument();
    expect(screen.queryByText(/registry has no record of it/)).toBeNull();
  });

  it("still says a pack may have come from a file or a link when its source is unknown", async () => {
    show(RESEARCH, {
      packInfo: async () => {
        throw new Error("not in the registry");
      },
    });
    expect(await screen.findByText(/registry has no record of it/)).toBeInTheDocument();
  });

  it("opens a pack's page in place, or in a new window on a modified click", async () => {
    windows.can = true;
    windows.opened = [];
    show(RESEARCH);
    const pages = await screen.findByRole("region", { name: "Pages" });
    const board = within(pages).getByRole("link", { name: "Board" });
    expect(board.getAttribute("title")).toMatch(/-click to open in a new window$/);
    expect(within(pages).queryByRole("button")).toBeNull();
    expect(fireEvent.click(board, { metaKey: true })).toBe(false);
    expect(fireEvent.click(board, { ctrlKey: true })).toBe(false);
    expect(windows.opened).toEqual(["demo.board", "demo.board"]);
    windows.can = false;
  });

  it("keeps a pack's link and removal in its page's menu, and Update in view", async () => {
    show(RESEARCH);
    const page = await screen.findByTestId("pack-page");
    expect(
      await within(page).findByRole("button", { name: "Update" }),
    ).toBeInTheDocument();
    expect(within(page).queryByRole("button", { name: "Remove" })).toBeNull();
    expect(within(page).queryByRole("button", { name: "Install" })).toBeNull();
    await act(async () => {
      fireEvent.click(
        within(page).getByRole("button", { name: `More for ${RESEARCH}` }),
      );
    });
    expect(
      (await screen.findAllByRole("menuitem")).map((item) => item.textContent),
    ).toEqual(["Copy a link", "Remove"]);
  });

  it("turns a pack's plugin off on this device", async () => {
    show(RESEARCH);
    const plugins = await screen.findByRole("region", { name: "Interface plugins" });
    await act(async () => {
      fireEvent.click(within(plugins).getByRole("switch", { name: "Enable Board" }));
    });
    expect(uxDecisions()["demo.board"]).toBe(false);
  });

  it("browses the selected runtime's installed document packs and the registry", async () => {
    const remoteDid = "did:key:remote";
    const listInstalledPacks = vi.fn(async (nodeDid?: string) => ({
      packs: nodeDid === remoteDid ? [research] : [],
    }));
    rememberPacksView("installed");
    rememberPacksQuery("");
    rememberPacksAuthor(null);
    plugins();
    const app = testApp({
      api: {
        listInstalledPacks,
        packInfo: async () => ({ versions: [{ version: research.installed }] }),
        searchPacks: async () => ({
          packs: [{ namespace: "acme", name: "docs", latest: "1.0.0" }],
          has_more: false,
        }),
      },
      deployments: [{ ...node, nodeDid: remoteDid, local: false }],
    });
    const page = renderIn(app, <PacksScreen />);
    const installed = await screen.findByRole("list", { name: "Installed packs" });
    expect(listInstalledPacks).toHaveBeenCalledWith(remoteDid);
    expect(
      within(installed).getByRole("link", { name: "research" }),
    ).toBeInTheDocument();
    expect(within(installed).getByText(/2 agents/)).toBeInTheDocument();
    expect(within(installed).queryByText(/1 page/)).toBeNull();
    expect(within(installed).queryByRole("button", { name: "Update" })).toBeNull();

    fireEvent.click(screen.getByRole("tab", { name: "Registry" }));
    const registry = await screen.findByRole("list", { name: "Registry packs" });
    expect(within(registry).getByRole("button", { name: "Install" })).toBeDisabled();

    page.unmount();
    renderIn(app, <PacksScreen item={RESEARCH} />);
    const versions = await screen.findByRole("region", { name: "Versions" });
    expect(within(versions).getByText(/Installed/)).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "What it adds" })).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Interface plugins" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Update" })).toBeNull();
  });

  it("keeps replies for different runtimes separate when the selected runtime changes", async () => {
    const first = "did:key:remote-first";
    const second = "did:key:remote-second";
    const pending = deferred<{ packs: InstalledPack[] }>();
    const listInstalledPacks = vi.fn(async () => ({
      packs: [{ ...research, pack: "demo/revisited" }],
    }));
    listInstalledPacks
      .mockImplementationOnce(() => pending.promise)
      .mockResolvedValueOnce({ packs: [{ ...research, pack: "demo/second" }] });
    rememberPacksView("installed");
    const app = testApp({
      api: { listInstalledPacks, searchPacks: async () => ({ packs: [] }) },
      deployments: [
        { ...node, nodeDid: first, local: false },
        { ...node, nodeDid: second, local: false },
      ],
    });
    renderIn(app, <PacksScreen />);
    expect(
      screen.getByRole("list", { name: "Loading installed packs" }),
    ).toBeInTheDocument();
    act(() => app.actions.selectNode(second));
    const installed = await screen.findByRole("list", { name: "Installed packs" });
    expect(within(installed).getByRole("link", { name: "second" })).toBeInTheDocument();
    act(() => app.actions.selectNode(first));
    const revisited = await screen.findByRole("list", { name: "Installed packs" });
    expect(
      within(revisited).getByRole("link", { name: "revisited" }),
    ).toBeInTheDocument();
    await act(async () => pending.resolve({ packs: [research] }));
    expect(within(revisited).queryByRole("link", { name: "research" })).toBeNull();
  });

  it("lists a pack's versions without Install on a node it can't install on", async () => {
    const installPack = vi.fn();
    const app = testApp({
      api: {
        installPack,
        listInstalledPacks: async () => ({ packs: [] }),
        packInfo: async () => ({
          latest: "1.1.0",
          versions: [{ version: "1.0.0" }, { version: "1.1.0" }],
        }),
      },
      deployments: [{ ...node, nodeDid: "did:key:remote", local: false }],
    });
    renderIn(app, <PacksScreen item="acme/docs" />);
    const versions = await screen.findByRole("region", { name: "Versions" });
    expect(within(versions).getByText("1.0.0")).toBeInTheDocument();
    expect(within(versions).queryByRole("button")).toBeNull();
    expect(await screen.findByText(/Not installed · 1.1.0/)).toBeInTheDocument();
    expect(installPack).not.toHaveBeenCalled();
  });
});

describe("where Packs is reached", () => {
  it("searches only the selected node's packs when switching between nodes", async () => {
    const remoteDid = "did:key:remote";
    const listInstalledPacks = vi.fn(async (did?: string) => ({
      packs: [
        {
          ...research,
          pack: did === remoteDid ? "demo/remote_docs" : "demo/local_docs",
        },
      ],
    }));
    const app = testApp({
      api: { listInstalledPacks },
      selection: { nodeDid: node.nodeDid },
      snapshot: {
        bootstrap,
        client: { deployments: [node, { ...node, nodeDid: remoteDid, local: false }] },
      },
    });
    renderIn(app, <SearchPalette />);
    act(() => openSearch({ kind: "setting" }));
    const input = screen.getByRole("combobox", { name: "Search" });
    fireEvent.change(input, { target: { value: "local_docs" } });
    expect(
      await screen.findByRole("option", { name: /local_docs/ }),
    ).toBeInTheDocument();
    act(() => app.actions.selectNode(remoteDid));
    expect(screen.queryByRole("option", { name: /local_docs/ })).toBeNull();
    fireEvent.change(input, { target: { value: "remote_docs" } });
    expect(
      await screen.findByRole("option", { name: /remote_docs/ }),
    ).toBeInTheDocument();
    expect(listInstalledPacks).toHaveBeenCalledWith(remoteDid);
    act(() => app.actions.selectNode(node.nodeDid));
    expect(screen.queryByRole("option", { name: /remote_docs/ })).toBeNull();
    expect(listInstalledPacks).toHaveBeenCalledTimes(2);
  });

  it("has a route that reads back what it wrote", () => {
    for (const route of [
      { name: "packs" as const },
      { name: "packs" as const, item: RESEARCH },
      { name: "packs" as const, item: RESEARCH, doc: "Agent:r1" },
      { name: "packs" as const, review: "3" },
      { name: "packs" as const, review: "3", doc: "Skill:a:b" },
    ]) {
      expect(parseRoute(pathFor(route))).toEqual(route);
    }
  });

  it("offers Go to packs and the node's packs in search", async () => {
    const app = testApp({
      api: { listInstalledPacks: async () => ({ packs: [research] }) },
      snapshot: { bootstrap, client: { deployments: [node] } },
    });
    renderIn(app, <SearchPalette />);
    act(() => openSearch());
    const input = screen.getByRole("combobox", { name: "Search" });
    fireEvent.change(input, { target: { value: "go to packs" } });
    expect(
      await screen.findByRole("option", { name: /Go to packs/ }),
    ).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "research" } });
    await waitFor(() =>
      expect(
        screen
          .getAllByRole("option", { name: /research/ })
          .some((o) => o.textContent?.includes("Packs")),
      ).toBe(true),
    );
  });
});

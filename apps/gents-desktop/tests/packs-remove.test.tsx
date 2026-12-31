import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactElement } from "react";
import { toast } from "sonner";
import type {
  DeploymentView,
  InstalledPack,
  PackWireSources,
} from "@source-inc/gents-desktop-client";
import { resetPreferences } from "@/ui/preferences";
import { PacksScreen } from "@/ui/screens/PacksScreen";
import { PacksPanel } from "@/ui/screens/agent/PacksPanel";
import {
  rememberPacksAuthor,
  rememberPacksQuery,
  rememberPacksView,
  resetInstalledPacks,
} from "@/ui/screens/packs/model";
import {
  packUses,
  refusedRemoval,
  removalQuestion,
  editedQuestion,
  takenOut,
} from "@/ui/screens/packs/removal";
import { resetDefaultPacks } from "@/ui/screens/packs/useDefaultPacks";
import { answer, renderIn, testApp } from "./app-fixture";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";

vi.mock("sonner", () => ({
  toast: Object.assign(vi.fn(), { error: vi.fn(), success: vi.fn() }),
}));
vi.mock("@/ui/contrib/runtime-door", () => ({
  refreshRuntimePackUxPlugins: async () => {},
}));

const WEB = "gents/web";
const TOOLS = [
  "gents/web_search",
  "gents/web_fetch",
  "gents/web_crawl",
  "gents/browser_exec",
];
const QUESTION =
  "This removes gents/web and everything it installed. The Engineer uses 4 tools from web: web_search, web_fetch, web_crawl, browser_exec. Removing web takes them out of its tools first.";

/* the Engineer's tools select the web pack's plugins beside one of its own */
const node: DeploymentView = {
  ...deployment,
  agents: deployment.agents.map((a) =>
    a.agentDid === "default" ? { ...a, displayName: "The Engineer" } : a,
  ),
  tools: deployment.tools.map((t) =>
    t.tools_id === "tools-a"
      ? {
          ...t,
          integrations: {
            plugins: [...TOOLS, "acme/notes"].map((plugin) => ({ plugin })),
          },
        }
      : /* the tool set the web pack installed for its own agent, Ops */
        {
          ...t,
          tags: [`gents:pack:${WEB}`],
          integrations: { plugins: TOOLS.map((plugin) => ({ plugin })) },
        },
  ),
};
const sources: PackWireSources = {
  plugins: [
    ...TOOLS.map((plugin) => ({ plugin, pack: WEB, job: false })),
    { plugin: "acme/notes", pack: "acme/notes", job: false },
    { plugin: "demo/lookup", pack: "demo/research", job: false },
  ],
  target_packs: [],
};
const pack = (name: string): InstalledPack => ({
  pack: name,
  installed: "1.0.0",
  latest: "1.0.0",
  outdated: false,
  error: null,
});

/* the runtime's refusal to remove a pack one of whose documents was edited */
const EDITED =
  "1 of gents/web's documents were edited since it was installed: Tools/web-tools. Overwrite replaces them with the pack's versions (a removal deletes them); keep leaves them as edited. Decide with --overwrite or --keep on `gents config pack install`, `gents config pack update` or `gents config pack remove`, or options.edited on the agent pack command";

/* the runtime's refusal of a pack another installed pack requires */
const REQUIRED = "gents/web is required by acme/research; remove it first";

const UNWIRES = TOOLS.map((plugin) => `unwire ${plugin} from default`);
const TAKEN_OUT =
  "web_search, web_fetch, web_crawl and browser_exec were taken out of The Engineer's tools.";

/* the runtime's refusal while the Engineer's tools still select a plugin */
const REFUSAL =
  'cannot remove plugin gents/web_search: agent "default" still selects it through Tools "tools-a"; remove that reference first with `gents config pack wire gents/web_search --agent default --remove --home <node-home>`';

beforeEach(() => {
  resetInstalledPacks();
  resetDefaultPacks();
  vi.mocked(toast.error).mockClear();
  vi.mocked(toast.success).mockClear();
});
afterEach(() => {
  resetPreferences();
  vi.restoreAllMocks();
});

describe("who uses a pack's tools", () => {
  it("names each agent whose tools select the pack's plugins, and only those", () => {
    expect(packUses(node, sources, WEB)).toEqual([
      { agentDid: "default", name: "The Engineer", plugins: TOOLS },
    ]);
    expect(packUses(node, sources, "demo/research")).toEqual([]);
    expect(removalQuestion(WEB, packUses(node, sources, WEB)).description).toBe(
      QUESTION,
    );
  });

  it("leaves out the agents that use the pack's tools through a tool set the pack installed", () => {
    expect(packUses(node, sources, WEB).map((use) => use.agentDid)).toEqual([
      "default",
    ]);
  });

  it("names the documents that were edited, and says what happens to them", () => {
    const one = {
      class: "documents_edited" as const,
      coordinate: WEB,
      named: ["Tools/web-tools"],
      unnamed: 0,
      sentence: EDITED,
    };
    expect(editedQuestion(WEB, one, "remove").description).toBe(
      "You've edited 1 document from web since installing it: Tools/web-tools. Removing web deletes it too.",
    );
    const more = {
      ...one,
      coordinate: "gents/base",
      named: ["Tools/a", "Tools/b"],
      unnamed: 3,
    };
    expect(editedQuestion(WEB, more, "update").description).toBe(
      "You've edited 5 documents from base since installing it: Tools/a, Tools/b and 3 more. Updating web can replace them with the new version, or leave them as you edited them.",
    );
  });

  it.each([
    [3, "You've edited 3 documents from web since installing it."],
    [0, "You've edited some documents from web since installing it."],
  ])("asks without a list when no document is named (%i)", (unnamed, edited) => {
    const refusal = {
      class: "documents_edited" as const,
      coordinate: null,
      named: [],
      unnamed,
      sentence: EDITED,
    };
    expect(editedQuestion(WEB, refusal, "remove").description).toBe(
      `${edited} Removing web deletes them too.`,
    );
  });

  it("says what a stopped removal already took out of each agent's tools", () => {
    expect(takenOut([])).toBe("");
    expect(
      takenOut([
        { agentDid: "default", name: "The Engineer", plugins: TOOLS.slice(0, 1) },
        { agentDid: "ops", name: "Ops", plugins: TOOLS.slice(1, 3) },
      ]),
    ).toBe(
      "web_search was taken out of The Engineer's tools. web_fetch and web_crawl were taken out of Ops's tools.",
    );
  });

  it("asks as it always did when no agent uses them", () => {
    expect(removalQuestion("demo/research", []).description).toBe(
      "This removes demo/research and everything it installed.",
    );
  });

  it("names the agents in a refusal by the names they go by", () => {
    expect(refusedRemoval(WEB, REFUSAL, node)).toBe(
      "Couldn't remove web: The Engineer still uses tools from it. Take them out of The Engineer's tools, then remove web again.",
    );
    expect(refusedRemoval(WEB, "the registry is unreachable", node)).toBeNull();
  });
});

describe("removing a pack from the Packs page", () => {
  function show(installed: InstalledPack, api: Record<string, unknown>) {
    rememberPacksView("installed");
    rememberPacksQuery("");
    rememberPacksAuthor(null);
    renderIn(
      testApp({
        api: {
          listInstalledPacks: async () => ({ packs: [installed] }),
          listDefaultPacks: async () => ({ packs: [] }),
          listPackWireSources: async () => sources,
          searchPacks: async () => ({ packs: [], has_more: false }),
          ...api,
        },
        snapshot: { bootstrap, client: { deployments: [node] } },
      }),
      <PacksScreen />,
    );
  }

  async function chooseRemove(name: string) {
    const list = await screen.findByRole("list", { name: "Installed packs" });
    await act(async () => {
      fireEvent.click(within(list).getByRole("button", { name: `More for ${name}` }));
    });
    const remove = (await screen.findAllByRole("menuitem")).find(
      (item) => item.textContent === "Remove",
    )!;
    await act(async () => {
      fireEvent.click(remove);
    });
  }

  /* each call in the order it was made; each removal throws the next of
     `removals` until none is left, and the `failAt`th unwire throws `wire` */
  function recorder(
    fail: { wire?: string; failAt?: number; removals?: string[] } = {},
  ) {
    const calls: string[] = [];
    const removals = [...(fail.removals ?? [])];
    let unwires = 0;
    return {
      calls,
      wirePack: vi.fn(async (request: { plugin: string; agent: string }) => {
        calls.push(`unwire ${request.plugin} from ${request.agent}`);
        unwires += 1;
        if (fail.wire && unwires === (fail.failAt ?? 1)) throw new Error(fail.wire);
        return {};
      }),
      removePack: vi.fn(async (name: string, edited?: string) => {
        calls.push(`remove ${name} (${edited})`);
        const refusal = removals.shift();
        if (refusal === EDITED)
          throw Object.assign(new Error(EDITED), {
            packRefusal: {
              class: "documents_edited",
              coordinate: WEB,
              named: ["Tools/web-tools"],
              unnamed: 0,
              sentence: EDITED,
            },
          });
        if (refusal) throw new Error(refusal);
      }),
    };
  }

  it("names who uses its tools, and takes them out only when the runtime refuses for them", async () => {
    const api = recorder({ removals: [REFUSAL] });
    show(pack(WEB), api);
    await chooseRemove(WEB);
    expect(await answer("Remove web?", "Remove web")).toBe(QUESTION);
    await waitFor(() => expect(toast.success).toHaveBeenCalled());
    expect(api.calls).toEqual([
      `remove ${WEB} (refuse)`,
      ...UNWIRES,
      `remove ${WEB} (refuse)`,
    ]);
    for (const plugin of TOOLS) {
      expect(api.wirePack).toHaveBeenCalledWith({
        plugin,
        agent: "default",
        targetsFrom: [],
        remove: true,
        preview: false,
      });
    }
  });

  it("asks before deleting the pack's edited documents, before any tools come out", async () => {
    const api = recorder({ removals: [EDITED, REFUSAL] });
    show(pack(WEB), api);
    await chooseRemove(WEB);
    await answer("Remove web?", "Remove web");
    expect(api.calls).toEqual([`remove ${WEB} (refuse)`]);
    await answer("Delete your edits too?", "Delete and remove");
    await waitFor(() => expect(toast.success).toHaveBeenCalled());
    expect(api.calls).toEqual([
      `remove ${WEB} (refuse)`,
      `remove ${WEB} (overwrite)`,
      ...UNWIRES,
      `remove ${WEB} (overwrite)`,
    ]);
  });

  it("keeps the pack and every agent's tools when deleting its edited documents is declined", async () => {
    const api = recorder({ removals: [EDITED] });
    show(pack(WEB), api);
    await chooseRemove(WEB);
    await answer("Remove web?", "Remove web");
    await answer("Delete your edits too?", "Keep web");
    expect(api.calls).toEqual([`remove ${WEB} (refuse)`]);
    expect(api.wirePack).not.toHaveBeenCalled();
  });

  it("takes no tools out when the runtime refuses for another reason", async () => {
    const api = recorder({ removals: [REQUIRED] });
    show(pack(WEB), api);
    await chooseRemove(WEB);
    await answer("Remove web?", "Remove web");
    await waitFor(() =>
      expect(toast).toHaveBeenCalledWith(
        expect.stringContaining(REQUIRED),
        expect.anything(),
      ),
    );
    expect(api.calls).toEqual([`remove ${WEB} (refuse)`]);
  });

  it("changes nothing when the question is declined", async () => {
    const api = recorder();
    show(pack(WEB), api);
    await chooseRemove(WEB);
    await answer("Remove web?", "Keep web");
    expect(api.calls).toEqual([]);
  });

  it("removes a pack no agent uses with no step before it", async () => {
    const api = recorder();
    show(pack("demo/research"), api);
    await chooseRemove("demo/research");
    await answer("Remove research?", "Remove research");
    await waitFor(() => expect(api.removePack).toHaveBeenCalled());
    expect(api.calls).toEqual(["remove demo/research (refuse)"]);
  });

  it("stops when a plugin can't be taken out, saying which already were", async () => {
    const api = recorder({
      removals: [REFUSAL],
      wire: "the Tools document is locked",
      failAt: 2,
    });
    show(pack(WEB), api);
    await chooseRemove(WEB);
    await answer("Remove web?", "Remove web");
    await waitFor(() => expect(toast.error).toHaveBeenCalled());
    expect(api.calls).toEqual([`remove ${WEB} (refuse)`, ...UNWIRES.slice(0, 2)]);
    const [message, options] = vi.mocked(toast.error).mock.calls[0]!;
    expect(message).toBe(
      "Couldn't take web_fetch out of The Engineer's tools, so web wasn't removed. web_search was taken out of The Engineer's tools.",
    );
    expect(detailOf(options)).toBe("the Tools document is locked");
  });

  it("says which tools came out when the removal stops after taking them out", async () => {
    const api = recorder({ removals: [REFUSAL, "the node is busy"] });
    show(pack(WEB), api);
    await chooseRemove(WEB);
    await answer("Remove web?", "Remove web");
    await waitFor(() => expect(toast.error).toHaveBeenCalled());
    expect(api.calls).toEqual([
      `remove ${WEB} (refuse)`,
      ...UNWIRES,
      `remove ${WEB} (refuse)`,
    ]);
    const [message, options] = vi.mocked(toast.error).mock.calls[0]!;
    expect(message).toBe(`Couldn't remove web. ${TAKEN_OUT}`);
    expect(detailOf(options)).toBe("the node is busy");
  });

  it("says who still uses its tools when the runtime refuses, its own words under Details", async () => {
    const api = recorder({ removals: [REFUSAL] });
    show(pack(WEB), {
      ...api,
      listPackWireSources: async () => {
        throw new Error("the plugin store is busy");
      },
    });
    await chooseRemove(WEB);
    await answer("Remove web?", "Remove web");
    await waitFor(() => expect(toast.error).toHaveBeenCalled());
    expect(api.calls).toEqual([`remove ${WEB} (refuse)`]);
    const [message, options] = vi.mocked(toast.error).mock.calls[0]!;
    expect(message).toBe(
      "Couldn't remove web: The Engineer still uses tools from it. Take them out of The Engineer's tools, then remove web again.",
    );
    expect(message).not.toContain("did:");
    expect(detailOf(options)).toBe(REFUSAL);
    expect(screen.getByRole("list", { name: "Installed packs" })).toHaveTextContent(
      "web",
    );
  });
});

describe("removing a local pack while a peer is selected", () => {
  it("asks the desktop's own agents, not the peer's", async () => {
    const removePack = vi.fn(async (_name: string, _edited?: string) => {
      if (removePack.mock.calls.length === 1) throw new Error(REFUSAL);
    });
    const wirePack = vi.fn(async (_request: { agent: string }) => ({}));
    const peer: DeploymentView = {
      ...node,
      label: "Peer",
      nodeDid: "did:key:peer",
      local: false,
      agents: node.agents.map((a) => ({ ...a, agentDid: `peer-${a.agentDid}` })),
    };
    renderIn(
      testApp({
        api: {
          listInstalledPacks: async () => ({ packs: [pack(WEB)] }),
          readPackAccount: async () => {
            throw new Error("signed out");
          },
          listPackPluginSlots: async () => ({ plugins: [], profiles: [] }),
          listPackWireSources: async () => sources,
          removePack,
          wirePack,
        },
        snapshot: { bootstrap, client: { deployments: [node, peer] } },
        selection: { nodeDid: peer.nodeDid },
      }),
      <PacksPanel deployment={node} />,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Remove" }));
    expect(await answer("Remove web?", "Remove web")).toBe(QUESTION);
    await waitFor(() => expect(removePack).toHaveBeenCalledTimes(2));
    expect(wirePack.mock.calls.map(([request]) => request.agent)).toEqual(
      TOOLS.map(() => "default"),
    );
  });
});

/* the runtime's words a failure keeps under Details */
function detailOf(options: unknown) {
  const { description } = options as {
    description?: ReactElement<{ children: ReactElement<{ error: string }> }>;
  };
  return description?.props.children.props.error;
}

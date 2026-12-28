import { act, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { PacksPanel } from "../src/ui/screens/agent/PacksPanel";
import { resetInstalledPacks } from "../src/ui/screens/packs/model";
import { deferred } from "./deferred";
import { renderIn, testApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";

vi.mock("sonner", () => ({
  toast: Object.assign(vi.fn(), { error: vi.fn(), success: vi.fn() }),
}));

function show(
  listInstalledPacks: (nodeDid?: string) => Promise<unknown>,
  view = deployment,
) {
  return renderIn(
    testApp({
      api: {
        listInstalledPacks,
        readPackAccount: async () => {
          throw new Error("signed out");
        },
        listPackPluginSlots: async () => ({ plugins: [], profiles: [] }),
        listPackWireSources: async () => ({ plugins: [], target_packs: [] }),
      },
    }),
    <PacksPanel deployment={view} />,
  );
}

describe("PacksPanel installed packs", () => {
  beforeEach(resetInstalledPacks);

  it("shows only the peer's packs and drops local controls when the panel changes nodes", async () => {
    const peer = { ...deployment, local: false, nodeDid: "did:key:peer" };
    const local = deferred<{ packs: { pack: string; installed: string }[] }>();
    const list = vi.fn(async (nodeDid?: string): Promise<unknown> =>
      nodeDid === peer.nodeDid
        ? {
            packs: [
              {
                pack: "peer/tools",
                installed: "1.0.0",
                latest: "2.0.0",
                outdated: true,
              },
            ],
          }
        : { packs: [{ pack: "local/current", installed: "2.0.0" }] },
    );
    list.mockImplementationOnce(async () => local.promise);
    const panel = show(list);
    expect(await screen.findByText("Loading")).toBeInTheDocument();
    panel.rerender(<PacksPanel deployment={peer} />);
    expect(await screen.findByText("peer/tools")).toBeInTheDocument();
    expect(list).toHaveBeenCalledWith(peer.nodeDid);
    expect(screen.queryByText("local/current")).toBeNull();
    expect(
      screen.queryByRole("button", { name: /Update|Remove|Enable for agent/ }),
    ).toBeNull();
    expect(screen.queryByText("Registry")).toBeNull();

    panel.rerender(<PacksPanel deployment={deployment} />);
    expect(await screen.findByText("local/current")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Remove" })).toBeInTheDocument();
    await act(async () =>
      local.resolve({ packs: [{ pack: "local/old", installed: "1.0.0" }] }),
    );
    expect(screen.queryByText("local/old")).toBeNull();
    expect(screen.getByText("local/current")).toBeInTheDocument();
  });

  it("lists a pack whose registry lookup failed, saying so", async () => {
    show(async () => ({
      packs: [
        {
          pack: "fixture/local",
          installed: "0.1.0",
          latest: null,
          outdated: null,
          error: "registry unreachable",
        },
      ],
    }));
    expect(await screen.findByText("fixture/local")).toBeInTheDocument();
    const note = screen.getByText("0.1.0 · couldn't check for updates");
    expect(note).toHaveAttribute("title", "registry unreachable");
    expect(screen.queryByText("No packs installed")).toBeNull();
  });

  it("says a failed read failed, not that nothing is installed", async () => {
    show(async () => {
      throw new Error("the local node could not be opened");
    });
    expect(
      await screen.findByText("Couldn't read the installed packs"),
    ).toBeInTheDocument();
    expect(screen.getByText("the local node could not be opened")).toBeInTheDocument();
    expect(screen.queryByText("No packs installed")).toBeNull();
  });

  it("says what a pack installed, each kind linked to its section", async () => {
    const tag = ["gents:pack:demo/research"];
    const view = {
      ...deployment,
      agents: [
        ...deployment.agents,
        { ...deployment.agents[0]!, agentDid: "r1", tags: tag },
        { ...deployment.agents[0]!, agentDid: "r2", tags: tag },
      ],
      skills: deployment.skills.map((s) => ({ ...s, tags: tag })),
    };
    show(
      async () => ({
        packs: [
          {
            pack: "demo/research",
            installed: "1.0.0",
            latest: null,
            outdated: false,
            error: null,
          },
          {
            pack: "demo/empty",
            installed: "1.0.0",
            latest: null,
            outdated: false,
            error: null,
          },
        ],
      }),
      view,
    );
    const agents = await screen.findByRole("link", { name: "2 agents" });
    expect(agents).toHaveAttribute("href", expect.stringContaining("/agents"));
    expect(agents.parentElement).toHaveTextContent("Adds 2 agents · 1 skill");
    expect(screen.getByRole("link", { name: "1 skill" })).toHaveAttribute(
      "href",
      expect.stringContaining("/skills"),
    );
    /* a pack that installed no documents says nothing of them */
    expect(screen.getAllByText(/^Adds/)).toHaveLength(1);
  });
});

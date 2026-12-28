import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { InstalledPack } from "@source-inc/gents-desktop-client";

import { AgentCard } from "../src/ui/screens/agent/AgentCard";
import { PacksPanel } from "../src/ui/screens/agent/PacksPanel";
import { PacksScreen } from "../src/ui/screens/PacksScreen";
import {
  readRegistryAccount,
  rememberPacksAuthor,
  rememberPacksQuery,
  rememberPacksView,
  resetInstalledPacks,
  useRegistryAccount,
} from "../src/ui/screens/packs/model";
import { resetDefaultPacks } from "../src/ui/screens/packs/useDefaultPacks";
import { deferred } from "./deferred";
import { renderIn, testApp } from "./app-fixture";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";

vi.mock("sonner", () => ({
  toast: Object.assign(vi.fn(), { error: vi.fn(), success: vi.fn() }),
}));
vi.mock("../src/ui/contrib/runtime-door", () => ({
  refreshRuntimePackUxPlugins: async () => {},
}));

const DIGEST = `sha256:${"a".repeat(64)}`;
const pack = (name: string, owner?: string): InstalledPack => ({
  pack: name,
  installed: "1.0.0",
  latest: "1.0.0",
  outdated: false,
  error: null,
  ...(owner ? { owner } : {}),
});

/* the node's card, its pack settings and the Packs page, side by side over a
   node and a registry that keep what they are told */
function show(start: InstalledPack[] = []) {
  let packs = start;
  let username: string | null = null;
  const app = testApp({
    api: {
      fetchOperationsSnapshot: async () => ({ backgroundedTools: [] }),
      listInstalledPacks: async () => ({ packs }),
      listDefaultPacks: async () => ({ packs: [] }),
      listPackPluginSlots: async () => ({ plugins: [], profiles: [] }),
      listPackWireSources: async () => ({ plugins: [], target_packs: [] }),
      packInfo: async () => ({ versions: [] }),
      searchPacks: async () => ({
        packs: [{ namespace: "demo", name: "game", latest: "1.0.0" }],
        has_more: false,
      }),
      installPack: async (request: { preview?: boolean }) => {
        if (!request.preview) packs = [...packs, pack("demo/game")];
        return {
          pack: "game",
          coordinate: "demo/game",
          version: "1.0.0",
          digest: DIGEST,
          source: "registry",
          documents: [],
          authority: [],
        };
      },
      removePack: async (name: string) => {
        packs = packs.filter((p) => p.pack !== name);
      },
      readPackAccount: async () => {
        if (!username) throw new Error("signed out");
        return { account: { username } };
      },
      signInToPackRegistry: async () => {
        username = "dave";
      },
      signOutOfPackRegistry: async () => {
        username = null;
      },
    },
    snapshot: { bootstrap, client: { deployments: [deployment] } },
  });
  renderIn(
    app,
    <>
      <section aria-label="card">
        <AgentCard deployment={deployment} avatar={null} onAvatar={() => {}} />
      </section>
      <section aria-label="settings">
        <PacksPanel deployment={deployment} />
      </section>
      <section aria-label="page">
        <PacksScreen />
      </section>
    </>,
  );
  const area = (name: string) => within(screen.getByRole("region", { name }));
  return { card: area("card"), settings: area("settings"), page: area("page") };
}

beforeEach(() => {
  resetInstalledPacks();
  resetDefaultPacks();
  rememberPacksView("installed");
  rememberPacksQuery("");
  rememberPacksAuthor(null);
});
afterEach(() => vi.restoreAllMocks());

describe("one copy of what the pack screens read", () => {
  it("shows an install and a removal everywhere installed packs are shown", async () => {
    vi.spyOn(window, "confirm").mockReturnValue(true);
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    const { card, settings, page } = show();
    expect(await card.findByText(/None installed/)).toBeInTheDocument();

    await user.click(await settings.findByRole("button", { name: "Install" }));
    const review = within(await screen.findByTestId("pack-install-review"));
    const install = review.getByRole("button", { name: "Install" });
    await waitFor(() => expect(install).toBeEnabled());
    await user.click(install);
    expect(await card.findByText("1 installed")).toBeInTheDocument();
    const list = await page.findByRole("list", { name: "Installed packs" });
    expect(within(list).getAllByRole("listitem")).toHaveLength(1);

    await user.click(await settings.findByRole("button", { name: "Remove" }));
    expect(await card.findByText(/None installed/)).toBeInTheDocument();
    expect(settings.getByText("No packs installed")).toBeInTheDocument();
    expect(page.queryByRole("list", { name: "Installed packs" })).toBeNull();
  }, 20_000);

  it("shows a sign-in and a sign-out of the registry on the Packs page too", async () => {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    const { settings, page } = show([pack("dave/notes", "dave")]);
    const list = await page.findByRole("list", { name: "Installed packs" });
    expect(within(list).queryByText("Yours")).toBeNull();

    await user.type(await settings.findByLabelText("Registry token"), "token");
    await user.click(settings.getByRole("button", { name: "Sign in" }));
    expect(await settings.findByText("Signed in to the registry")).toBeInTheDocument();
    expect(within(list).getByText("Yours")).toBeInTheDocument();

    await user.click(settings.getByRole("button", { name: "Sign out" }));
    expect(await settings.findByLabelText("Registry token")).toBeInTheDocument();
    expect(within(list).queryByText("Yours")).toBeNull();
  }, 20_000);

  it("keeps the newest answer about the registry account", async () => {
    const before = deferred<{ account: { username: string } }>();
    const Account = () => <p>{useRegistryAccount() ?? "nobody"}</p>;
    renderIn(testApp(), <Account />);
    const first = readRegistryAccount({ readPackAccount: () => before.promise });
    await act(() =>
      readRegistryAccount(
        { readPackAccount: async () => ({ account: { username: "dave" } }) },
        true,
      ),
    );
    await act(async () => {
      before.resolve({ account: { username: "earlier" } });
      await first;
    });
    expect(screen.getByText("dave")).toBeInTheDocument();
  });
});

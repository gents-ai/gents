import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { TooltipProvider } from "@gents/ui/components/tooltip";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { AgentScreen } from "@/ui/screens/agent/AgentScreen";
import { interceptNavClicks, navigate } from "@/ui/lib/router";
import { node, renderIn, renderRouted, testApp } from "./app-fixture";
import { createDesktopUiHarness } from "./ui-harness/desktopHarness";

describe("switching nodes on the configuration screen", () => {
  it("drops a draft opened on the previous node", async () => {
    const app = testApp({
      deployments: [node({ nodeDid: "did:key:a" }), node({ nodeDid: "did:key:b" })],
    });
    const agents = (nodeDid: string) => ({
      name: "agent" as const,
      nodeDid,
      section: "agents",
    });
    renderRouted(app, agents("did:key:a"), (route) =>
      route.name === "agent" ? (
        <TooltipProvider>
          <AgentScreen
            nodeDid={route.nodeDid}
            section={route.section}
            item={route.item}
          />
        </TooltipProvider>
      ) : null,
    );
    await userEvent.click(screen.getByRole("button", { name: "New agent" }));
    expect(screen.getByRole("button", { name: "Agents" })).toBeInTheDocument();

    act(() => navigate(agents("did:key:b")));
    expect(screen.queryByRole("button", { name: "Agents" })).toBeNull();
    expect(screen.getByRole("button", { name: "New agent" })).toBeInTheDocument();
  });
});

describe("moving within the configuration screen", () => {
  function scrolls() {
    const at: Element[] = [];
    const original = HTMLElement.prototype.scrollTo;
    HTMLElement.prototype.scrollTo = function (this: HTMLElement) {
      at.push(this);
    } as typeof HTMLElement.prototype.scrollTo;
    return { at, restore: () => (HTMLElement.prototype.scrollTo = original) };
  }
  const page = (nodeDid: string, section: string) => (
    <TooltipProvider>
      <AgentScreen nodeDid={nodeDid} section={section} />
    </TooltipProvider>
  );
  const content = () =>
    screen
      .getByRole("combobox", { name: "Section" })
      .closest("[data-slot=scroll-area-viewport]");

  it("starts a new section, or another node's, at the top of the page", () => {
    const app = testApp({
      deployments: [node({ nodeDid: "did:key:a" }), node({ nodeDid: "did:key:b" })],
    });
    const scrolled = scrolls();
    try {
      const view = renderIn(app, page("did:key:a", "skills"));
      scrolled.at.length = 0;
      act(() => view.rerender(page("did:key:a", "agents")));
      expect(scrolled.at).toEqual([content()]);
      scrolled.at.length = 0;
      act(() => view.rerender(page("did:key:b", "agents")));
      expect(scrolled.at).toEqual([content()]);
    } finally {
      scrolled.restore();
    }
  });
});

describe("opening a document from its section", () => {
  /* the app's own links, on the documents the UI harness starts with */
  let stopLinks = () => {};
  beforeEach(() => void (stopLinks = interceptNavClicks()));
  afterEach(() => stopLinks());
  async function openSection(section: string) {
    const { adapter } = createDesktopUiHarness();
    const snapshot = await adapter.fetchDesktopSnapshot();
    const { nodeDid } = snapshot.client!.deployments[0]!;
    return renderRouted(
      testApp({ api: adapter, snapshot }),
      { name: "agent", nodeDid, section },
      (route) =>
        route.name === "agent" ? (
          <TooltipProvider>
            <AgentScreen
              nodeDid={route.nodeDid}
              section={route.section}
              item={route.item}
            />
          </TooltipProvider>
        ) : null,
    );
  }

  it("opens a provider's backend from its profile count", async () => {
    const { nav } = await openSection("profiles");
    await userEvent.click(screen.getByRole("button", { name: "1 profile" }));
    expect(nav().route).toMatchObject({ item: "backend-openai" });
    expect(screen.getByRole("combobox", { name: "Tags" })).toBeVisible();
  });

  it("opens a skill in its editor, with the tools it depends on", async () => {
    await openSection("skills");
    await userEvent.click(screen.getByRole("link", { name: /Fleet summary/ }));
    expect(screen.getByRole("textbox", { name: "Tool dependencies" })).toBeVisible();
    expect(screen.getByText("mcp-observability.fleet_status")).toBeVisible();
    expect(screen.getByRole("combobox", { name: "Tags" })).toBeVisible();
  });
});

describe("the inference route", () => {
  it("lists what the Providers page lists, profiles under their backends", async () => {
    const app = testApp({ deployments: [node({ nodeDid: "did:key:a" })] });
    renderIn(
      app,
      <TooltipProvider>
        <AgentScreen nodeDid="did:key:a" section="inference" />
      </TooltipProvider>,
    );
    const [toggle] = screen.getAllByRole("button", { name: /^Show what .* serves$/ });
    await userEvent.click(toggle!);
    expect(screen.getAllByText("Add profile").length).toBeGreaterThan(0);
  });
});

describe("turning a task off from its row", () => {
  it("patches only enabled, leaving the rest of the task as stored", async () => {
    const patchConfigComponents = vi.fn().mockResolvedValue(undefined);
    const saveTaskConfig = vi.fn().mockResolvedValue(undefined);
    const app = testApp({
      api: { patchConfigComponents, saveTaskConfig, fetchClientSnapshot: vi.fn() },
      deployments: [node({ nodeDid: "did:key:a" })],
    });
    renderIn(
      app,
      <TooltipProvider>
        <AgentScreen nodeDid="did:key:a" section="tasks" />
      </TooltipProvider>,
    );
    await userEvent.click(screen.getByRole("switch", { name: "Task A is on" }));
    await waitFor(() => expect(patchConfigComponents).toHaveBeenCalledOnce());
    expect(patchConfigComponents).toHaveBeenCalledWith({
      nodeDid: "did:key:a",
      patches: [{ collection: "Task", id: "task-a", changes: { enabled: false } }],
    });
    expect(saveTaskConfig).not.toHaveBeenCalled();
  });
});

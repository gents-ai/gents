import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { TooltipProvider } from "@gents/ui/components/tooltip";
import type { ReactElement } from "react";
import { describe, expect, it } from "vitest";

import { NavPanel } from "@/ui/app/RailFlyout";
import { parseRoute, pathFor, type Route } from "@/ui/lib/router";
import { AgentsScreen } from "@/ui/screens/AgentsScreen";
import { NewSession } from "@/ui/screens/session/NewSession";
import type { DesktopApp } from "@/hooks/desktopApp";
import { deployment } from "./config-panel-wiring/fixtures";
import { node, renderRouted, testApp } from "./app-fixture";

const juno = () =>
  node({
    nodeDid: "did:key:z6MkJuno",
    label: "Juno",
    local: false,
    node: { ...deployment.node, nodeDid: "did:key:z6MkJuno", displayName: null },
  });

const app = (...more: unknown[]) =>
  testApp({
    deployments: [node(), ...more],
    selection: { nodeDid: deployment.nodeDid },
  });

/* the nodes page at its two places, as the app draws them, and `page` elsewhere */
const routed = (
  app: DesktopApp,
  initial: Route,
  page: (route: Route) => ReactElement,
) =>
  renderRouted(app, initial, (route) => (
    <TooltipProvider>
      {route.name === "nodeAdd" ? (
        <AgentsScreen addNode />
      ) : route.name === "nodes" ? (
        <AgentsScreen />
      ) : (
        page(route)
      )}
    </TooltipProvider>
  ));

const newSession = (app: DesktopApp) =>
  routed(app, { name: "session", sessionId: null }, () => <NewSession />);

const sidebar = (app: DesktopApp) =>
  routed(app, { name: "sessions" }, (route) => (
    <NavPanel route={route} settings={null} syncRow={false} />
  ));

/* "Add node", open over the nodes page */
const addDialog = () => screen.findByRole("dialog", { name: "Add node" });

describe("adding a node from the pickers", () => {
  it("offers it under the agents while one node is all there is, and opens Add node", async () => {
    const view = newSession(app());
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    /* one node: its name is plain text, with no menu of nodes */
    expect(screen.queryByTitle("Choose a node")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Agent" }));
    await screen.findByRole("listbox", { name: "Agent" });
    await user.click(screen.getByRole("button", { name: "Add node…" }));
    expect(
      within(await addDialog()).getByLabelText("Node server address"),
    ).toBeVisible();
    /* over the nodes page, at its plain place */
    expect(screen.getByTestId("agents-screen")).toBeInTheDocument();
    expect(view.nav().route).toEqual({ name: "nodes" });
  });

  it("leaves it to the node menu once there are two nodes", async () => {
    newSession(app(juno()));
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    expect(screen.getByTitle("Choose a node")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Agent" }));
    await screen.findByRole("listbox", { name: "Agent" });
    expect(screen.queryByRole("button", { name: "Add node…" })).toBeNull();
  });

  it.each([
    ["one node", [] as unknown[]],
    ["two nodes", [juno()]],
  ])(
    "offers it under the nodes in the node switcher with %s, ahead of All nodes, and opens Add node",
    async (_, more) => {
      const view = sidebar(app(...more));
      const user = userEvent.setup({ pointerEventsCheck: 0 });
      await user.click(screen.getByRole("button", { name: "Switch node" }));
      const items = await screen.findAllByRole("menuitem");
      expect(items.map((item) => item.textContent?.trim())).toEqual([
        "Add node…",
        "All nodes",
      ]);
      await user.click(items[0]!);
      expect(await addDialog()).toBeVisible();
      expect(view.nav().route).toEqual({ name: "nodes" });
    },
  );

  it("opens nothing from All nodes, nor on coming back to the page in the history", async () => {
    const view = sidebar(app());
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    await user.click(screen.getByRole("button", { name: "Switch node" }));
    await user.click(await screen.findByRole("menuitem", { name: "All nodes" }));
    expect(screen.getByTestId("agents-screen")).toBeInTheDocument();
    expect(screen.queryByRole("dialog", { name: "Add node" })).toBeNull();

    act(() => view.nav().back());
    await user.click(screen.getByRole("button", { name: "Switch node" }));
    await user.click(await screen.findByRole("menuitem", { name: "Add node…" }));
    await addDialog();
    /* the history holds the plain page alone: back leaves it, forward
       returns to it with nothing open */
    act(() => view.nav().back());
    expect(view.nav().route).toEqual({ name: "sessions" });
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Add node" })).toBeNull(),
    );
    act(() => view.nav().forward());
    expect(view.nav().route).toEqual({ name: "nodes" });
    expect(screen.getByTestId("agents-screen")).toBeInTheDocument();
    expect(screen.queryByRole("dialog", { name: "Add node" })).toBeNull();
  });

  it("has a path of its own, under the nodes page's", () => {
    expect(pathFor({ name: "nodeAdd" })).toBe("/nodes/add");
    expect(parseRoute("/nodes/add")).toEqual({ name: "nodeAdd" });
    expect(parseRoute("/nodes")).toEqual({ name: "nodes" });
  });

  it("shows the page's own choice where a node could be set up on this machine too", async () => {
    const remoteOnly = testApp({
      deployments: [juno()],
      selection: { nodeDid: "did:key:z6MkJuno" },
    });
    const snapshot = remoteOnly.stores.client.getState().snapshot!;
    remoteOnly.stores.client.setState({
      snapshot: {
        ...snapshot,
        bootstrap: {
          ...snapshot.bootstrap,
          initConfigStatus: "absent",
          initNodeDid: null,
          nodeHomeExists: false,
        },
      },
    });
    const view = sidebar(remoteOnly);
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    await user.click(screen.getByRole("button", { name: "Switch node" }));
    await user.click(await screen.findByRole("menuitem", { name: "Add node…" }));
    /* both ways to get a node, and neither chosen for the person */
    expect(await screen.findByRole("button", { name: "Add node" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Set up local node" })).toBeVisible();
    expect(screen.queryByRole("dialog", { name: "Add node" })).toBeNull();
    expect(view.nav().route).toEqual({ name: "nodes" });
  });
});

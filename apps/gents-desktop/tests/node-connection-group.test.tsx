import { cleanup, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { TooltipProvider } from "@gents/ui/components/tooltip";
import type { NodeView } from "../src/hooks/fleetStore";
import { nodeConnectionState } from "../src/ui/lib/nodeConnection";
import { AgentScreen } from "../src/ui/screens/agent/AgentScreen";
import { CONNECTION_GROUP } from "../src/ui/screens/agent/ConnectionGroup";
import { href } from "../src/ui/lib/router";
import { node, renderIn, testApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";

const HOME = deployment.nodeDid;
const JOINED = "did:key:amy";

function nodePage(nodeDid: string, overrides: Partial<NodeView> = {}, item?: string) {
  const joined = node({
    nodeDid: JOINED,
    label: "amy-1",
    graphql: "https://amy.example/api/v0/graphql",

    local: false,
    operatorAccess: false,

    ...overrides,
    node: { ...deployment.node, nodeDid: JOINED, displayName: "Amy" },
  });
  const app = testApp({
    api: { fetchOperationsSnapshot: vi.fn().mockResolvedValue(null) },
    deployments: [node({ graphql: "http://127.0.0.1:9181/api/v0/graphql" }), joined],
    selection: { nodeDid },
  });
  renderIn(
    app,
    <TooltipProvider>
      <AgentScreen nodeDid={nodeDid} section="agent" item={item} />
    </TooltipProvider>,
  );
  return within(
    screen.getByText("Connection", { selector: "legend" }).closest("fieldset")!,
  );
}

const rowOf = (group: ReturnType<typeof within>, label: string) =>
  group
    .getByText(label, { selector: "label, [data-slot=field-label]" })
    .closest("[data-slot=field-row]") as HTMLElement;

afterEach(cleanup);

describe("a node's Connection group", () => {
  it("says this computer's node is connected, where, and that this app operates it", () => {
    const group = nodePage(HOME);
    const status = within(rowOf(group, "Status"));
    expect(status.getByText("Connected")).toBeVisible();
    expect(
      status.getByText("The authenticated runtime connection is ready."),
    ).toBeVisible();
    expect(
      within(rowOf(group, "Address")).getByText("http://127.0.0.1:9181/api/v0/graphql"),
    ).toBeVisible();
    expect(within(rowOf(group, "Node")).getByText("Local node")).toBeVisible();
    expect(within(rowOf(group, "Operator access")).getByText("Yes")).toBeVisible();
    expect(group.queryByText("Access")).toBeNull();
    expect(group.queryByText("Last error")).toBeNull();
  });

  it("shows no peer ID for this computer's node, here or in the header", () => {
    const group = nodePage(HOME);
    expect(group.queryByText("Peer ID")).toBeNull();
    expect(screen.queryByText(/3f1c2a7e|1d2b3c4d5e6f|4d5e6f/)).toBeNull();
    expect(screen.queryByText("Peer")).toBeNull();
  });

  it("shows a remote HTTP connection without peer identifiers or enrollment leases", () => {
    const group = nodePage(JOINED, { runtimeConnection: "disconnected" });
    expect(within(rowOf(group, "Status")).getByText("Reconnecting")).toBeVisible();
    expect(
      within(rowOf(group, "Address")).getByText("https://amy.example/api/v0/graphql"),
    ).toBeVisible();
    expect(within(rowOf(group, "Node")).getByText("Remote node")).toBeVisible();
    expect(within(rowOf(group, "Operator access")).getByText("No")).toBeVisible();
    expect(group.queryByText("Peer ID")).toBeNull();
    expect(screen.queryByTestId("node-connection-lease")).toBeNull();
  });

  it("keeps the peer ID to enrollment records", () => {
    const group = nodePage(JOINED, { local: false });
    expect(within(rowOf(group, "Node")).getByText("Remote node")).toBeVisible();
    expect(group.queryByText("Peer ID")).toBeNull();
  });

  it("shows that a runtime refusing this app has withdrawn operator access", () => {
    const group = nodePage(JOINED, {
      operatorAccess: true,
      runtimeConnection: "refused",
    });
    expect(within(rowOf(group, "Status")).getByText("Refused")).toBeVisible();
    expect(within(rowOf(group, "Operator access")).getByText("No")).toBeVisible();
    expect(group.queryByRole("link", { name: "Open Sharing" })).toBeNull();
  });

  it("shares a reachable remote node's address, identity and a code a phone scans", () => {
    const group = nodePage(JOINED, { runtimeConnection: "connected" });
    expect(within(rowOf(group, "Status")).getByText("Connected")).toBeVisible();
    expect(
      within(rowOf(group, "Address")).getByRole("button", {
        name: "Copy node address",
      }),
    ).toBeVisible();
    const identity = within(rowOf(group, "Node DID"));
    expect(identity.getByText(JOINED)).toBeVisible();
    expect(identity.getByRole("button", { name: "Copy node DID" })).toBeVisible();
    expect(
      within(rowOf(group, "Connect a phone")).getByRole("img", {
        name: "QR code for https://amy.example/api/v0/graphql",
      }),
    ).toBeVisible();
  });

  it("shows no code for a remote node this app can't reach", () => {
    const group = nodePage(JOINED, { runtimeConnection: "disconnected" });
    const phone = within(rowOf(group, "Connect a phone"));
    expect(
      phone.getByText("The code appears once this app reaches the node."),
    ).toBeVisible();
    expect(phone.queryByRole("img")).toBeNull();
    expect(within(rowOf(group, "Node DID")).getByText(JOINED)).toBeVisible();
  });

  it("shows no code for a remote node reached through an address only this computer has", () => {
    const group = nodePage(JOINED, {
      runtimeConnection: "connected",
      graphql: "http://127.0.0.1:19191/api/v0/graphql",
    });
    const phone = within(rowOf(group, "Connect a phone"));
    expect(phone.getByText(/a phone can't use it/)).toBeVisible();
    expect(phone.queryByRole("img")).toBeNull();
  });

  it("leaves connecting a phone to this computer's node to Other devices", () => {
    const group = nodePage(HOME);
    expect(within(rowOf(group, "Node DID")).getByText(HOME)).toBeVisible();
    expect(group.queryByText("Connect a phone")).toBeNull();
  });
});

describe("a node's connection state", () => {
  const of = (runtimeConnection: string | null, stopped = false) => {
    const { label, link } = nodeConnectionState({ runtimeConnection }, stopped);
    return { label, link };
  };

  it("takes its label from the owner and draws each reason's line", () => {
    expect(of("connected")).toEqual({ label: "Connected", link: "connected" });
    expect(of(null)).toEqual({ label: "Connecting", link: "connecting" });
    expect(of("disconnected")).toEqual({ label: "Reconnecting", link: "connecting" });
    expect(of("refused")).toEqual({ label: "Refused", link: "refused" });
    expect(of("noEndpoint")).toEqual({ label: "No address", link: "idle" });
  });

  it("reads this computer's stopped node as stopped", () => {
    expect(of("disconnected", true)).toEqual({ label: "Stopped", link: "idle" });
  });
});

const card = () => screen.getByRole("link", { name: /^Connection/ });

describe("the node summary's Connection card", () => {
  it("shows this computer's node's state and address", () => {
    nodePage(HOME);
    const c = within(card());
    expect(c.getByText("Connected")).toBeVisible();
    expect(c.getByText("http://127.0.0.1:9181/api/v0/graphql")).toHaveClass(
      "font-mono",
    );
  });

  it("shows the remote connection without an enrollment expiry", () => {
    nodePage(JOINED);
    const c = within(card());
    expect(c.getByText("Connected")).toBeVisible();
    expect(c.queryByText(/Access ends/)).toBeNull();
  });

  it("says what went wrong when the node refuses this app", () => {
    nodePage(JOINED, {
      runtimeConnection: "refused",
    });
    const c = within(card());
    expect(c.getByText("Refused")).toBeVisible();
    expect(
      c.getByText(
        "The runtime does not accept this app's credentials. Request access again with the node's address, then ask its owner to approve; this app reconnects by itself once they do.",
      ),
    ).toBeVisible();
    expect(c.queryByText(/Access ends/)).toBeNull();
  });

  it("falls back to the owner's detail when a problem has no error", () => {
    nodePage(JOINED, { runtimeConnection: "disconnected" });
    expect(
      within(card()).getByText("The runtime connection was lost; reconnecting."),
    ).toBeVisible();
  });

  it("opens the node page at its Connection group", async () => {
    const to = href({
      name: "agent",
      nodeDid: JOINED,
      section: "agent",
      item: CONNECTION_GROUP,
    });
    nodePage(JOINED);
    expect(card()).toHaveAttribute("href", to);
    cleanup();
    const scrolled = vi.spyOn(HTMLElement.prototype, "scrollIntoView");
    nodePage(JOINED, {}, CONNECTION_GROUP);
    await waitFor(() =>
      expect(scrolled.mock.contexts).toContain(
        document.getElementById(CONNECTION_GROUP),
      ),
    );
    expect(document.getElementById(CONNECTION_GROUP)?.tagName).toBe("FIELDSET");
    scrolled.mockRestore();
  });
});

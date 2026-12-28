import { screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import type { SessionSummary } from "@source-inc/gents-desktop-client";

import { NodeAgentStack } from "../src/ui/screens/NodeBehaviorStack";
import { node, renderIn, testApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";

const agent = (agentDid: string, displayName: string) => ({
  ...deployment.agents[0],
  agentDid,
  displayName,
});

const summary = (over: Partial<SessionSummary>) =>
  ({
    sessionId: "session",
    nodeDid: "did:key:here",
    agentDid: null,
    title: null,
    turnState: null,
    updatedAt: null,
    ...over,
  }) as SessionSummary;

function twoNodes(
  remote: Record<string, unknown> = {},
  {
    selectedNodeDid = "did:key:here",
    localSessions = [],
  }: { selectedNodeDid?: string; localSessions?: SessionSummary[] } = {},
) {
  return testApp({
    deployments: [
      node({
        nodeDid: "did:key:here",
        agents: [agent("default", "Default")],
        sessions: localSessions,
      }),
      node({
        nodeDid: "did:key:there",
        agents: [agent("reviewer", "Code Reviewer")],
        ...remote,
      }),
    ],
    selection: { nodeDid: selectedNodeDid },
  });
}

describe("a agent on another node", () => {
  it("is named by the node that runs it, not the selected one", () => {
    renderIn(
      twoNodes(),
      <NodeAgentStack nodeDid="did:key:there" agentDid="reviewer" keyboard />,
    );
    expect(
      screen.getByRole("button", { name: "About Code Reviewer agent" }),
    ).toBeInTheDocument();
  });

  it("names a worker's agent by the worker's node", () => {
    const worker = summary({
      sessionId: "worker",
      nodeDid: "did:key:there",
      agentDid: "reviewer",
    });
    renderIn(
      twoNodes(),
      <NodeAgentStack nodeDid="did:key:here" agentDid="default" workers={[worker]} />,
    );
    expect(screen.getByText("Cr")).toBeInTheDocument();
  });

  it("keeps same-named agents on distinct nodes separate from the parent and each other", () => {
    const app = testApp({
      deployments: [
        node({ nodeDid: "did:key:here", agents: [agent("default", "Local Agent")] }),
        node({
          nodeDid: "did:key:there",
          agents: [agent("default", "Remote Reviewer")],
        }),
        node({ nodeDid: "did:key:other", agents: [agent("default", "Third Checker")] }),
      ],
      selection: { nodeDid: "did:key:here" },
    });
    renderIn(
      app,
      <NodeAgentStack
        nodeDid="did:key:here"
        agentDid="default"
        workers={[
          summary({
            sessionId: "first",
            nodeDid: "did:key:there",
            agentDid: "default",
          }),
          summary({
            sessionId: "duplicate",
            nodeDid: "did:key:there",
            agentDid: "default",
          }),
          summary({
            sessionId: "second",
            nodeDid: "did:key:other",
            agentDid: "default",
          }),
        ]}
      />,
    );
    expect(screen.getByText("La")).toBeInTheDocument();
    expect(screen.getAllByText("Rr")).toHaveLength(1);
    expect(screen.getAllByText("Tc")).toHaveLength(1);
  });
});

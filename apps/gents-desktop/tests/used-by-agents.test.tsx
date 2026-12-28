import { cleanup, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  CompactionEditor,
  newCompactionDocument,
} from "../src/ui/screens/agent/CompactionEditor";
import { ToolServicesPanel } from "../src/ui/screens/agent/ToolServicesPanel";
import { renderIn, testApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";

const compaction = {
  compaction_id: "compaction-standard",
  node_did: deployment.nodeDid,
  display_name: "Standard",
};
const agent = deployment.agents[0]!;
const used = {
  ...deployment,
  compactions: [compaction],
  contexts: deployment.contexts.map((c) =>
    c.context_id === agent.contextId
      ? { ...c, compaction_id: compaction.compaction_id }
      : c,
  ),
};

afterEach(cleanup);

describe("what uses a compaction", () => {
  it("names the agents that run with it, each leading to the agent", () => {
    renderIn(testApp(), <CompactionEditor deployment={used} compaction={compaction} />);
    expect(screen.getByText("Used by")).toBeTruthy();
    const link = screen.getByRole("link", { name: agent.displayName });
    expect(link.getAttribute("href")).toContain(encodeURIComponent(agent.agentDid));
  });

  it("says when no agent does, and stays out of a new one", () => {
    const view = renderIn(
      testApp(),
      <CompactionEditor deployment={deployment} compaction={compaction} />,
    );
    expect(screen.getByText("Not used by any agent")).toBeTruthy();
    view.unmount();
    renderIn(
      testApp(),
      <CompactionEditor
        deployment={deployment}
        compaction={newCompactionDocument(deployment)}
        draft={{ onSaved: vi.fn(), onCancel: vi.fn() }}
      />,
    );
    expect(screen.queryByText("Used by")).toBeNull();
  });
});

describe("what uses a remote service", () => {
  const using = {
    ...deployment,
    tools: deployment.tools.map((t) =>
      t.tools_id === "tools-a"
        ? { ...t, remote: { services: [{ mcp_service_id: "service-a" }] } }
        : t,
    ),
  };

  it("names the agents whose tool set reaches it, each leading to the agent", () => {
    renderIn(
      testApp({ deployments: [using] }),
      <ToolServicesPanel deployment={using} item="service-a" />,
    );
    const link = screen.getByRole("link", { name: agent.displayName });
    expect(link.getAttribute("href")).toContain(encodeURIComponent(agent.agentDid));
  });

  it("says when no agent does", () => {
    renderIn(testApp(), <ToolServicesPanel deployment={deployment} item="service-a" />);
    expect(screen.getByText("Not used by any agent")).toBeTruthy();
  });
});

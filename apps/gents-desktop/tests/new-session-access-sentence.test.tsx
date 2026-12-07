import { cleanup, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { NewSession } from "../src/ui/screens/session/NewSession";
import { node, renderIn, testApp } from "./app-fixture";
import { bootstrap, deployment } from "./config-panel-wiring/fixtures";

function show(overrides: Record<string, unknown>) {
  const app = testApp({
    snapshot: { bootstrap, client: { deployments: [node(overrides)] } },
    selection: { nodeDid: deployment.nodeDid, sessionId: null },
  });
  renderIn(app, <NewSession />);
}

afterEach(cleanup);

describe("what the new session says its agent may do", () => {
  it("names the chosen agent's file, command and network access", async () => {
    show({});
    const sentence = await screen.findByText(/Default can/);
    expect(sentence.textContent).toContain("files");
    expect(sentence.textContent).toContain("commands");
    expect(sentence.textContent).toContain("has access to");
  });

  it("says nothing about access the node hasn't told this app, as when it refuses it", async () => {
    show({ agents: [], agentEnvironments: [] });
    await screen.findByTestId("session-screen");
    expect(screen.queryByText(/can …/)).toBeNull();
    expect(screen.queryByText(/has access to/)).toBeNull();
  });
});

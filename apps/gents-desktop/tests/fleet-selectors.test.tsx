import { act } from "@testing-library/react";
import { Profiler } from "react";
import { describe, expect, it } from "vitest";

import type { SessionSummary } from "@source-inc/gents-desktop-client";

import { SessionsScreen } from "../src/ui/screens/SessionsScreen";
import { node, publish, renderIn, testApp } from "./app-fixture";

const AGENT = "did:key:here";

const summary = (sessionId: string, title: string) =>
  ({
    sessionId,
    nodeDid: AGENT,
    requesterDid: null,
    agentDid: null,
    title,
    turnState: null,
    updatedAt: null,
  }) as SessionSummary;

const here = (over: Record<string, unknown> = {}) =>
  node({ nodeDid: AGENT, sessions: [summary("s-1", "one")], ...over });

function commitsOf(app: ReturnType<typeof testApp>, ui: React.ReactElement) {
  let commits = 0;
  renderIn(
    app,
    <Profiler id="probe" onRender={() => (commits += 1)}>
      {ui}
    </Profiler>,
  );
  return () => commits;
}

describe("screens read the fleet by what they show", () => {
  it("a session in scope changing re-renders the sessions list", () => {
    const app = testApp({ deployments: [here()], selection: { nodeDid: AGENT } });
    const commits = commitsOf(app, <SessionsScreen />);
    const before = commits();
    act(() => publish(app, [here({ sessions: [summary("s-1", "renamed")] })]));
    expect(commits()).toBeGreaterThan(before);
  });
});

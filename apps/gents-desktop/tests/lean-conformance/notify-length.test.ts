import { describe, expect, it } from "vitest";
import type { SessionSummary } from "@source-inc/gents-desktop-client";
import {
  sessionKeyOf,
  type FleetState,
  type NodeView,
} from "../../src/hooks/fleetStore";
import type { NotifyKind } from "../../src/ui/lib/notify/events";
import { createTurnClock, heldBack, known } from "../../src/ui/lib/notify/length";
import { loadLeanFamilyCases } from "./leanGenerator";

const NODE = "did:key:node";

type View = {
  time: number;
  present: boolean;
  connected: boolean;
  at_work: boolean;
  request: number;
};

/* the fleet one view shows: the node, and the session on it when listed */
const fleetOf = (view: View): Pick<FleetState, "sessions" | "nodes"> => {
  const session = {
    sessionId: "s",
    nodeDid: NODE,
    requesterDid: null,
    title: "Session s",
    startedBy: null,
    latestRequestId: `r${view.request}`,
    turnState: view.at_work ? "running" : "completed",
  } as SessionSummary;
  return {
    nodes: {
      [NODE]: {
        nodeDid: NODE,
        runtimeConnection: view.connected ? "connected" : "disconnected",
      } as NodeView,
    },
    sessions: view.present ? { [sessionKeyOf(session)]: session } : {},
  };
};

describe("generated notification minimum", () => {
  it("holds back only a finished turn that worked no longer than the minimum, as the model decides", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { kind: NotifyKind; minimum: number; ran: number | null };
      expected: boolean;
    }>("families::client_shell_notify_length_turns::cases()");
    expect(cases).toHaveLength(176);
    for (const { input, expected } of cases)
      expect(
        heldBack(input.kind, input.minimum, input.ran),
        JSON.stringify(input),
      ).toBe(expected);
  }, 600_000);

  it("knows when work began as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: {
        session_before: boolean;
        connected_before: boolean;
        at_work_before: boolean;
      };
      expected: string;
    }>("families::client_shell_notify_length_known::cases()");
    expect(cases).toHaveLength(8);
    for (const { input, expected } of cases)
      expect(
        known(input.session_before, input.connected_before, input.at_work_before),
        JSON.stringify(input),
      ).toBe(expected);
  }, 600_000);

  it("measures a session's work through the turn clock as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { name: string; views: View[] };
      expected: number | null;
    }>("families::client_shell_notify_length_lengths::cases()");
    expect(cases).toHaveLength(9);
    for (const { input, expected } of cases) {
      const [first, ...later] = input.views;
      const last = later.pop()!;
      const clock = createTurnClock(fleetOf(first!), first!.time);
      for (const view of later) clock.advance(fleetOf(view), view.time);
      const key = Object.keys(fleetOf(last).sessions)[0]!;
      expect(clock.ran(key as never, last.time), input.name).toBe(expected);
    }
  }, 600_000);
});

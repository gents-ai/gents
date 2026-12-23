import { expect, it } from "vitest";
import {
  interruptControl,
  interruptRoute,
  preserveFeedback,
} from "../../src/hooks/turnControl";
import { acceptsEscape } from "../../src/ui/screens/activity-status";
import { placement } from "../../src/ui/screens/pendingInputs";
import { loadLeanFamilyCases } from "./leanGenerator";

const phases = {
  idle: "ready",
  active: "turnInProgress",
  awaiting: "awaitingObservation",
  submitting: "submittingRequest",
  blocked: "blocked",
} as const;

it("replays the shared turn, keyboard and placement decisions", async () => {
  const controls = await loadLeanFamilyCases<{
    input: {
      phase: keyof typeof phases;
      turn: string;
      requested: boolean;
      observed: boolean;
    };
    expected: ReturnType<typeof interruptControl>;
  }>("families::client_shell_interrupt_control_control::cases()");
  expect(controls).toHaveLength(5 * 6 * 2 * 2);
  for (const { input, expected } of controls) {
    const turn = input.turn === "waiting_for_claim" ? "waitingForClaim" : input.turn;
    expect(
      interruptControl(phases[input.phase], turn, input.requested, input.observed),
      JSON.stringify(input),
    ).toBe(expected);
  }
  const gestures = await loadLeanFamilyCases<{
    input: {
      handled: boolean;
      composing: boolean;
      modified: boolean;
      repeated: boolean;
    };
    expected: boolean;
  }>("families::client_shell_interrupt_control_accepts_escape::cases()");
  expect(gestures).toHaveLength(16);
  for (const { input, expected } of gestures)
    expect(
      acceptsEscape(input.handled, input.composing, input.modified, input.repeated),
      JSON.stringify(input),
    ).toBe(expected);
  const inputs = await loadLeanFamilyCases<{
    input: Parameters<typeof placement>[0];
    expected: ReturnType<typeof placement>;
  }>("families::client_shell_interrupt_control_placement::cases()");
  expect(inputs).toHaveLength(96);
  for (const { input, expected } of inputs)
    expect(placement(input), JSON.stringify(input)).toBe(expected);
}, 600_000);

it("routes the stop button and dispatch to the same observed owner", async () => {
  type Identity = { node: number; session: number; request: number };
  const wire = ({ node, session, request }: Identity) => ({
    nodeDid: String(node),
    sessionId: String(session),
    requestId: String(request),
  });
  const routes = await loadLeanFamilyCases<{
    input: {
      phase: keyof typeof phases;
      latest: number | null;
      turn: string | null;
      requested: Identity[];
      observed: boolean;
    };
    expected: { owner: Identity | null; button: string };
  }>("families::client_shell_interrupt_control_routing::cases()");
  expect(routes).toHaveLength(420);
  for (const { input, expected } of routes) {
    const actual = interruptRoute(
      phases[input.phase],
      "1",
      {
        nodeDid: "1",
        sessionId: "2",
        latestRequestId: input.latest == null ? null : String(input.latest),
        turnState: input.turn === "waiting_for_claim" ? "waitingForClaim" : input.turn,
        latestRequestOutcome: input.observed
          ? {
              failureReason: null,
              cancelCause: {
                source: "requestInterrupt",
                cause: "userCancelled",
                confidence: "direct",
                evidence: [],
                at: null,
              },
            }
          : null,
      },
      input.requested.map(wire),
    );
    expect(actual, JSON.stringify(input)).toEqual({
      owner: expected.owner ? wire(expected.owner) : null,
      button: expected.button,
    });
  }
}, 600_000);

it("retains confirmed interrupt feedback through a stale refresh", async () => {
  const cases = await loadLeanFamilyCases<{
    input: {
      same_owner: boolean;
      interrupted: boolean;
      observed: boolean;
      incoming_terminal: boolean;
      incoming_observed: boolean;
    };
    expected: boolean;
  }>("families::client_shell_interrupt_control_preserve_feedback::cases()");
  expect(cases).toHaveLength(32);
  for (const { input, expected } of cases)
    expect(
      preserveFeedback(
        input.same_owner,
        input.interrupted,
        input.observed,
        input.incoming_terminal,
        input.incoming_observed,
      ),
      JSON.stringify(input),
    ).toBe(expected);
}, 600_000);

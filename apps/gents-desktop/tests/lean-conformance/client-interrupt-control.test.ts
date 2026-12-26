import { expect, it } from "vitest";
import {
  acceptsPress,
  composerAction,
  interruptControl,
  interruptRoute,
  preserveFeedback,
  steerAction,
  staleTip,
  refreshSoon,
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
  const actions = await loadLeanFamilyCases<{
    input: {
      button: Parameters<typeof composerAction>[0];
      running: boolean;
      draft: boolean;
      prefer_steer: boolean;
    };
    expected: ReturnType<typeof composerAction>;
  }>("families::client_shell_interrupt_control_composer_action::cases()");
  expect(actions).toHaveLength(3 * 2 * 2 * 2);
  for (const { input, expected } of actions)
    expect(
      composerAction(input.button, input.running, input.draft, input.prefer_steer),
      JSON.stringify(input),
    ).toBe(expected);
  const presses = await loadLeanFamilyCases<{
    input: {
      pressed: ReturnType<typeof composerAction>;
      current: ReturnType<typeof composerAction>;
      same_owner: boolean;
      repeated: boolean;
    };
    expected: boolean;
  }>("families::client_shell_interrupt_control_accepts_press::cases()");
  expect(presses).toHaveLength(5 * 5 * 2 * 2);
  for (const { input, expected } of presses)
    expect(
      acceptsPress(input.pressed, input.current, input.same_owner, input.repeated),
      JSON.stringify(input),
    ).toBe(expected);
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
      settled: boolean;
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
        input.settled,
        input.observed,
        input.incoming_terminal,
        input.incoming_observed,
      ),
      JSON.stringify(input),
    ).toBe(expected);
}, 600_000);

it("checks prompt structural reads and the queue fence", async () => {
  const actions = await loadLeanFamilyCases<{
    input: {
      running: boolean;
      local_queue: boolean;
      listed: boolean;
      compatible: boolean;
    };
    expected: string;
  }>("families::client_shell_interrupt_control_steer_action::cases()");
  expect(actions).toHaveLength(16);
  for (const { input: i, expected } of actions)
    expect(steerAction(i.running, i.local_queue, i.listed, i.compatible)).toBe(
      expected,
    );
  const tips = await loadLeanFamilyCases<{
    input: { comparable: boolean; older: boolean; terminal_advance: boolean };
    expected: boolean;
  }>("families::client_shell_interrupt_control_stale_tip::cases()");
  expect(tips).toHaveLength(8);
  for (const { input: i, expected } of tips)
    expect(staleTip(i.comparable, i.older, i.terminal_advance)).toBe(expected);
  const reads = await loadLeanFamilyCases<{
    input: { turn_changed: boolean; advanced: boolean; text_changed: boolean };
    expected: boolean;
  }>("families::client_shell_interrupt_control_refresh_soon::cases()");
  expect(reads).toHaveLength(8);
  for (const { input: i, expected } of reads)
    expect(refreshSoon(i.turn_changed, i.advanced, i.text_changed)).toBe(expected);
}, 600_000);

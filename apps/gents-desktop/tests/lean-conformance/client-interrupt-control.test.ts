import { expect, it } from "vitest";

import {
  acceptsEscape,
  showStop,
  stopPending,
  interruptTarget,
  interruptVisible,
  isStopping,
} from "../../src/ui/screens/activity-status";
import { showPendingInput } from "../../src/ui/screens/pendingInputs";
import { loadLeanFamilyCases, runLeanGeneratorJson } from "./leanGenerator";

const phases = {
  ready: true,
  submittingRequest: true,
  awaitingObservation: true,
  turnInProgress: true,
  blocked: true,
} satisfies Record<Parameters<typeof interruptVisible>[0], true>;

const id = (value: number | null) => (value == null ? null : String(value));

type Selection = {
  phase: Parameters<typeof interruptVisible>[0];
  tracked: number | null;
  latest: number | null;
  turn: string | null;
  visible: boolean;
  target: number | null;
};
type Stop = {
  inFlight: boolean;
  request: number | null;
  latest: number | null;
  observed: boolean;
  requested: number | null;
  stopping: boolean;
};

it("binds Stop visibility, target and pending state to the Lean owner", async () => {
  const cases = await runLeanGeneratorJson<{
    selection: Selection[];
    stopping: Stop[];
  }>(
    "Proofs.Conformance.ClientInterruptControl:olean",
    "Proofs/Conformance/ClientInterruptControl.lean",
  );
  expect(new Set(cases.selection.map((row) => row.phase))).toEqual(
    new Set(Object.keys(phases)),
  );
  expect(cases.selection).toHaveLength(140);
  expect(cases.stopping).toHaveLength(108);
  for (const row of cases.selection) {
    expect(interruptVisible(row.phase, row.turn), JSON.stringify(row)).toBe(
      row.visible,
    );
    expect(
      interruptTarget({
        trackedRequestId: id(row.tracked),
        latestRequestId: id(row.latest),
        turnState: row.turn,
      }),
      JSON.stringify(row),
    ).toBe(id(row.target));
  }
  for (const row of cases.stopping) {
    expect(
      isStopping({
        inFlight: row.inFlight,
        requestId: id(row.request),
        latestRequestId: id(row.latest),
        interruptObserved: row.observed,
        requestedStop: id(row.requested),
      }),
      JSON.stringify(row),
    ).toBe(row.stopping);
  }
}, 300_000);

it("replays the same interrupt and queue decisions as TLC", async () => {
  const controls = await loadLeanFamilyCases<{
    input: { active: boolean; submitting: boolean; running: boolean };
    expected: boolean;
  }>("families::client_shell_interrupt_control_show_stop::cases()");
  expect(controls).toHaveLength(8);
  for (const { input, expected } of controls)
    expect(
      showStop(input.active, input.submitting, input.running),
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
  const stops = await loadLeanFamilyCases<{
    input: {
      in_flight: boolean;
      has_target: boolean;
      requested_here: boolean;
      observed_here: boolean;
    };
    expected: boolean;
  }>("families::client_shell_interrupt_control_stop_pending::cases()");
  const inputs = await loadLeanFamilyCases<{
    input: Parameters<typeof showPendingInput>[0];
    expected: boolean;
  }>("families::client_shell_interrupt_control_show_pending_input::cases()");
  for (const cases of [gestures, stops, inputs]) expect(cases).toHaveLength(16);
  for (const { input, expected } of gestures)
    expect(
      acceptsEscape(input.handled, input.composing, input.modified, input.repeated),
      JSON.stringify(input),
    ).toBe(expected);
  for (const { input, expected } of stops)
    expect(
      stopPending(
        input.in_flight,
        input.has_target,
        input.requested_here,
        input.observed_here,
      ),
      JSON.stringify(input),
    ).toBe(expected);
  for (const { input, expected } of inputs)
    expect(showPendingInput(input), JSON.stringify(input)).toBe(expected);
}, 600_000);

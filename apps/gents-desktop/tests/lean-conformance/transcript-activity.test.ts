import { expect, it } from "vitest";
import { activityLine } from "../../src/ui/screens/activity-status";
import { loadLeanFamilyCases } from "./leanGenerator";

it("replays the colored activity line against every turn and live signal", async () => {
  const cases = await loadLeanFamilyCases<{
    input: {
      turn: string;
      stopping: boolean;
      activity: string;
      signal: Parameters<typeof activityLine>[3];
    };
    expected: ReturnType<typeof activityLine>;
  }>("families::client_inference_observation_activity_line::cases()");
  expect(cases).toHaveLength(6 * 2 * 6 * 3);
  for (const { input, expected } of cases) {
    const turn = input.turn === "waiting_for_claim" ? "waitingForClaim" : input.turn;
    expect(
      activityLine(turn, input.stopping, input.activity, input.signal),
      JSON.stringify(input),
    ).toBe(expected);
  }
}, 600_000);

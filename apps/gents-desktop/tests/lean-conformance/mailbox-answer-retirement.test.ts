import { expect, it } from "vitest";
import { answerReleased, answerRetires } from "../../src/hooks/mailboxAnswerRetirement";
import { loadLeanFamilyCases } from "./leanGenerator";

it("retires a saved answer as the model does", async () => {
  const cases = await loadLeanFamilyCases<{
    input: {
      confirmed: boolean;
      same_client: boolean;
      bound: boolean;
      same: boolean;
      settled: boolean;
    };
    expected: boolean;
  }>("families::client_optimistic_send_answer_retires::cases()");
  expect(cases).toHaveLength(32);
  for (const { input, expected } of cases)
    expect(
      answerRetires(
        input.confirmed,
        input.same_client,
        input.bound,
        input.same,
        input.settled,
      ),
      JSON.stringify(input),
    ).toBe(expected);
}, 600_000);

it("releases a saved answer whose question its node does not hold as the model does", async () => {
  const cases = await loadLeanFamilyCases<{
    input: {
      confirmed: boolean;
      same_client: boolean;
      bound: boolean;
      absent: boolean;
    };
    expected: boolean;
  }>("families::client_optimistic_send_answer_released::cases()");
  expect(cases).toHaveLength(16);
  for (const { input, expected } of cases)
    expect(
      answerReleased(input.confirmed, input.same_client, input.bound, input.absent),
      JSON.stringify(input),
    ).toBe(expected);
}, 600_000);

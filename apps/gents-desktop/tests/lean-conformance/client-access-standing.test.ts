import { describe, expect, it } from "vitest";

import { accessFailure, accessRequestRow } from "../../src/lib/accessStanding";
import { rowOperation } from "../../src/hooks/nodeOperation";
import { loadLeanFamilyCases } from "./leanGenerator";

describe("generated client access standing", () => {
  it("shows each saved answer and connection status as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { saved: string | null; status: string | null };
      expected: { standing: string; action: string };
    }>("families::client_delegation_access_standing::cases()");
    expect(cases).toHaveLength(30);
    for (const { input, expected } of cases) {
      const { standing, action } = accessRequestRow(input.saved, input.status);
      expect({ standing, action }, JSON.stringify(input)).toEqual(expected);
    }
  }, 600_000);

  it("isolates pending operations and failures as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { running: boolean; same_intent: boolean; failed: boolean };
      expected: string;
    }>("families::client_runtime_access_row_operation::cases()");
    expect(cases).toHaveLength(8);
    for (const { input, expected } of cases) {
      expect(
        rowOperation(input.running, input.same_intent, input.failed),
        JSON.stringify(input),
      ).toBe(expected);
    }
  }, 600_000);

  it("tells a declined device to ask again and keeps revocation apart", () => {
    expect(accessFailure("declined", "Shared node")).toBe(
      "Shared node declined this device. Request access again, then ask its owner to approve.",
    );
    expect(accessFailure("revoked", "Shared node")).toBe("Access revoked");
    expect(accessFailure("waiting", "Shared node")).toBeNull();
    expect(accessFailure("approved", "Shared node")).toBeNull();
  });
});

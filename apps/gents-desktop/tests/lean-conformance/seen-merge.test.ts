import { describe, expect, it } from "vitest";

import { joinList } from "../../src/ui/lib/sharedStore";
import { loadLeanFamilyCases } from "./leanGenerator";

describe("generated seen merge", () => {
  it("drives joinList with every Lean case", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { cap: number; own: string[]; stored: string[] };
      expected: { joined: string[] };
    }>("families::seen_merge_opened_join::cases()");
    expect(cases).toHaveLength(12);
    for (const { input, expected } of cases) {
      expect(
        joinList(input.own, input.stored, input.cap),
        JSON.stringify(input),
      ).toEqual(expected.joined);
    }
  }, 600_000);
});

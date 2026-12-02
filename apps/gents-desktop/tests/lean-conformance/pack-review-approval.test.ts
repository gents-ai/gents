import { expect, it } from "vitest";
import type { PackReviewRequest } from "@/lib/packReview";
import { packReviewApproved } from "../../src/ui/screens/packs/review";
import { loadLeanFamilyCases } from "./leanGenerator";

it("carries authority only for the request and preview approved by the person", async () => {
  const cases = await loadLeanFamilyCases<{
    input: { checked: boolean; same_request: boolean; same_authority: boolean };
    expected: boolean;
  }>("families::client_shell_security_pack_review_approval::cases()");
  expect(cases).toHaveLength(8);
  const request: PackReviewRequest = { package: "acme/docs", source: "registry" };
  for (const { input, expected } of cases) {
    const approval = input.checked
      ? { request, authority: "reviewed authority" }
      : null;
    expect(
      packReviewApproved(
        approval,
        input.same_request ? request : { ...request },
        input.same_authority ? "reviewed authority" : "another review's authority",
      ),
      JSON.stringify(input),
    ).toBe(expected);
  }
}, 600_000);

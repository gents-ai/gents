import { describe, expect, it } from "vitest";
import { offeredFilters, readQuery, withFilter } from "@/ui/lib/typedFilters";

describe("filters typed into search", () => {
  it.each([
    ["is:running logs", [{ key: "is", value: "running" }], "logs"],
    [
      'fix agent:"Code Reviewer" it',
      [{ key: "agent", value: "code reviewer" }],
      "fix  it",
    ],
    [
      "IS:Failed node:lap",
      [
        { key: "is", value: "failed" },
        { key: "node", value: "lap" },
      ],
      "",
    ],
    ["agent: notes", [], "notes"],
    ["is:blue", [], "is:blue"],
    ["https://is:running", [], "https://is:running"],
    ["this:failed", [], "this:failed"],
    ["is:constructor", [], "is:constructor"],
  ])("reads %s", (query, filters, text) => {
    expect(readQuery(query)).toEqual({ filters, text });
  });

  it("offers what completes the one being typed", () => {
    const names = { agents: ["Engineer", "Code Reviewer"], nodes: ["Studio"] };
    expect(offeredFilters("", names)).toEqual([]);
    expect(offeredFilters("logs is:f", names)).toEqual(["is:failed", "is:finished"]);
    expect(offeredFilters("agent:", names)).toEqual([
      "agent:Engineer",
      'agent:"Code Reviewer"',
    ]);
    expect(offeredFilters('agent:"code r', names)).toEqual(['agent:"Code Reviewer"']);
    expect(offeredFilters('agent:"Code Reviewer"', names)).toEqual([]);
    expect(offeredFilters("is:failed", names)).toEqual([]);
    expect(offeredFilters("logs", names)).toEqual([]);
  });

  it("puts an offered filter in place of the one being typed", () => {
    expect(withFilter("logs is:f", "is:failed")).toBe("logs is:failed ");
    expect(withFilter("", "agent:")).toBe("agent:");
    expect(withFilter('logs agent:"code r', 'agent:"Code Reviewer"')).toBe(
      'logs agent:"Code Reviewer" ',
    );
    expect(withFilter("agent:co", 'agent:"Code Reviewer"')).toBe(
      'agent:"Code Reviewer" ',
    );
    expect(withFilter("analysis:", "is:")).toBe("analysis: is:");
  });
});

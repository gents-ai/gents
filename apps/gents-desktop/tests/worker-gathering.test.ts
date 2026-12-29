import type { RenderedToolCallView } from "@source-inc/gents-desktop-client";
import { describe, expect, it } from "vitest";

import { gatherWorkers, workerStory } from "@/ui/screens/worker-gathering";

let seq = 0;
const call = (presentation: RenderedToolCallView["presentation"]) =>
  ({
    itemKey: `t${++seq}`,
    toolName: "tool",
    statusKind: "success",
    presentation,
  }) as RenderedToolCallView;

const worker = (action: string, name: string, sessionId: string | null = null) =>
  call({ kind: "agent", action, name, sessionId, description: null, output: null });

const read = (target: string) =>
  call({
    kind: "fileRead",
    operation: "read",
    target,
    returnedCount: null,
    totalCount: null,
    truncated: false,
    body: "",
    fallbackOutput: null,
  });

const gathered = (tools: RenderedToolCallView[]) => [
  ...new Set(gatherWorkers(tools).values()),
];

describe("gathering a worker", () => {
  it("gathers one worker's scattered steps, in order", () => {
    const first = worker("start", "Implementer", "s1");
    const second = worker("message", "Implementer", "s1");
    const third = worker("message", "Implementer", "s1");
    const workers = gathered([first, read("a.rs"), second, read("b.rs"), third]);
    expect(workers).toHaveLength(1);
    expect(workers[0]!.tools).toEqual([first, second, third]);
  });

  it("keeps inspection out of a worker conversation", () => {
    const read = worker("read", "Reviewer", "s1");
    expect(gathered([worker("start", "Reviewer", "s1"), read])).toEqual([]);
    expect(gathered([read, worker("read", "Reviewer", "s1")])).toEqual([]);
  });

  it("keeps two workers apart", () => {
    const workers = gathered([
      worker("start", "Implementer", "s1"),
      worker("start", "Reviewer", "s2"),
      worker("message", "Implementer", "s1"),
      worker("message", "Reviewer", "s2"),
    ]);
    expect(workers.map((w) => w.key)).toEqual(["s1", "s2"]);
  });

  it("keeps two sessions of the same agent apart, and leaves a lone call alone", () => {
    const workers = gathered([
      worker("start", "Reviewer", "s1"),
      worker("start", "Reviewer", "s2"),
      worker("message", "Reviewer", "s1"),
    ]);
    expect(workers).toHaveLength(1);
    expect(workers[0]!.tools).toHaveLength(2);
  });

  it("gathers nothing from calls that reach no worker twice", () => {
    expect(gathered([])).toEqual([]);
    expect(gathered([read("a.rs"), worker("start", "Solo", "s9")])).toEqual([]);
  });

  it.each([
    ["running", "stopping"],
    ["error", "couldn’t stop"],
    ["success", "interrupted"],
  ])("reports an interrupt with status %s in the grouped story", (statusKind, verb) => {
    expect(
      workerStory([
        worker("start", "Reviewer"),
        { ...worker("interrupt", "Reviewer"), statusKind },
      ]),
    ).toBe(`started · ${verb}`);
  });

  it("tells the worker's story in the order it happened", () => {
    const story = workerStory([
      worker("start", "Implementer", "s1"),
      worker("message", "Implementer", "s1"),
      worker("message", "Implementer", "s1"),
    ]);
    expect(story).toBe("started · messaged ×2");
  });
});

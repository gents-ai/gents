/* The chunk arms behind JITTER_CHUNK: how many characters each streamed token carries
   (base 1-12, big1 12-48, big2 48-200). Pure: no browser. The `base` arm must reproduce the
   default stream exactly (the one recorded in fixtures/run2-subset); big1 and big2 change only
   the characters per token. Each check has a must-fire case
   and a must-not-fire partner. */

import { describe, expect, it } from "vitest";

import { CHUNK_ARMS } from "./thresholds";
import { parseChunkArm, plan, scriptFor } from "./script";

const mixed = scriptFor("mixed-v1");

/* the planner waits 2 ms inside a burst and 20 ms or more after its last token */
const burstSizes = (sends: { waitMs: number }[]): number[] => {
  const sizes: number[] = [];
  let run = 0;
  for (const s of sends) {
    run += 1;
    if (s.waitMs !== 2) {
      sizes.push(run);
      run = 0;
    }
  }
  return sizes;
};

describe("chunk arms: the base arm is the default stream (identity)", () => {
  it("must fire: the default plan for mixed-v1 seed 1 has 257 sends, the figure in the fixtures/run2-subset meta", () => {
    expect(mixed.sends(1)).toHaveLength(257);
  });

  it("must not fire: an explicit base arm gives the same sends as the default, token for token", () => {
    expect(plan(mixed.text, 1, "base")).toEqual(plan(mixed.text, 1));
    expect(mixed.sends(7, "base")).toEqual(mixed.sends(7));
  });

  it("the sends rebuild the script text exactly, in every arm", () => {
    for (const arm of ["base", "big1", "big2"] as const) {
      const sends = mixed.sends(3, arm);
      expect(sends.map((s) => s.text).join("")).toBe(mixed.text);
    }
  });
});

describe("chunk arms: characters per token", () => {
  const tokens = (arm: keyof typeof CHUNK_ARMS) =>
    mixed.sends(5, arm).map((s) => s.text.length);
  /* the last token may be cut short by the end of the text, so it is left out */
  const interior = (arm: keyof typeof CHUNK_ARMS) => tokens(arm).slice(0, -1);

  it("must fire: every interior token of big1 is 12 to 48 characters", () => {
    const sizes = interior("big1");
    expect(
      sizes.every((n) => n >= CHUNK_ARMS.big1.min && n <= CHUNK_ARMS.big1.max),
    ).toBe(true);
  });

  it("must not fire: base tokens are never longer than 12, so a big1 run is distinguishable from base", () => {
    expect(Math.max(...interior("base"))).toBeLessThanOrEqual(12);
    expect(interior("base").some((n) => n > 12)).toBe(false);
  });

  it("must fire: every interior token of big2 is 48 to 200 characters", () => {
    const sizes = interior("big2");
    expect(
      sizes.every((n) => n >= CHUNK_ARMS.big2.min && n <= CHUNK_ARMS.big2.max),
    ).toBe(true);
  });

  it("must not fire: a big2 token is never shorter than 48 characters, so big1 is not big2", () => {
    expect(interior("big1").some((n) => n < 48)).toBe(true);
  });

  it("the arms order by size: the mean token grows base, big1, big2", () => {
    const mean = (xs: number[]) => xs.reduce((n, x) => n + x, 0) / xs.length;
    expect(mean(tokens("base"))).toBeLessThan(mean(tokens("big1")));
    expect(mean(tokens("big1"))).toBeLessThan(mean(tokens("big2")));
  });

  it("bursts keep their 1 to 8 token size in every arm (a burst ends at a wait other than 2 ms)", () => {
    for (const arm of ["base", "big1", "big2"] as const) {
      const sizes = burstSizes(mixed.sends(5, arm));
      expect(sizes.length).toBeGreaterThan(0);
      expect(sizes.every((n) => n >= 1 && n <= 8)).toBe(true);
    }
  });

  it("must not fire: a nine-token burst is found and fails the range, so the check can fail", () => {
    const nine = Array.from({ length: 9 }, (_, k) => ({
      text: "x",
      waitMs: k === 8 ? 40 : 2,
      kind: "token" as const,
    }));
    expect(burstSizes(nine)).toEqual([9]);
    expect(burstSizes(nine).every((n) => n <= 8)).toBe(false);
  });
});

describe("parseChunkArm: JITTER_CHUNK is one known name, never guessed", () => {
  it("must fire: each known name parses to itself", () => {
    expect(parseChunkArm("base")).toBe("base");
    expect(parseChunkArm("big1")).toBe("big1");
    expect(parseChunkArm("big2")).toBe("big2");
  });

  it("must not fire: unset or empty means base (the default)", () => {
    expect(parseChunkArm(undefined)).toBe("base");
    expect(parseChunkArm("")).toBe("base");
  });

  it("must not fire: an unknown name is refused, not defaulted", () => {
    expect(() => parseChunkArm("big3")).toThrow(/JITTER_CHUNK must be one of/);
    expect(() => parseChunkArm("BASE")).toThrow();
    expect(() => parseChunkArm("big1,big2")).toThrow();
  });
});

import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it } from "vitest";

import {
  MEASURED_SPEC_WEIGHTS,
  assignSpecsToShards,
  buildShardIgnorePattern,
  discoverPlaywrightSpecs,
  parseShardSpec,
  predictedShardWallSeconds,
  specWeight,
} from "./playwright/shards";

const PLAYWRIGHT_DIR = join(dirname(fileURLToPath(import.meta.url)), "playwright");

describe("Playwright CI shard assignment", () => {
  it("partitions every discovered spec into pairwise-disjoint shards with 100% coverage", () => {
    const specs = discoverPlaywrightSpecs(PLAYWRIGHT_DIR);
    expect(specs.length).toBeGreaterThan(0);

    for (const total of [1, 2, 3, 6, 8]) {
      const shards = assignSpecsToShards(specs, total);
      expect(shards).toHaveLength(total);

      const seen = new Set<string>();
      for (const shard of shards) {
        expect(shard.length).toBeGreaterThan(0);
        for (const spec of shard) {
          expect(seen.has(spec), `duplicate spec ${spec} for total=${total}`).toBe(
            false,
          );
          seen.add(spec);
        }
      }

      expect([...seen].sort()).toEqual([...specs].sort());
    }
  });

  it("is deterministic and independent of input order", () => {
    const specs = discoverPlaywrightSpecs(PLAYWRIGHT_DIR);
    const forward = assignSpecsToShards(specs, 6);
    const reversed = assignSpecsToShards([...specs].reverse(), 6);
    const rotated = assignSpecsToShards([...specs.slice(17), ...specs.slice(0, 17)], 6);

    expect(reversed).toEqual(forward);
    expect(rotated).toEqual(forward);
  });

  it("automatically assigns newly added unmeasured specs and ignores stale weight entries", () => {
    const discovered = [
      ...discoverPlaywrightSpecs(PLAYWRIGHT_DIR),
      "brand-new-chromium.spec.ts",
      "transcript-brand-new-webkit.spec.ts",
    ];
    const shards = assignSpecsToShards(discovered, 6, {
      ...MEASURED_SPEC_WEIGHTS,
      "deleted-stale-spec.spec.ts": { webkit: 999, chromium: 999 },
    });

    const flat = shards.flat();
    expect(flat).toContain("brand-new-chromium.spec.ts");
    expect(flat).toContain("transcript-brand-new-webkit.spec.ts");
    expect(flat).not.toContain("deleted-stale-spec.spec.ts");
    expect(new Set(flat).size).toBe(discovered.length);
  });

  it("balances predicted 2-worker wall-clock across all 6 shards", () => {
    const specs = discoverPlaywrightSpecs(PLAYWRIGHT_DIR);
    const shards = assignSpecsToShards(specs, 6);
    const predictedWalls = shards.map((shard) => {
      const load = shard.reduce(
        (acc, spec) => {
          const weight = specWeight(spec);
          return {
            webkit: acc.webkit + weight.webkit,
            chromium: acc.chromium + weight.chromium,
          };
        },
        { webkit: 0, chromium: 0 },
      );
      return predictedShardWallSeconds(load);
    });

    const slowest = Math.max(...predictedWalls);
    const fastest = Math.min(...predictedWalls);
    expect(slowest / fastest).toBeLessThan(1.1);
  });

  it("builds a shard ignore pattern that excludes exactly the other shards' specs", () => {
    const specs = discoverPlaywrightSpecs(PLAYWRIGHT_DIR);
    const shards = assignSpecsToShards(specs, 6);

    for (const selected of shards) {
      const ignore = buildShardIgnorePattern(specs, selected);
      expect(ignore).not.toBeNull();
      const selectedSet = new Set(selected);

      for (const spec of specs) {
        const posixPath = `/checkout/transcript-worktree/apps/gents-desktop/tests/playwright/${spec}`;
        const winPath = `C:\\checkout\\apps\\gents-desktop\\tests\\playwright\\${spec.replaceAll("/", "\\")}`;
        expect(ignore?.test(posixPath), `${spec} (posix)`).toBe(!selectedSet.has(spec));
        expect(ignore?.test(winPath), `${spec} (win)`).toBe(!selectedSet.has(spec));
      }
    }

    expect(buildShardIgnorePattern(specs, specs)).toBeNull();
  });

  it("validates DESKTOP_UI_E2E_SHARD values", () => {
    expect(parseShardSpec(undefined)).toBeNull();
    expect(parseShardSpec("")).toBeNull();
    expect(parseShardSpec("  ")).toBeNull();
    expect(parseShardSpec("1/6")).toEqual({ current: 1, total: 6 });
    expect(parseShardSpec("6/6")).toEqual({ current: 6, total: 6 });
    expect(() => parseShardSpec("0/6")).toThrow();
    expect(() => parseShardSpec("7/6")).toThrow();
    expect(() => parseShardSpec("1/0")).toThrow();
    expect(() => parseShardSpec("abc")).toThrow();
  });
});

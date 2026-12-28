import { readdirSync } from "node:fs";
import { join } from "node:path";

export type ShardSpec = {
  readonly current: number;
  readonly total: number;
};

export type SpecWeight = {
  readonly webkit: number;
  readonly chromium: number;
};

/* matched against the whole path: anchored to the file name, so a checkout
   folder named transcript-... does not match every spec */
export const WEBKIT_DESKTOP_SPEC_PATTERN =
  /(?:^|[\\/])(?:transcript-[^\\/]*|turn-changes|editor-sheet-wheel|sessions-window|plugin-window-packs|ux-sandbox|attachments|composer-chips|composer-history|mobile-interactions|onboarding-layout|mailbox-stack)\.spec\.ts$/;

/* Optional per-spec median CPU-seconds sampled on hosted ubuntu-latest CI
   runners (runs 52166276838, 52165433688, 52167513388). Membership always
   comes from scanning tests/playwright/*.spec.ts; unmeasured specs fall back
   to fallbackSpecWeight and deleted specs here are ignored. */
export const MEASURED_SPEC_WEIGHTS: Readonly<Record<string, SpecWeight>> = {
  "active-node.spec.ts": { webkit: 0, chromium: 16 },
  "attachments.spec.ts": { webkit: 21, chromium: 79 },
  "browser-see-through.spec.ts": { webkit: 0, chromium: 8 },
  "chat-delivery.spec.ts": { webkit: 0, chromium: 46 },
  "composer-chips.spec.ts": { webkit: 59, chromium: 140 },
  "composer-history.spec.ts": { webkit: 36, chromium: 149 },
  "composer-no-autocorrect.spec.ts": { webkit: 0, chromium: 12 },
  "desktop-first-run.spec.ts": { webkit: 0, chromium: 156 },
  "desktop-shell.spec.ts": { webkit: 0, chromium: 357 },
  "desktop-window-size.spec.ts": { webkit: 0, chromium: 78 },
  "editor-sheet-wheel.spec.ts": { webkit: 17, chromium: 20 },
  "goal-delivery.spec.ts": { webkit: 0, chromium: 44 },
  "long-transcript.spec.ts": { webkit: 0, chromium: 15 },
  "mailbox-delivery.spec.ts": { webkit: 0, chromium: 46 },
  "mailbox-stack.spec.ts": { webkit: 36, chromium: 89 },
  "mobile-interactions.spec.ts": { webkit: 29, chromium: 40 },
  "onboarding-layout.spec.ts": { webkit: 9, chromium: 14 },
  "own-viewport-guard.spec.ts": { webkit: 0, chromium: 8 },
  "panel-picker.spec.ts": { webkit: 0, chromium: 9 },
  "plugin-window-packs.spec.ts": { webkit: 15, chromium: 79 },
  "remote-config-readonly.spec.ts": { webkit: 0, chromium: 10 },
  "sessions-window.spec.ts": { webkit: 32, chromium: 88 },
  "settings.spec.ts": { webkit: 0, chromium: 29 },
  "sidebar-hide-resize.spec.ts": { webkit: 0, chromium: 48 },
  "sidebar-hover-popups.spec.ts": { webkit: 0, chromium: 37 },
  "sidebar-narrow.spec.ts": { webkit: 0, chromium: 18 },
  "storage-recovery.spec.ts": { webkit: 0, chromium: 12 },
  "text-selection.spec.ts": { webkit: 0, chromium: 13 },
  "transcript-compaction.spec.ts": { webkit: 4, chromium: 14 },
  "transcript-day-markers.spec.ts": { webkit: 3, chromium: 11 },
  "transcript-dock.spec.ts": { webkit: 73, chromium: 41 },
  "transcript-find-cost.spec.ts": { webkit: 0, chromium: 0 },
  "transcript-find.spec.ts": { webkit: 36, chromium: 35 },
  "transcript-follow.spec.ts": { webkit: 123, chromium: 67 },
  "transcript-group-header.spec.ts": { webkit: 39, chromium: 18 },
  "transcript-intent.spec.ts": { webkit: 60, chromium: 0 },
  "transcript-notices.spec.ts": { webkit: 30, chromium: 61 },
  "transcript-older-pages.spec.ts": { webkit: 96, chromium: 40 },
  "transcript-open-at-message.spec.ts": { webkit: 17, chromium: 11 },
  "transcript-return.spec.ts": { webkit: 24, chromium: 12 },
  "transcript-scroll-cost.spec.ts": { webkit: 80, chromium: 44 },
  "transcript-thinking.spec.ts": { webkit: 8, chromium: 7 },
  "transcript-touch-repin.spec.ts": { webkit: 5, chromium: 4 },
  "transcript-touch.spec.ts": { webkit: 6, chromium: 6 },
  "transcript-turn-end.spec.ts": { webkit: 22, chromium: 19 },
  "transcript-turns.spec.ts": { webkit: 44, chromium: 27 },
  "transcript-wheel.spec.ts": { webkit: 21, chromium: 16 },
  "transcript-window.spec.ts": { webkit: 86, chromium: 30 },
  "turn-changes.spec.ts": { webkit: 54, chromium: 184 },
  "ux-sandbox.spec.ts": { webkit: 24, chromium: 62 },
};

const FALLBACK_WEBKIT_SPEC_WEIGHT: SpecWeight = { webkit: 30, chromium: 32 };
const FALLBACK_CHROMIUM_SPEC_WEIGHT: SpecWeight = { webkit: 0, chromium: 18 };

function compareCodepoint(left: string, right: string): number {
  return left < right ? -1 : left > right ? 1 : 0;
}

export function parseShardSpec(raw: string | undefined): ShardSpec | null {
  const trimmed = raw?.trim() ?? "";
  if (!trimmed) {
    return null;
  }
  const match = /^(\d+)\/(\d+)$/.exec(trimmed);
  if (!match) {
    throw new Error(
      `Invalid DESKTOP_UI_E2E_SHARD "${raw}": expected "<current>/<total>"`,
    );
  }
  const current = Number(match[1]);
  const total = Number(match[2]);
  if (total < 1 || current < 1 || current > total) {
    throw new Error(
      `Invalid DESKTOP_UI_E2E_SHARD "${raw}": expected 1 <= current <= total`,
    );
  }
  return { current, total };
}

export function discoverPlaywrightSpecs(testDir: string): string[] {
  const specs: string[] = [];

  function walk(dir: string, prefix: string): void {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
      if (entry.isDirectory()) {
        walk(join(dir, entry.name), rel);
      } else if (entry.isFile() && entry.name.endsWith(".spec.ts")) {
        specs.push(rel);
      }
    }
  }

  walk(testDir, "");
  return specs.sort(compareCodepoint);
}

export function fallbackSpecWeight(spec: string): SpecWeight {
  return WEBKIT_DESKTOP_SPEC_PATTERN.test(spec)
    ? FALLBACK_WEBKIT_SPEC_WEIGHT
    : FALLBACK_CHROMIUM_SPEC_WEIGHT;
}

export function specWeight(
  spec: string,
  weights: Readonly<Record<string, SpecWeight>> = MEASURED_SPEC_WEIGHTS,
): SpecWeight {
  return weights[spec] ?? fallbackSpecWeight(spec);
}

/* Under CI's workers: 2 with webkit-desktop scheduled first at workers: 1,
   one worker runs WebKit while the other runs Chromium, then both drain the
   remaining Chromium work. */
export function predictedShardWallSeconds(load: SpecWeight): number {
  return Math.max(load.webkit, (load.webkit + load.chromium) / 2);
}

export function assignSpecsToShards(
  specs: readonly string[],
  totalShards: number,
  weights: Readonly<Record<string, SpecWeight>> = MEASURED_SPEC_WEIGHTS,
): string[][] {
  if (!Number.isInteger(totalShards) || totalShards < 1) {
    throw new Error(`totalShards must be a positive integer, got ${totalShards}`);
  }

  const ordered = [...new Set(specs)].sort((left, right) => {
    const leftWeight = specWeight(left, weights);
    const rightWeight = specWeight(right, weights);
    const totalDiff =
      rightWeight.webkit +
      rightWeight.chromium -
      (leftWeight.webkit + leftWeight.chromium);
    if (totalDiff !== 0) {
      return totalDiff;
    }
    const webkitDiff = rightWeight.webkit - leftWeight.webkit;
    if (webkitDiff !== 0) {
      return webkitDiff;
    }
    return compareCodepoint(left, right);
  });

  const shards: string[][] = Array.from({ length: totalShards }, () => []);
  const loads = Array.from({ length: totalShards }, () => ({
    webkit: 0,
    chromium: 0,
  }));

  for (const spec of ordered) {
    const weight = specWeight(spec, weights);
    let bestIndex = 0;
    let bestWall = Infinity;
    let bestTotal = Infinity;
    let bestWebkit = Infinity;

    for (let index = 0; index < totalShards; index += 1) {
      const candidate = {
        webkit: loads[index].webkit + weight.webkit,
        chromium: loads[index].chromium + weight.chromium,
      };
      const wall = predictedShardWallSeconds(candidate);
      const total = candidate.webkit + candidate.chromium;
      if (
        wall < bestWall ||
        (wall === bestWall && total < bestTotal) ||
        (wall === bestWall && total === bestTotal && candidate.webkit < bestWebkit)
      ) {
        bestIndex = index;
        bestWall = wall;
        bestTotal = total;
        bestWebkit = candidate.webkit;
      }
    }

    shards[bestIndex].push(spec);
    loads[bestIndex].webkit += weight.webkit;
    loads[bestIndex].chromium += weight.chromium;
  }

  for (const shard of shards) {
    shard.sort(compareCodepoint);
  }
  return shards;
}

function escapeSpecPath(spec: string): string {
  return spec.replace(/[.*+?^${}()|[\]\\]/g, "\\$&").replaceAll("/", "[\\\\/]");
}

export function buildShardIgnorePattern(
  allSpecs: readonly string[],
  selectedSpecs: readonly string[],
): RegExp | null {
  const selected = new Set(selectedSpecs);
  const excluded = allSpecs.filter((spec) => !selected.has(spec));
  if (excluded.length === 0) {
    return null;
  }
  const alternatives = excluded.map(escapeSpecPath).join("|");
  return new RegExp(`(?:^|[\\\\/])tests[\\\\/]playwright[\\\\/](?:${alternatives})$`);
}

export function shardIgnorePatternForEnv(
  testDir: string,
  rawShard: string | undefined,
): RegExp | null {
  const shard = parseShardSpec(rawShard);
  if (!shard) {
    return null;
  }
  const allSpecs = discoverPlaywrightSpecs(testDir);
  const shards = assignSpecsToShards(allSpecs, shard.total);
  return buildShardIgnorePattern(allSpecs, shards[shard.current - 1]);
}

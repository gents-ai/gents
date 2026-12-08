/* The summariser on the run-2 fixture subset: real analysis files from an older recording
   format, made before the device-pixel fields existed. The bounce tables must be
   byte-identical to golden-old-summary.md; the device-pixel sections are appended after them.
   Runs in a git-ignored scratch copy, never in the fixture folder. */

import { execFileSync } from "node:child_process";
import {
  cpSync,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const fixture = join(here, "fixtures", "run2-subset");
const script = join(here, "summarize.mjs");
const scratch = join(here, "..", "..", "test-results", "devicePixels-summarize-test");

const copyFixture = (name: string): string => {
  const dir = join(scratch, name);
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(scratch, { recursive: true });
  cpSync(fixture, dir, { recursive: true });
  return dir;
};

const runSummarize = (dir: string) =>
  execFileSync(process.execPath, [script, dir], { encoding: "utf8" });

afterAll(() => {
  rmSync(scratch, { recursive: true, force: true });
});

describe("summarize.mjs on the run-2 fixture subset", () => {
  it("the bounce tables are byte-identical to the golden summary", () => {
    const dir = copyFixture("old");
    runSummarize(dir);
    const md = readFileSync(join(dir, "summary.md"), "utf8");
    const golden = readFileSync(join(fixture, "golden-old-summary.md"), "utf8");
    expect(md.startsWith(golden)).toBe(true);
  });

  it("the new section renders on run-2 logs, which carry no device-pixel fields", () => {
    const dir = copyFixture("none");
    runSummarize(dir);
    const md = readFileSync(join(dir, "summary.md"), "utf8");
    expect(md).toContain("## Device-pixel checks per cell");
    expect(md).toContain("No run in this folder carries the device-pixel fields");
    expect(md).toContain("## Text committed per frame, by chunk arm");
    expect(md).toContain("No run in this folder carries chunk growth");
  });

  it("a run with device-pixel fields adds a row to the new table and leaves the old tables unchanged", () => {
    const dir = copyFixture("with-cells");
    const runFile = join(dir, "runs", "P1__rm-on__webkit__dev__a__r0.analysis.json");
    const analysis = JSON.parse(readFileSync(runFile, "utf8"));
    analysis.analysis.devicePixels = {
      dsf: 1.25,
      unitPx: 0.8,
      followFloor: 0,
      eligibleFrames: 100,
      excluded: {},
      judgedShare: 0.9,
      inconclusive: false,
      wholeList: {
        unexplained: { sub: 1, devicePx: 2, large: 0, total: 3 },
        explained: { sub: 0, devicePx: 0, large: 0, total: 0 },
        noTarget: 0,
        clamped: 0,
        unexplainedPerSec: 0.5,
        explainedPerSec: 0,
        unexplainedOnWriteFrames: 3,
        unexplainedWriteShare: 1,
        shimmers: 0,
        shimmersPerSec: 0,
      },
      contentShift: { rectEvents: 0, listOffsetEvents: 0 },
      scroll: {
        idleEvents: 0,
        followResidual: {
          n: 5,
          median: 0,
          p05: -0.8,
          p95: 0,
          maxAbs: 0.8,
          maxAbsMinusFloor: 0.8,
        },
        backwardSteps: 0,
        unrecordedMoves: 0,
      },
      writes: {
        total: 4,
        byWriter: { reconcile: 4 },
        withReadback: 4,
        snapped: 2,
        big: 0,
        maxAbsDiff: 0.8,
        pingPong: 0,
        perDelivery: 1,
      },
      rowFlips: { flips: 0, rowsBelowMoved: 0 },
      footExcursions: 0,
      chunk: {
        pairs: 40,
        charsPerFrame: { median: 12, p90: 36, max: 48 },
        shareGrowing: 0.5,
        deliveriesPerFrame: { mean: 1.5, max: 3 },
        sentPerFrame: { median: 12, p90: 36, max: 48 },
      },
    };
    analysis.meta.chunk = "big1";
    writeFileSync(runFile, JSON.stringify(analysis));
    runSummarize(dir);
    const md = readFileSync(join(dir, "summary.md"), "utf8");
    const golden = readFileSync(join(fixture, "golden-old-summary.md"), "utf8");
    expect(md.startsWith(golden)).toBe(true);
    expect(md).toContain("| P1 | on | webkit | dev | 1 | 0.900 | 0 | 1/2/0 | 0.500 |");
    /* the chunk row is keyed by the cell and the chunk arm the run carries */
    expect(md).toContain(
      "| P1 | on | webkit | dev | chunk big1 | 1 | 40 | 12.0 | 36.0 | 48.0 | 0.500 | 1.50 | 3 | 12.0 | 36.0 | 48.0 |",
    );
    expect(existsSync(join(dir, "summary.json"))).toBe(true);
  });
});

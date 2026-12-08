/* The runner's entry point (run.sh bundles it with esbuild; it starts no browser).

   list    --matrix small|full --subset all|headline [--cells a,b]   one line per cell, then "# total"
   keys    --matrix ... --subset ... [--cells ...]                   each floor key and its idle control
   floors  --runs DIR --key KEY                                      the floor environment lines for one key

   The logic is in floors.ts (pure, unit-tested). */

import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

import { cellsFor, floorLines, keyLines, listLines } from "./floors";
import type { Subset } from "./cell-plan";

function arg(name: string): string | undefined {
  const i = process.argv.indexOf(name);
  return i >= 0 ? process.argv[i + 1] : undefined;
}

function cellsFromArgs() {
  const matrix = arg("--matrix") === "full" ? "full" : "small";
  const subset: Subset = arg("--subset") === "headline" ? "headline" : "all";
  const cells = arg("--cells");
  return cellsFor(
    matrix,
    subset,
    cells
      ? cells
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean)
      : undefined,
  );
}

function runFloors(): string[] {
  const dir = arg("--runs");
  const key = arg("--key");
  if (!dir || !key) throw new Error("floors needs --runs DIR --key KEY");
  const runs: string[][] = [];
  for (const name of readdirSync(dir)) {
    if (!name.endsWith(".jsonl")) continue;
    runs.push(
      readFileSync(join(dir, name), "utf8")
        .split("\n")
        .filter((line) => line.trim() !== ""),
    );
  }
  return floorLines(runs, key);
}

const command = process.argv[2];
try {
  let out: string[];
  if (command === "list") out = listLines(cellsFromArgs());
  else if (command === "keys") out = keyLines(cellsFromArgs());
  else if (command === "floors") out = runFloors();
  else throw new Error("usage: floors-cli.ts list|keys|floors ...");
  for (const line of out) console.log(line);
} catch (error) {
  console.error((error as Error).message);
  process.exit(2);
}

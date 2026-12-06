import { spawnSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { RELEASE_RE, checkBumpPreconditions, planBump } from "./carriers.mjs";

const DEFAULT_ROOT = fileURLToPath(new URL("../..", import.meta.url));
const PROTOCOL_BOUNDARY = "1.0.0-rc2";
const USAGE =
  "usage: scripts/bump-version.sh [--dry-run] [--verify] [--root DIR] NEW_VERSION";

let renameImpl = renameSync;

export function __setRename(fn) {
  renameImpl = fn ?? renameSync;
}

function parseArgs(args) {
  const options = { dryRun: false, verify: false, root: DEFAULT_ROOT };
  const positional = [];
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    if (arg === "--dry-run") options.dryRun = true;
    else if (arg === "--verify") options.verify = true;
    else if (arg === "--root") {
      if (index + 1 >= args.length) return null;
      index += 1;
      options.root = resolve(args[index]);
    } else if (arg.startsWith("--")) return null;
    else positional.push(arg);
  }
  if (positional.length !== 1) return null;
  options.newVersion = positional[0];
  return options;
}

function releaseKey(version) {
  const [, major, minor, patch, rc] = RELEASE_RE.exec(version);
  return [
    Number(major),
    Number(minor),
    Number(patch),
    rc === undefined ? Infinity : Number(rc),
  ];
}

function isAbove(version, boundary) {
  const left = releaseKey(version);
  const right = releaseKey(boundary);
  for (let index = 0; index < 4; index += 1) {
    if (left[index] !== right[index]) return left[index] > right[index];
  }
  return false;
}

function removeAll(paths) {
  for (const path of paths) rmSync(path, { force: true });
}

function runVerify(root) {
  const cargo = spawnSync(
    "cargo",
    ["metadata", "--locked", "--offline", "--format-version", "1"],
    { cwd: root, stdio: ["ignore", "ignore", "inherit"] },
  );
  if (cargo.status !== 0) {
    console.error(
      "verify failed: cargo metadata --locked --offline --format-version 1",
    );
    return false;
  }
  const lockPath = join(root, "package-lock.json");
  const saved = readFileSync(lockPath);
  const npm = spawnSync(
    "npm",
    ["install", "--package-lock-only", "--ignore-scripts", "--offline"],
    { cwd: root, stdio: ["ignore", "ignore", "inherit"] },
  );
  const after = readFileSync(lockPath);
  if (npm.status !== 0 || !after.equals(saved)) {
    writeFileSync(lockPath, saved);
    console.error(
      "verify failed: npm install --package-lock-only --ignore-scripts --offline",
    );
    return false;
  }
  return true;
}

export function runBump(args) {
  const options = parseArgs(args);
  if (!options) {
    console.error(USAGE);
    return 2;
  }
  const { root, newVersion, dryRun, verify } = options;

  let problems;
  try {
    problems = checkBumpPreconditions(root, newVersion);
  } catch (error) {
    console.error(`refused: ${error.message}`);
    return 1;
  }
  if (problems.length > 0) {
    for (const problem of problems) console.error(`refused: ${problem}`);
    if (problems.some((problem) => !problem.startsWith("NEW_VERSION "))) {
      console.error("fix the drift first");
    }
    return 1;
  }

  let plan;
  try {
    plan = planBump(root, newVersion);
  } catch (error) {
    console.error(`refused: ${error.message}`);
    return 1;
  }
  console.log(`bump-version: ${plan.oldVersion} -> ${plan.newVersion}`);
  for (const file of plan.files) {
    console.log(`  ${file.path}  ${file.changes} field(s)`);
  }
  if (dryRun) {
    console.log(`${plan.files.length} files would change`);
    return 0;
  }

  const temps = plan.files.map((file) => join(root, file.path) + ".bump-tmp");
  const staged = [];
  try {
    for (const file of plan.files) {
      const target = join(root, file.path);
      const temp = `${target}.bump-tmp`;
      staged.push(temp);
      writeFileSync(temp, file.after);
      chmodSync(temp, statSync(target).mode & 0o777);
    }
  } catch (error) {
    removeAll(staged);
    console.error(`write failed: ${error.message}`);
    return 1;
  }

  const renamed = [];
  let failure = null;
  for (const file of plan.files) {
    const target = join(root, file.path);
    try {
      renameImpl(`${target}.bump-tmp`, target);
      renamed.push(file);
    } catch (error) {
      failure = { file, error };
      break;
    }
  }
  if (failure) {
    const failedRollback = [];
    for (const file of renamed.reverse()) {
      const target = join(root, file.path);
      const temp = `${target}.bump-tmp`;
      try {
        writeFileSync(temp, file.before);
        chmodSync(temp, statSync(target).mode & 0o777);
        renameImpl(temp, target);
      } catch {
        failedRollback.push(file.path);
      }
    }
    removeAll(temps);
    if (failedRollback.length > 0) {
      console.error(
        `rollback failed for: ${failedRollback.join(", ")}; restore them with git checkout -- ${failedRollback.join(" ")}`,
      );
      return 1;
    }
    console.error(
      `write failed: ${failure.file.path}: ${failure.error.message}`,
    );
    return 1;
  }

  console.log(`${plan.files.length} files changed`);
  if (verify) {
    if (!runVerify(root)) return 1;
  } else {
    console.log(
      "verify: run cargo metadata --locked --offline --format-version 1",
    );
    console.log(
      "verify: run npm install --package-lock-only --ignore-scripts --offline, then check package-lock.json is unchanged",
    );
  }
  console.log("next: update CHANGELOG.md by hand (not done by the script)");
  console.log("next: make gate");
  console.log("next: node scripts/check-desktop-package-boundaries.mjs");
  if (isAbove(newVersion, PROTOCOL_BOUNDARY)) {
    console.log(
      `next: ${newVersion} is above ${PROTOCOL_BOUNDARY}; the update manifest requires RUNTIME_PROTOCOL_VERSION (the bump does not edit it)`,
    );
  }
  return 0;
}

if (
  process.argv[1] &&
  existsSync(process.argv[1]) &&
  import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href
) {
  process.exitCode = runBump(process.argv.slice(2));
}

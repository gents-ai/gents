import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  EXEMPT_MEMBERS,
  listCarrierFiles,
  readWorkspaceVersion,
} from "./carriers.mjs";

export const REAL_ROOT = fileURLToPath(new URL("../..", import.meta.url));

// The tests run against copies of the real tree, so they take the lockstep
// version from the workspace Cargo.toml instead of hard-coding it; a release
// bump then never leaves the tests behind.
export const CURRENT_VERSION = readWorkspaceVersion(REAL_ROOT);
if (!CURRENT_VERSION) {
  throw new Error("Cargo.toml has no [workspace.package] version");
}

// The next version after `version`: rcN -> rc(N+1), X.Y.Z -> X.Y.(Z+1).
export function nextVersion(version) {
  const match = /^(\d+)\.(\d+)\.(\d+)(?:-rc(\d+))?$/.exec(version);
  if (!match) throw new Error(`cannot derive the next version of "${version}"`);
  const [, major, minor, patch, rc] = match;
  if (rc !== undefined) return `${major}.${minor}.${patch}-rc${Number(rc) + 1}`;
  return `${major}.${minor}.${Number(patch) + 1}`;
}

export function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

export function makeScratch() {
  const scratch = mkdtempSync(join(tmpdir(), "version-lockstep-"));
  const files = [
    ...listCarrierFiles(REAL_ROOT),
    ...EXEMPT_MEMBERS.map((dir) => `${dir}/Cargo.toml`),
  ];
  for (const path of files) {
    if (!existsSync(join(REAL_ROOT, path))) continue;
    mkdirSync(dirname(join(scratch, path)), { recursive: true });
    copyFileSync(join(REAL_ROOT, path), join(scratch, path));
  }
  return scratch;
}

export function removeScratch(scratch) {
  rmSync(scratch, { recursive: true, force: true });
}

export function mutate(root, path, change) {
  const file = join(root, path);
  const before = readFileSync(file, "utf8");
  const after = change(before);
  if (after === before) throw new Error(`mutation of ${path} changed nothing`);
  writeFileSync(file, after);
}

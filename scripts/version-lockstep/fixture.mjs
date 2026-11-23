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
import { EXEMPT_MEMBERS, listCarrierFiles } from "./carriers.mjs";

export const REAL_ROOT = fileURLToPath(new URL("../..", import.meta.url));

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

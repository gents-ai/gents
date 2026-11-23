import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";

export const INTERNAL_PREFIX = "@source-inc/gents-desktop-";
export const DEP_SECTIONS = [
  "dependencies",
  "peerDependencies",
  "devDependencies",
  "optionalDependencies",
];
export const RELEASE_RE =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-rc(0|[1-9]\d*))?$/;
export const EXEMPT_MEMBERS = [
  "crates/gents-callbacks/fixture_create_workspace",
  "crates/gents-lenses/fixture_add_label",
];

const U32_MAX = 4294967295;

function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function sectionBody(text, header) {
  const heading = new RegExp(`^${escapeRegExp(header)}[ \\t]*\\r?$`, "m").exec(
    text,
  );
  if (!heading) return null;
  const headingEnd = text.indexOf("\n", heading.index);
  if (headingEnd === -1) return { start: text.length, end: text.length };
  const start = headingEnd + 1;
  const next = /^\[/m.exec(text.slice(start));
  return { start, end: next ? start + next.index : text.length };
}

export function isRelease(version) {
  const match = RELEASE_RE.exec(version);
  if (!match) return false;
  return match
    .slice(1)
    .every((part) => part === undefined || Number(part) <= U32_MAX);
}

export function parseWorkspaceVersion(text) {
  const body = sectionBody(text, "[workspace.package]");
  if (!body) return null;
  const line = /^version[ \t]*=[ \t]*"([^"\n]*)"[ \t\r]*$/m.exec(
    text.slice(body.start, body.end),
  );
  if (!line) return null;
  const start = body.start + line.index;
  return { value: line[1], start, end: start + line[0].length };
}

export function readWorkspaceVersion(root) {
  const text = readFileSync(join(root, "Cargo.toml"), "utf8");
  return parseWorkspaceVersion(text)?.value ?? null;
}

export function workspaceMembers(root) {
  const text = readFileSync(join(root, "Cargo.toml"), "utf8");
  const body = sectionBody(text, "[workspace]");
  const list = body
    ? /^members[ \t]*=[ \t]*\[([\s\S]*?)\]/m.exec(
        text.slice(body.start, body.end),
      )
    : null;
  if (!list) return [];
  const dirs = [...list[1].replace(/#.*$/gm, "").matchAll(/"([^"]+)"/g)].map(
    (match) => match[1],
  );
  return dirs.map((dir) => {
    if (/[*?[]/.test(dir)) {
      throw new Error(
        `Cargo.toml workspace member "${dir}" is a glob; only explicit members are supported`,
      );
    }
    const exempt = EXEMPT_MEMBERS.includes(dir);
    let manifest;
    try {
      manifest = readFileSync(join(root, dir, "Cargo.toml"), "utf8");
    } catch (error) {
      return {
        dir,
        name: undefined,
        inherits: false,
        exempt,
        error: error.message,
      };
    }
    const pkg = sectionBody(manifest, "[package]");
    const pkgText = pkg ? manifest.slice(pkg.start, pkg.end) : "";
    return {
      dir,
      name: /^name[ \t]*=[ \t]*"([^"]+)"/m.exec(pkgText)?.[1],
      inherits:
        /^version\.workspace[ \t]*=[ \t]*true[ \t]*(#.*)?$/m.test(pkgText) ||
        /^version[ \t]*=[ \t]*\{[ \t]*workspace[ \t]*=[ \t]*true[ \t]*\}/m.test(
          pkgText,
        ),
      exempt,
    };
  });
}

export function cargoLockEntries(text) {
  const entries = [];
  let current = null;
  text.split("\n").forEach((raw, index) => {
    const line = raw.replace(/\r$/, "");
    if (line === "[[package]]") {
      current = {
        name: undefined,
        version: undefined,
        hasSource: false,
        line: undefined,
      };
      entries.push(current);
      return;
    }
    if (current === null) return;
    const name = /^name = "([^"]*)"$/.exec(line);
    if (name && current.name === undefined) current.name = name[1];
    const version = /^version = "([^"]*)"$/.exec(line);
    if (version && current.version === undefined) {
      current.version = version[1];
      current.line = index;
    }
    if (line.startsWith("source = ")) current.hasSource = true;
  });
  return entries;
}

function* internalSlots(obj) {
  for (const section of DEP_SECTIONS) {
    const deps = obj?.[section];
    if (!deps || typeof deps !== "object") continue;
    for (const dep of Object.keys(deps)) {
      if (dep.startsWith(INTERNAL_PREFIX)) {
        yield { holder: deps, key: dep, path: `${section}.${dep}` };
      }
    }
  }
  function* walk(value, path) {
    if (!value || typeof value !== "object" || Array.isArray(value)) return;
    for (const dep of Object.keys(value)) {
      const next = `${path}.${dep}`;
      if (dep.startsWith(INTERNAL_PREFIX)) {
        yield { holder: value, key: dep, path: next };
      }
      yield* walk(value[dep], next);
    }
  }
  yield* walk(obj?.overrides, "overrides");
}

export function internalSpecifiers(obj) {
  return [...internalSlots(obj)].map((slot) => [
    slot.path,
    slot.holder[slot.key],
  ]);
}

const byPath = (a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0);

export function listCarriers(root) {
  const carriers = [];
  const add = (path, kind, legacy, bumped) =>
    carriers.push({ path, kind, legacy, bumped });
  const subdirs = (base) =>
    existsSync(join(root, base)) ? readdirSync(join(root, base)).sort() : [];

  add("Cargo.toml", "cargo-root", true, true);
  for (const member of workspaceMembers(root)) {
    if (!member.exempt) {
      add(`${member.dir}/Cargo.toml`, "cargo-member", false, false);
    }
  }
  add("Cargo.lock", "cargo-lock", false, true);
  add("package.json", "package", true, true);
  for (const base of ["packages", "apps"]) {
    for (const entry of subdirs(base)) {
      const path = `${base}/${entry}/package.json`;
      if (existsSync(join(root, path))) {
        add(path, "package", path !== "apps/review-demo/package.json", true);
      }
    }
  }
  add("package-lock.json", "lock", false, true);
  for (const entry of subdirs("apps")) {
    const path = `apps/${entry}/src-tauri/tauri.conf.json`;
    if (existsSync(join(root, path))) add(path, "tauri", true, true);
  }
  for (const entry of subdirs("core-packs")) {
    const path = `core-packs/${entry}/manifest.json`;
    if (existsSync(join(root, path))) add(path, "coreManifest", false, true);
  }
  return carriers.sort(byPath);
}

export function listCarrierFiles(root) {
  return listCarriers(root).map((carrier) => carrier.path);
}

function readText(root, path, problems) {
  try {
    return readFileSync(join(root, path), "utf8");
  } catch (error) {
    problems.push(`${path} cannot be read: ${error.message}`);
    return undefined;
  }
}

function readJson(root, path, problems) {
  const text = readText(root, path, problems);
  if (text === undefined) return undefined;
  try {
    return JSON.parse(text);
  } catch (error) {
    problems.push(`${path} is not valid JSON: ${error.message}`);
    return undefined;
  }
}

function valueProblem(path, field, value, expected) {
  if (value === expected) return null;
  const found =
    value === undefined
      ? "<missing>"
      : typeof value === "string"
        ? value
        : JSON.stringify(value);
  return `${path} ${field} ${found} != ${expected}`;
}

export function collectVersionProblems(root, expected, { includeLegacy }) {
  const problems = [];
  if (!isRelease(expected)) {
    problems.push(
      `Cargo.toml [workspace.package] version "${expected}" is not MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-rcN`,
    );
  }
  const carriers = listCarriers(root);
  const members = new Map(
    workspaceMembers(root).map((member) => [member.dir, member]),
  );
  const add = (problem) => {
    if (problem) problems.push(problem);
  };

  for (const carrier of carriers) {
    if (carrier.legacy && !includeLegacy) continue;
    const { path, kind } = carrier;

    if (kind === "package" || kind === "tauri" || kind === "coreManifest") {
      const obj = readJson(root, path, problems);
      if (obj === undefined) continue;
      add(valueProblem(path, "version", obj?.version, expected));
      if (kind === "package") {
        for (const [field, value] of internalSpecifiers(obj)) {
          add(valueProblem(path, field, value, expected));
        }
      }
    } else if (kind === "lock") {
      const lock = readJson(root, path, problems);
      if (lock === undefined) continue;
      add(valueProblem(path, "version", lock?.version, expected));
      const packages = lock?.packages ?? {};
      for (const key of Object.keys(packages)) {
        if (key !== "" && key.includes("node_modules/")) continue;
        const entry = packages[key];
        add(
          valueProblem(
            path,
            `packages["${key}"].version`,
            entry?.version,
            expected,
          ),
        );
        for (const [field, value] of internalSpecifiers(entry)) {
          add(
            valueProblem(path, `packages["${key}"].${field}`, value, expected),
          );
        }
      }
      for (const other of carriers) {
        if (other.kind !== "package" || other.path === "package.json") continue;
        const dir = other.path.slice(0, -"/package.json".length);
        if (!Object.hasOwn(packages, dir)) {
          problems.push(`package-lock.json packages["${dir}"] is missing`);
        }
      }
    } else if (kind === "cargo-member") {
      const dir = path.slice(0, -"/Cargo.toml".length);
      const member = members.get(dir);
      if (member?.error) {
        problems.push(`${path} cannot be read: ${member.error}`);
      } else if (!member?.inherits) {
        problems.push(
          `${path} [package] version must be version.workspace = true`,
        );
      }
    } else if (kind === "cargo-root") {
      const text = readText(root, path, problems);
      if (text === undefined) continue;
      add(
        valueProblem(
          path,
          "[workspace.package] version",
          parseWorkspaceVersion(text)?.value,
          expected,
        ),
      );
    } else if (kind === "cargo-lock") {
      const text = readText(root, path, problems);
      if (text === undefined) continue;
      const entries = cargoLockEntries(text);
      for (const member of members.values()) {
        if (member.exempt || member.error) continue;
        const matches = entries.filter(
          (entry) => entry.name === member.name && !entry.hasSource,
        );
        if (matches.length !== 1) {
          problems.push(
            `Cargo.lock has ${matches.length} entries for workspace member ${member.name}, expected 1`,
          );
        } else {
          add(
            valueProblem(
              path,
              `[${member.name}].version`,
              matches[0].version,
              expected,
            ),
          );
        }
      }
    }
  }
  if (!carriers.some((carrier) => carrier.kind === "coreManifest")) {
    problems.push("core-packs: no */manifest.json found");
  }
  return problems;
}

export function bumpCargoToml(text, oldVersion, newVersion) {
  const found = parseWorkspaceVersion(text);
  if (!found || found.value !== oldVersion) {
    throw new Error(
      `[workspace.package] version is "${found ? found.value : "<missing>"}", expected "${oldVersion}"`,
    );
  }
  const line = text
    .slice(found.start, found.end)
    .replace(`"${oldVersion}"`, `"${newVersion}"`);
  return {
    text: text.slice(0, found.start) + line + text.slice(found.end),
    changes: 1,
  };
}

export function bumpCargoLock(text, memberNames, oldVersion, newVersion) {
  const lines = text.split("\n");
  let changes = 0;
  for (const entry of cargoLockEntries(text)) {
    if (
      !entry.hasSource &&
      memberNames.includes(entry.name) &&
      entry.version === oldVersion
    ) {
      lines[entry.line] = lines[entry.line].replace(
        `"${oldVersion}"`,
        `"${newVersion}"`,
      );
      changes += 1;
    }
  }
  if (changes !== memberNames.length) {
    throw new Error(
      `Cargo.lock changed ${changes} member entries, expected ${memberNames.length}`,
    );
  }
  return { text: lines.join("\n"), changes };
}

export function expectedJsonEdit(kind, parsed, oldVersion, newVersion) {
  const out = structuredClone(parsed);
  if (out?.version === oldVersion) out.version = newVersion;
  if (kind === "package") {
    for (const slot of internalSlots(out)) {
      if (slot.holder[slot.key] === oldVersion) {
        slot.holder[slot.key] = newVersion;
      }
    }
  }
  if (kind === "lock") {
    for (const key of Object.keys(out?.packages ?? {})) {
      if (key !== "" && key.includes("node_modules/")) continue;
      const entry = out.packages[key];
      if (entry?.version === oldVersion) entry.version = newVersion;
      for (const slot of internalSlots(entry)) {
        if (slot.holder[slot.key] === oldVersion) {
          slot.holder[slot.key] = newVersion;
        }
      }
    }
  }
  return out;
}

export function bumpJsonText(kind, text, oldVersion, newVersion) {
  const token = new RegExp(`"${escapeRegExp(oldVersion)}"`, "g");
  const changes = text.match(token)?.length ?? 0;
  const newText = text.replace(token, `"${newVersion}"`);
  const expected = expectedJsonEdit(
    kind,
    JSON.parse(text),
    oldVersion,
    newVersion,
  );
  if (!isDeepStrictEqual(JSON.parse(newText), expected)) {
    throw new Error(
      `replacing "${oldVersion}" changed fields beyond the expected edit`,
    );
  }
  return { text: newText, changes };
}

export function checkBumpPreconditions(root, newVersion) {
  const problems = [];
  if (!isRelease(newVersion)) {
    problems.push(
      `NEW_VERSION "${newVersion}" is not MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-rcN`,
    );
  }
  const current = readWorkspaceVersion(root);
  if (current === null) {
    problems.push("Cargo.toml [workspace.package] version not found");
    return problems;
  }
  if (newVersion === current) {
    problems.push(`NEW_VERSION "${newVersion}" equals the current version`);
  }
  problems.push(
    ...collectVersionProblems(root, current, { includeLegacy: true }),
  );
  return problems;
}

export function planBump(root, newVersion) {
  const oldVersion = readWorkspaceVersion(root);
  const memberNames = workspaceMembers(root)
    .filter((member) => !member.exempt)
    .map((member) => member.name);
  const files = [];
  for (const carrier of listCarriers(root).filter((item) => item.bumped)) {
    const { path, kind } = carrier;
    const before = readFileSync(join(root, path), "utf8");
    let result;
    try {
      if (kind === "cargo-root") {
        result = bumpCargoToml(before, oldVersion, newVersion);
      } else if (kind === "cargo-lock") {
        result = bumpCargoLock(before, memberNames, oldVersion, newVersion);
      } else {
        result = bumpJsonText(kind, before, oldVersion, newVersion);
      }
    } catch (error) {
      throw new Error(`${path}: ${error.message}`);
    }
    if (result.text !== before) {
      files.push({
        path,
        kind,
        before,
        after: result.text,
        changes: result.changes,
      });
    }
  }
  return { oldVersion, newVersion, files };
}

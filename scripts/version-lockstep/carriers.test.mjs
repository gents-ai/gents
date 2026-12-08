import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import {
  EXEMPT_MEMBERS,
  INTERNAL_PREFIX,
  bumpCargoLock,
  bumpCargoToml,
  bumpJsonText,
  cargoLockEntries,
  collectVersionProblems,
  internalSpecifiers,
  isRelease,
  listCarriers,
  listCarrierFiles,
  parseWorkspaceVersion,
  readWorkspaceVersion,
  workspaceMembers,
} from "./carriers.mjs";
import {
  CURRENT_VERSION,
  REAL_ROOT,
  escapeRegExp,
  makeScratch,
  mutate,
  nextVersion,
  removeScratch,
} from "./fixture.mjs";

const OLD = CURRENT_VERSION;
const NEXT = nextVersion(OLD);
const OLD_RE = escapeRegExp(OLD);
const LOOSE = { includeLegacy: false };

function withScratch(run) {
  const scratch = makeScratch();
  try {
    return run(scratch);
  } finally {
    removeScratch(scratch);
  }
}

function editJson(root, path, edit) {
  mutate(
    root,
    path,
    (text) => `${JSON.stringify(edit(JSON.parse(text)), null, 2)}\n`,
  );
}

function replaceOnce(text, pattern, replacement) {
  const next = text.replace(pattern, replacement);
  assert.notEqual(next, text, `pattern not found: ${pattern}`);
  return next;
}

function carriersOfKind(kind) {
  return listCarriers(REAL_ROOT).filter((carrier) => carrier.kind === kind);
}

function nonExemptMembers(root) {
  return workspaceMembers(root).filter((member) => !member.exempt);
}

test("the real tree reads as one lockstep version", () => {
  assert.equal(readWorkspaceVersion(REAL_ROOT), OLD);
  assert.deepEqual(
    collectVersionProblems(REAL_ROOT, OLD, { includeLegacy: true }),
    [],
  );
  assert.deepEqual(collectVersionProblems(REAL_ROOT, OLD, LOOSE), []);
});

test("parseWorkspaceVersion returns null when only a later section has a version", () => {
  const text =
    '[workspace.package]\nedition = "2021"\n\n[dependencies]\nversion = "9.9.9"\n';
  assert.equal(parseWorkspaceVersion(text), null);
});

test("parseWorkspaceVersion ignores a version line in an earlier section", () => {
  const text =
    `[package]\nversion = "0.1.0"\n\n[workspace.package]\nedition = "2021"\nversion = "${OLD}"\n`;
  assert.equal(parseWorkspaceVersion(text).value, OLD);
});

test("isRelease accepts the Release grammar and refuses everything else", () => {
  for (const version of [
    "1.0.0",
    "1.0.0-rc3",
    "1.0.0-rc0",
    "0.0.0",
    "4294967295.0.0",
    "1.0.0-rc4294967295",
  ]) {
    assert.equal(isRelease(version), true, version);
  }
  for (const version of [
    "1.1.0-beta.1",
    "1.0.0-rc",
    "1.0.0-rc01",
    "01.0.0",
    "1.0",
    "v1.0.0",
    "1.0.0+b1",
    "1.0.0-rc2.1",
    "1.0.4294967296",
    "1.0.0-rc4294967296",
    "",
    "1.0.0 ",
  ]) {
    assert.equal(isRelease(version), false, version);
  }
});

test("workspaceMembers flags exempt members and every other member inherits", () => {
  const members = workspaceMembers(REAL_ROOT);
  assert.deepEqual(
    members
      .filter((member) => member.exempt)
      .map((member) => member.dir)
      .sort(),
    [...EXEMPT_MEMBERS].sort(),
  );
  assert.ok(members.length > EXEMPT_MEMBERS.length);
  for (const member of members.filter((item) => !item.exempt)) {
    assert.equal(member.inherits, true, member.dir);
    assert.ok(member.name, member.dir);
  }
});

test("a glob workspace member throws the verbatim message", () => {
  withScratch((scratch) => {
    mutate(scratch, "Cargo.toml", (text) =>
      replaceOnce(text, /^members = \[/m, 'members = [\n    "crates/*",'),
    );
    assert.throws(() => workspaceMembers(scratch), {
      message:
        'Cargo.toml workspace member "crates/*" is a glob; only explicit members are supported',
    });
  });
});

test("cargoLockEntries reads names, versions and sources by line", () => {
  const text =
    '[[package]]\nname = "gents-protocol"\nversion = "1.0.0-rc2"\n\n[[package]]\nname = "noq"\nversion = "1.4.0"\nsource = "registry+x"\n';
  assert.deepEqual(cargoLockEntries(text), [
    { name: "gents-protocol", version: "1.0.0-rc2", hasSource: false, line: 2 },
    { name: "noq", version: "1.4.0", hasSource: true, line: 6 },
  ]);
});

test("every non-exempt member has exactly one workspace lock entry in the real tree", () => {
  const lock = cargoLockEntries(
    readFileSync(join(REAL_ROOT, "Cargo.lock"), "utf8"),
  );
  const names = nonExemptMembers(REAL_ROOT).map((member) => member.name);
  for (const name of names) {
    assert.equal(
      lock.filter((entry) => entry.name === name && !entry.hasSource).length,
      1,
      name,
    );
  }
});

test("the inventory has one carrier of each singleton kind and one per member", () => {
  const carriers = listCarriers(REAL_ROOT);
  const paths = carriers.map((carrier) => carrier.path);
  assert.deepEqual(paths, [...paths].sort());
  for (const kind of ["cargo-root", "cargo-lock", "lock"]) {
    assert.equal(carriersOfKind(kind).length, 1, kind);
  }
  assert.equal(
    carriersOfKind("cargo-member").length,
    nonExemptMembers(REAL_ROOT).length,
  );
  assert.ok(carriersOfKind("coreManifest").length >= 1);
  assert.equal(
    carriers.filter((carrier) => carrier.bumped).length,
    carriers.length - carriersOfKind("cargo-member").length,
  );
});

test("exempt fixtures, the source-less lock entry and iOS files are never carriers", () => {
  const files = listCarrierFiles(REAL_ROOT);
  for (const dir of EXEMPT_MEMBERS) {
    assert.equal(files.includes(`${dir}/Cargo.toml`), false, dir);
  }
  assert.equal(
    files.some((path) => path.startsWith("third_party/")),
    false,
  );
  assert.equal(
    files.some((path) => path.includes("gen/apple")),
    false,
  );
});

test("internalSpecifiers finds only the internal package names", () => {
  const found = internalSpecifiers({
    dependencies: { [`${INTERNAL_PREFIX}ui`]: OLD, react: "19.0.0" },
    overrides: { lib: { [`${INTERNAL_PREFIX}tokens`]: OLD } },
  });
  assert.deepEqual(found, [
    ["dependencies.@source-inc/gents-desktop-ui", OLD],
    ["overrides.lib.@source-inc/gents-desktop-tokens", OLD],
  ]);
});

test("a package specifier is reported at its field path", () => {
  withScratch((scratch) => {
    editJson(scratch, "apps/review-demo/package.json", (obj) => {
      obj.dependencies["@source-inc/gents-desktop-ui"] = "1.0.0-rc1";
      return obj;
    });
    assert.deepEqual(collectVersionProblems(scratch, OLD, LOOSE), [
      `apps/review-demo/package.json dependencies.@source-inc/gents-desktop-ui 1.0.0-rc1 != ${OLD}`,
    ]);
  });
});

test("a local core-pack manifest version is reported", () => {
  withScratch((scratch) => {
    editJson(scratch, "core-packs/pack_builder/manifest.json", (obj) => ({
      ...obj,
      version: "9.9.9",
    }));
    assert.deepEqual(collectVersionProblems(scratch, OLD, LOOSE), [
      `core-packs/pack_builder/manifest.json version 9.9.9 != ${OLD}`,
    ]);
  });
});

test("the review-demo version is reported", () => {
  withScratch((scratch) => {
    editJson(scratch, "apps/review-demo/package.json", (obj) => ({
      ...obj,
      version: "1.0.0-rc1",
    }));
    assert.deepEqual(collectVersionProblems(scratch, OLD, LOOSE), [
      `apps/review-demo/package.json version 1.0.0-rc1 != ${OLD}`,
    ]);
  });
});

test("the root package.json version is reported when legacy carriers are checked", () => {
  withScratch((scratch) => {
    editJson(scratch, "package.json", (obj) => ({ ...obj, version: "9.9.9" }));
    assert.deepEqual(
      collectVersionProblems(scratch, OLD, { includeLegacy: true }),
      [`package.json version 9.9.9 != ${OLD}`],
    );
    assert.deepEqual(collectVersionProblems(scratch, OLD, LOOSE), []);
  });
});

test("a tauri.conf.json version is reported", () => {
  withScratch((scratch) => {
    const path = carriersOfKind("tauri")[0].path;
    editJson(scratch, path, (obj) => ({ ...obj, version: "1.0.0-rc1" }));
    assert.deepEqual(
      collectVersionProblems(scratch, OLD, { includeLegacy: true }),
      [`${path} version 1.0.0-rc1 != ${OLD}`],
    );
  });
});

test("the package-lock top-level version is reported", () => {
  withScratch((scratch) => {
    editJson(scratch, "package-lock.json", (obj) => ({
      ...obj,
      version: "1.0.0-rc1",
    }));
    assert.deepEqual(collectVersionProblems(scratch, OLD, LOOSE), [
      `package-lock.json version 1.0.0-rc1 != ${OLD}`,
    ]);
  });
});

test("a package-lock workspace entry version is reported", () => {
  withScratch((scratch) => {
    editJson(scratch, "package-lock.json", (obj) => {
      obj.packages["apps/review-demo"].version = "1.0.0-rc1";
      return obj;
    });
    assert.deepEqual(collectVersionProblems(scratch, OLD, LOOSE), [
      `package-lock.json packages["apps/review-demo"].version 1.0.0-rc1 != ${OLD}`,
    ]);
  });
});

test("a package-lock workspace specifier is reported", () => {
  withScratch((scratch) => {
    const lock = JSON.parse(
      readFileSync(join(scratch, "package-lock.json"), "utf8"),
    );
    const [key, entry] = Object.entries(lock.packages).find(
      ([name, item]) =>
        name !== "" &&
        !name.includes("node_modules/") &&
        internalSpecifiers(item).length > 0,
    );
    const [path] = internalSpecifiers(entry)[0];
    const [section, dependency] = [
      path.slice(0, path.indexOf(".")),
      path.slice(path.indexOf(".") + 1),
    ];
    editJson(scratch, "package-lock.json", (obj) => {
      obj.packages[key][section][dependency] = "1.0.0-rc1";
      return obj;
    });
    assert.deepEqual(collectVersionProblems(scratch, OLD, LOOSE), [
      `package-lock.json packages["${key}"].${path} 1.0.0-rc1 != ${OLD}`,
    ]);
  });
});

test("a missing package-lock workspace entry is reported", () => {
  withScratch((scratch) => {
    editJson(scratch, "package-lock.json", (obj) => {
      delete obj.packages["apps/review-demo"];
      return obj;
    });
    assert.deepEqual(collectVersionProblems(scratch, OLD, LOOSE), [
      'package-lock.json packages["apps/review-demo"] is missing',
    ]);
  });
});

test("a Cargo.lock member entry at the wrong version is reported", () => {
  withScratch((scratch) => {
    const name = nonExemptMembers(scratch)[0].name;
    mutate(scratch, "Cargo.lock", (text) => {
      const lines = text.split("\n");
      const entry = cargoLockEntries(text).find(
        (item) => item.name === name && !item.hasSource,
      );
      lines[entry.line] = 'version = "1.0.0-rc1"';
      return lines.join("\n");
    });
    assert.deepEqual(collectVersionProblems(scratch, OLD, LOOSE), [
      `Cargo.lock [${name}].version 1.0.0-rc1 != ${OLD}`,
    ]);
  });
});

test("a Cargo.lock member with no workspace entry is reported", () => {
  withScratch((scratch) => {
    const name = nonExemptMembers(scratch)[0].name;
    mutate(scratch, "Cargo.lock", (text) => {
      const lines = text.split("\n");
      const index = lines.findIndex((line) => line === `name = "${name}"`);
      lines[index] = `name = "${name}-renamed"`;
      return lines.join("\n");
    });
    assert.deepEqual(collectVersionProblems(scratch, OLD, LOOSE), [
      `Cargo.lock has 0 entries for workspace member ${name}, expected 1`,
    ]);
  });
});

test("a member that lost version.workspace = true is reported", () => {
  withScratch((scratch) => {
    const dir = nonExemptMembers(scratch)[0].dir;
    mutate(scratch, `${dir}/Cargo.toml`, (text) =>
      replaceOnce(text, /^version\.workspace = true/m, `version = "${OLD}"`),
    );
    assert.deepEqual(collectVersionProblems(scratch, OLD, LOOSE), [
      `${dir}/Cargo.toml [package] version must be version.workspace = true`,
    ]);
  });
});

test("a workspace version that differs from the lockstep version is reported", () => {
  withScratch((scratch) => {
    mutate(scratch, "Cargo.toml", (text) =>
      replaceOnce(text, new RegExp(`^version = "${OLD_RE}"$`, "m"), 'version = "1.0.0-rc1"'),
    );
    assert.deepEqual(
      collectVersionProblems(scratch, OLD, { includeLegacy: true }),
      [`Cargo.toml [workspace.package] version 1.0.0-rc1 != ${OLD}`],
    );
  });
});

test("a missing workspace version is reported as missing", () => {
  withScratch((scratch) => {
    mutate(scratch, "Cargo.toml", (text) =>
      replaceOnce(text, new RegExp(`^version = "${OLD_RE}"\\n`, "m"), ""),
    );
    assert.deepEqual(
      collectVersionProblems(scratch, OLD, { includeLegacy: true }),
      [`Cargo.toml [workspace.package] version <missing> != ${OLD}`],
    );
  });
});

test("no core-pack manifests is reported", () => {
  withScratch((scratch) => {
    for (const carrier of carriersOfKind("coreManifest")) {
      rmSync(join(scratch, carrier.path));
    }
    assert.deepEqual(collectVersionProblems(scratch, OLD, LOOSE), [
      "core-packs: no */manifest.json found",
    ]);
  });
});

test("a workspace version outside the Release grammar is reported first", () => {
  withScratch((scratch) => {
    const problems = collectVersionProblems(scratch, "1.1.0-beta.1", LOOSE);
    assert.equal(
      problems[0],
      'Cargo.toml [workspace.package] version "1.1.0-beta.1" is not MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-rcN',
    );
  });
});

test("bumpJsonText refuses a decoy token outside the expected fields", () => {
  const text = JSON.stringify(
    { version: OLD, dependencies: { "left-pad": OLD } },
    null,
    2,
  );
  assert.throws(() => bumpJsonText("package", text, OLD, NEXT), {
    message: `replacing "${OLD}" changed fields beyond the expected edit`,
  });
});

test("bumpJsonText leaves a longer version token alone", () => {
  const text = `{\n  "version": "${OLD}0"\n}\n`;
  assert.deepEqual(bumpJsonText("tauri", text, OLD, NEXT), {
    text,
    changes: 0,
  });
});

test("bumpCargoToml and bumpCargoLock change exactly the expected lines", () => {
  const toml = readFileSync(join(REAL_ROOT, "Cargo.toml"), "utf8");
  const result = bumpCargoToml(toml, OLD, NEXT);
  assert.equal(result.changes, 1);
  assert.equal(parseWorkspaceVersion(result.text).value, NEXT);
  assert.equal(result.text.length, toml.length - OLD.length + NEXT.length);

  const lock = readFileSync(join(REAL_ROOT, "Cargo.lock"), "utf8");
  const members = nonExemptMembers(REAL_ROOT).map((member) => member.name);
  const bumped = bumpCargoLock(lock, members, OLD, NEXT);
  assert.equal(bumped.changes, members.length);
  assert.throws(
    () => bumpCargoLock(lock, [...members, "no-such-member"], OLD, NEXT),
    {
      message: `Cargo.lock changed ${members.length} member entries, expected ${members.length + 1}`,
    },
  );
});

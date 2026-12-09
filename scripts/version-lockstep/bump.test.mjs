import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import {
  collectVersionProblems,
  listCarriers,
  listCarrierFiles,
} from "./carriers.mjs";
import { __setRename, runBump } from "./bump.mjs";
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
const NEW = nextVersion(OLD);
const OLD_RE = escapeRegExp(OLD);
const NEW_RE = escapeRegExp(NEW);
const BUMP = join(REAL_ROOT, "scripts/version-lockstep/bump.mjs");
const WRAPPER = join(REAL_ROOT, "scripts/bump-version.sh");
const FILES = listCarrierFiles(REAL_ROOT);

function withScratch(run) {
  const scratch = makeScratch();
  try {
    return run(scratch);
  } finally {
    removeScratch(scratch);
  }
}

function cli(root, args) {
  return spawnSync(process.execPath, [BUMP, "--root", root, ...args], {
    encoding: "utf8",
  });
}

function snapshot(root) {
  return Object.fromEntries(
    FILES.map((path) => [path, readFileSync(join(root, path), "utf8")]),
  );
}

function quiet(run) {
  const errors = [];
  const logs = [];
  const originalError = console.error;
  const originalLog = console.log;
  console.error = (...args) => errors.push(args.join(" "));
  console.log = (...args) => logs.push(args.join(" "));
  try {
    return { code: run(), errors, logs };
  } finally {
    console.error = originalError;
    console.log = originalLog;
  }
}

test("a bump to the next version writes exactly the bumped set, reads as lockstep, and reverses cleanly", () => {
  withScratch((scratch) => {
    const before = snapshot(scratch);
    const result = cli(scratch, [NEW]);
    assert.equal(result.status, 0, result.stderr);
    assert.deepEqual(
      collectVersionProblems(scratch, NEW, { includeLegacy: true }),
      [],
    );
    const after = snapshot(scratch);
    const changed = FILES.filter((path) => before[path] !== after[path]);
    const bumped = listCarriers(REAL_ROOT)
      .filter((carrier) => carrier.bumped)
      .map((carrier) => carrier.path)
      .sort();
    assert.deepEqual(changed, bumped);
    assert.equal(
      changed.some(
        (path) =>
          listCarriers(REAL_ROOT).find((carrier) => carrier.path === path)
            ?.kind === "cargo-member",
      ),
      false,
    );
    for (const path of changed) {
      assert.equal(after[path].replaceAll(NEW, OLD), before[path], path);
    }
  });
});

test("a stale tree is named file by file when only Cargo.toml is bumped", () => {
  withScratch((scratch) => {
    mutate(scratch, "Cargo.toml", (text) =>
      text.replace(new RegExp(`^version = "${OLD_RE}"$`, "m"), `version = "${NEW}"`),
    );
    const problems = collectVersionProblems(scratch, NEW, {
      includeLegacy: true,
    });
    assert.ok(
      problems.some((problem) => problem.startsWith("Cargo.lock ")),
      problems.join("\n"),
    );
    assert.ok(
      problems.some((problem) => problem.startsWith("package-lock.json ")),
      problems.join("\n"),
    );
    assert.ok(
      problems.some((problem) => problem.startsWith("packages/")),
      problems.join("\n"),
    );
  });
});

test("refusals exit 1 and leave every file byte-identical", () => {
  withScratch((scratch) => {
    const before = snapshot(scratch);
    for (const version of [
      "1.0",
      "v1.0.0",
      "01.0.0",
      "1.0.0-rc",
      "1.0.0-rc01",
      "1.1.0-beta.1",
      "1.0.0+b1",
      OLD,
    ]) {
      const result = cli(scratch, [version]);
      assert.equal(result.status, 1, version);
      assert.deepEqual(snapshot(scratch), before, version);
    }
  });
});

test("a drifted tree is refused and says to fix the drift first", () => {
  withScratch((scratch) => {
    mutate(scratch, "apps/review-demo/package.json", (text) =>
      text.replace(new RegExp(`"version"\\s*:\\s*"${OLD_RE}"`), '"version": "9.9.9"'),
    );
    const before = snapshot(scratch);
    const result = cli(scratch, [NEW]);
    assert.equal(result.status, 1);
    assert.match(
      result.stderr,
      new RegExp(
        `refused: apps/review-demo/package\\.json version 9\\.9\\.9 != ${OLD_RE}`,
      ),
    );
    assert.match(result.stderr, /fix the drift first/);
    assert.deepEqual(snapshot(scratch), before);
  });
});

test("missing or extra arguments and unknown flags exit 2", () => {
  withScratch((scratch) => {
    assert.equal(cli(scratch, []).status, 2);
    assert.equal(cli(scratch, [NEW, "extra"]).status, 2);
    assert.equal(cli(scratch, ["--bogus", NEW]).status, 2);
  });
});

test("--dry-run writes nothing and lists the header and one line per bumped file", () => {
  withScratch((scratch) => {
    const before = snapshot(scratch);
    const result = cli(scratch, ["--dry-run", NEW]);
    assert.equal(result.status, 0, result.stderr);
    assert.deepEqual(snapshot(scratch), before);
    const lines = result.stdout.trimEnd().split("\n");
    assert.equal(lines[0], `bump-version: ${OLD} -> ${NEW}`);
    const bumped = listCarriers(REAL_ROOT)
      .filter((carrier) => carrier.bumped)
      .map((carrier) => carrier.path)
      .sort();
    const listed = lines
      .slice(1, -1)
      .map((line) => line.trim().split(/\s+/)[0]);
    assert.deepEqual(listed.sort(), bumped);
    assert.equal(lines.at(-1), `${bumped.length} files would change`);
  });
});

test("a failing rename rolls every earlier file back and leaves no temp file", () => {
  withScratch((scratch) => {
    const before = snapshot(scratch);
    let calls = 0;
    __setRename((from, to) => {
      calls += 1;
      if (calls === 3) throw new Error("injected rename failure");
      renameSync(from, to);
    });
    let outcome;
    try {
      outcome = quiet(() => runBump(["--root", scratch, NEW]));
    } finally {
      __setRename(null);
    }
    assert.equal(outcome.code, 1);
    assert.ok(
      outcome.errors.some((line) => line.startsWith("write failed: ")),
      outcome.errors.join("\n"),
    );
    assert.deepEqual(snapshot(scratch), before);
    for (const path of FILES) {
      assert.equal(existsSync(join(scratch, `${path}.bump-tmp`)), false, path);
    }
  });
});

test("a rollback that also fails names the paths to restore", () => {
  withScratch((scratch) => {
    let calls = 0;
    __setRename((from, to) => {
      calls += 1;
      if (calls >= 3) throw new Error("injected rename failure");
      renameSync(from, to);
    });
    let outcome;
    try {
      outcome = quiet(() => runBump(["--root", scratch, NEW]));
    } finally {
      __setRename(null);
    }
    assert.equal(outcome.code, 1);
    const message = outcome.errors.find((line) =>
      line.startsWith("rollback failed for: "),
    );
    assert.ok(message, outcome.errors.join("\n"));
    assert.match(message, /restore them with git checkout -- /);
  });
});

test("a decoy version token in one manifest refuses the bump and changes nothing", () => {
  withScratch((scratch) => {
    mutate(scratch, "packages/gents-desktop-ui/package.json", (text) => {
      const obj = JSON.parse(text);
      obj.dependencies = { ...(obj.dependencies ?? {}), "left-pad": OLD };
      return `${JSON.stringify(obj, null, 2)}\n`;
    });
    const before = snapshot(scratch);
    const result = cli(scratch, [NEW]);
    assert.equal(result.status, 1);
    assert.match(
      result.stderr,
      new RegExp(`replacing "${OLD_RE}" changed fields beyond the expected edit`),
    );
    assert.deepEqual(snapshot(scratch), before);
  });
});

test("the starter bundle and its Engineer pin use pinned git sources", () => {
  const bundle = JSON.parse(readFileSync(join(REAL_ROOT, "release/starter-bundle.json"), "utf8"));
  assert.deepEqual(Object.keys(bundle.engineer).sort(), ["path", "repo", "rev"]);
  assert.match(bundle.engineer.rev, /^[0-9a-f]{40}$/);
  assert.ok(bundle.engineer.path && !bundle.engineer.path.startsWith("/"));
  for (const pack of bundle.packs) {
    assert.deepEqual(Object.keys(pack.source), ["git"], pack.coordinate);
    assert.deepEqual(Object.keys(pack.source.git).sort(), ["path", "repo", "rev"], pack.coordinate);
    assert.match(pack.source.git.rev, /^[0-9a-f]{40}$/, pack.coordinate);
    assert.equal(pack.coordinate, `gents/${pack.source.git.path.split("/").pop()}`);
  }
});

test("make core-packs-test refuses a starter bundle manifest the build would refuse", () => {
  const git = (fields) => ({
    coordinate: "gents/pack_builder",
    profile: "standard",
    plugins: [],
    source: {
      git: {
        repo: "https://example.invalid/packs.git",
        rev: "0".repeat(40),
        path: "packs/core/pack_builder",
        ...fields,
      },
    },
    purpose: "a purpose",
    without: "a lack",
  });
  const pack = (fields) => ({ ...git({}), ...fields });
  const refused = [
    [null, /not a starter bundle manifest/],
    [{ packs: [] }, /lists no packs/],
    [{ engineer: { repo: "", rev: "0".repeat(40), path: "pack" }, packs: [pack({})] }, /not a repository URL/],
    [{ engineer: { repo: "https://example.invalid/engineer.git", rev: "main", path: "pack" }, packs: [pack({})] }, /not a full lowercase commit SHA/],
    [{ engineer: { repo: "https://example.invalid/engineer.git", rev: "0".repeat(40), path: "../pack" }, packs: [pack({})] }, /not a relative path/],
    [{ packs: [pack({ coordinate: "gents/bad-name" })] }, /not written gents\/<name>/],
    [{ packs: [pack({ coordinate: "other/pack_builder" })] }, /not written gents\/<name>/],
    [{ packs: [pack({ coordinate: "gents/charts" })] }, /not a relative path to a directory named charts/],
    [{ packs: [pack({ source: { local: "packs/core/pack_builder" } })] }, /not "git"/],
    [{ packs: [pack({}), pack({})] }, /listed twice/],
    [{ packs: [pack({ profile: "optional" })] }, /has profile 'optional', not one of standard, tool_caller, opt_in_dynamic/],
    [{ packs: [pack({ profile: undefined })] }, /has profile None, not one of/],
    [{ packs: [pack({ purpose: "" })] }, /needs a non-empty string "purpose"/],
    [{ packs: [pack({ without: "" })] }, /needs a non-empty string "without"/],
    [{ packs: [pack({ without: 1 })] }, /needs a non-empty string "without"/],
    [{ packs: [pack({ plugins: undefined })] }, /needs "plugins", an array of snake_case plugin names/],
    [{ packs: [pack({ plugins: "web_search" })] }, /needs "plugins", an array of snake_case plugin names/],
    [{ packs: [pack({ plugins: ["Web-Search"] })] }, /needs "plugins", an array of snake_case plugin names/],
    [{ packs: [pack({ plugins: [""] })] }, /needs "plugins", an array of snake_case plugin names/],
    [{ packs: [pack({ plugins: ["absent"] })] }, /lists the plugins absent for pack_builder, but .*manifest\.json declares -/],
    [{ packs: [pack({ source: {} })] }, /"source" that is "git"/],
    [{ packs: [pack({ source: { registry: "gents/pack_builder" } })] }, /not "git"/],
    [{ packs: [git({ repo: "" })] }, /not a repository URL/],
    [{ packs: [git({ rev: "master" })] }, /not a full lowercase commit SHA/],
    [{ packs: [git({ rev: "ABCDEF0123".repeat(4) })] }, /not a full lowercase commit SHA/],
    [{ packs: [git({ path: "/packs/core/pack_builder" })] }, /not a relative path to a directory named pack_builder/],
    [{ packs: [git({ path: "packs/../pack_builder" })] }, /not a relative path to a directory named pack_builder/],
    [{ packs: [git({ path: "packs/core/web" })] }, /not a relative path to a directory named pack_builder/],
  ];
  withScratch((scratch) => {
    const fakePacks = join(scratch, "fake-packs");
    const fakePackDir = join(fakePacks, "packs/core/pack_builder");
    mkdirSync(fakePackDir, { recursive: true });
    writeFileSync(
      join(fakePackDir, "manifest.json"),
      JSON.stringify({ name: "pack_builder", plugins: [] }),
    );
    const manifest = join(scratch, "starter-bundle.json");
    const make = (path) =>
      spawnSync(
        "make",
        ["core-packs-test", "CORE_PACK_TOOL=/usr/bin/false", `GENTS_STARTER_BUNDLE_MANIFEST=${path}`],
        {
          cwd: REAL_ROOT,
          encoding: "utf8",
          env: {
            ...process.env,
            GENTS_PACKS_REPO: fakePacks,
            GENTS_PACKS_UNPINNED: "1",
          },
        },
      );
    for (const [bundle, reason] of refused) {
      writeFileSync(manifest, bundle === null ? "" : JSON.stringify(bundle));
      const result = make(manifest);
      assert.notEqual(result.status, 0, JSON.stringify(bundle));
      assert.match(result.stderr, reason);
    }
    const missing = make(join(scratch, "absent.json"));
    assert.notEqual(missing.status, 0);
    assert.match(missing.stderr, /not a starter bundle manifest/);
  });
});

test("the shell wrapper runs the dry run against a scratch tree", () => {
  withScratch((scratch) => {
    const result = spawnSync(
      "sh",
      [WRAPPER, "--root", scratch, "--dry-run", NEW],
      { encoding: "utf8" },
    );
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, new RegExp(`^bump-version: ${OLD_RE} -> ${NEW_RE}`));
  });
});

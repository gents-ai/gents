#!/usr/bin/env python3
"""The pull request gate, shared by CI and `make gate`.

  gate.py plan [--base REF | --files FILE]   select jobs for a change
  gate.py run JOB                            run one job (fmt, lint[:<pass>], lint-variants[:<variant>], lean-contract,
                                             contract, ts-*, test:<group>, build:<archive>, shard:<archive>[:<index>],
                                             vera:<archive>[:<partition>])
  gate.py all [--base REF] [--skip-missing]  preflight, then run the selected jobs
  gate.py packages GROUP...                  list the crates of test groups
  gate.py verdict                            decide the `gate` job from NEEDS
  gate.py runners [--apply]                  give every runner but the queue's reserve the reserve label
  gate.py record UNIT                        record that a unit of the plan passed here (reuse.py)

`run` reads the plan from GATE_PLAN (CI passes the plan job's output) or
computes it against --base.
"""

import argparse
import contextlib
import functools
import hashlib
import importlib.util
import json
import os
import re
import selectors
import shlex
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from xml.etree import ElementTree

ROOT = Path(__file__).resolve().parents[2]
PROOFS = "crates/gents/proofs"
TLA_CHECK = ROOT / PROOFS / "tla/scripts/tla_check.py"


@functools.cache
def load_tla_check():
    """Loaded on first use: the verdict job checks out only scripts/ci."""
    spec = importlib.util.spec_from_file_location("tla_check", TLA_CHECK)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@functools.cache
def load_reuse():
    """The pass store, beside this file however gate.py was loaded."""
    spec = importlib.util.spec_from_file_location("gate_reuse", Path(__file__).resolve().with_name("reuse.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@functools.cache
def load_test_env():
    """The hermetic test environment scrubber, beside this file however gate.py was loaded."""
    spec = importlib.util.spec_from_file_location("gate_test_env", Path(__file__).resolve().with_name("test_env.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def __getattr__(name):
    if name == "tla_check":
        return load_tla_check()
    if name == "reuse":
        return load_reuse()
    if name == "test_env":
        return load_test_env()
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")

# Roles -> runner labels: the one inventory of CI runners. Jobs select runners
# by these capability labels only, never by host name, so new machines join by
# registering a runner with a role's labels.
INVENTORY = ROOT / ".github/ci-runners.json"
# Roles the CI workflow's non-matrix jobs run on.
WORKFLOW_ROLES = ("linux", "browser", "macos", "portable", "linux_lint")
HOSTED_LINUX = "ubuntu-latest"
CI_WORKFLOW = ROOT / ".github/workflows/ci.yml"


class Group:
    def __init__(self, name, runner, packages, threads=None, nocapture=False,
                 isolate_target=False, timeout=120, macos=None):
        self.name = name
        self.runner = runner
        self.packages = packages
        self.threads = threads
        self.nocapture = nocapture
        self.isolate_target = isolate_target
        self.timeout = timeout
        # The macOS role the scheduled run also runs this portable group on, uncached.
        self.macos = macos


# Every workspace member belongs to exactly one group; `plan` fails otherwise.
# "portable" groups run on Linux, where the archived run joins the test-result
# cache. A portable crate's tests that compile only on macOS run in the
# `native` group (`macos_only_tests`), and the scheduled run also runs the
# groups that have `macos` there, uncached, so filesystem and path differences
# between the platforms still surface daily. `native` holds the crates that need
# macOS: the service manager owner, whose tests drive the real one, and the
# Tauri crates, which need WebKitGTK on Linux.
GROUPS = [
    Group("foundation", "portable", [
        "gents-protocol", "gents-schemas", "gents-loop", "gents-lean-contract",
        "gents-memory-embed",
        "gents-lean-vocab",
        "gents-callback-fixture-create-workspace", "gents-claude", "gents-claude-login",
        "gents-chatgpt-login", "gents-login-ui", "gents-fs-runner", "gents-shell",
        "gents-core-packs", "gents-workspace-hack",
    ], timeout=60),
    Group("store", "portable", [
        "gents-store", "gents-documents", "gents-inference", "gents-p2p", "gents-shared-home", "gents-pack",
    ], timeout=90),
    Group("session", "portable", [
        "gents-session", "gents-tools", "gents-plugin-exec", "gents-toolcalls", "gents-automation", "gents-observe",
    ], timeout=120),
    Group("runtime", "portable", ["gents", "gents-eval"], timeout=150, macos="runtime"),
    # CLI tests spawn Cargo for plugin builds, which must not inherit the
    # job's target directory. They run at the default thread count (#3778).
    Group("cli", "portable", ["gents-cli", "gents-host", "gents-client-ops"],
          nocapture=True, isolate_target=True, timeout=180, macos="cli"),
    Group("desktop", "portable", [
        "gents-desktop-core", "gents-desktop", "gents-client-host", "gents-media-host", "gents-voice",
    ], timeout=150, macos="desktop"),
    Group("native", "desktop", [
        "gents-service", "gents-desktop-bridge", "gents-fixture-host", "gents-desktop-tauri", "fixture-domain-plugin",
    ], nocapture=True, isolate_target=True, timeout=150),
]
NATIVE = "native"
# The `native` group's second job: the macOS-only tests of portable crates and
# the native client journey, beside the job that tests the `native` crates.
MACOS_ONLY = "macos-only"
# Crates whose change selects the native client journey, which runs in `native`.
JOURNEY = {"gents-cli", "gents-client-ops", "gents-client-host", "gents-media-host"}
# Portable crates whose tests need the Afterburner compilers (Go, Javy, Binaryen).
AFTERBURNER = {"gents-cli", "gents-client-ops"}

# The system libraries a Linux build of the portable crates links, by the
# pkg-config module that finds each (module -> Ubuntu package): Tauri's GTK and
# WebKitGTK (lint checks the full workspace, including Tauri crates), ALSA (gents-media-host)
# and the rest of the portable hosts' provisioning list (amygdala
# infra/services/github-runners/provision-ghrunner-root.sh). `system_preflight`
# names any that is missing before a build, instead of a -sys crate's build
# script failing deep inside it.
LINUX_SYSTEM_LIBRARIES = {
    "gtk+-3.0": "libgtk-3-dev",
    "webkit2gtk-4.1": "libwebkit2gtk-4.1-dev",
    "javascriptcoregtk-4.1": "libjavascriptcoregtk-4.1-dev",
    "libsoup-3.0": "libsoup-3.0-dev",
    "librsvg-2.0": "librsvg2-dev",
    "ayatana-appindicator3-0.1": "libayatana-appindicator3-dev",
    "alsa": "libasound2-dev",
    "libudev": "libudev-dev",
    "libxml-2.0": "libxml2-dev",
    "zlib": "zlib1g-dev",
    "ncurses": "libncurses-dev",
}
LINUX_PROVISIONING_HINT = (
    "install them on every host of the runner's role "
    "(amygdala infra/services/github-runners/provision-ghrunner-root.sh)"
)

PACKAGE_FEATURES = {
    "gents-claude": "gents-claude/transport",
    "gents-protocol": "gents-protocol/typescript",
}

# Tests behind a crate's `vera` feature: package -> {Cargo target flags:
# libtest name filters (empty selects every test)}. The feature brings in a
# Vera node and changes what other crates see of gents-store, so these run in
# their own build beside the package's or the archive's, never by enabling it there.
# With GATE_PORTABLE_SHARDS above zero that build is its own job (`vera:portable`),
# which starts with `build:portable` and which nothing waits for.
VERA_TESTS = {
    "gents-store": {("--lib",): (
        "local::document_acp::",
        "local::backend_protection_tests::",
        "config_client::client_authentication::conformance::",
        "config_client::document_policy::",
        "identity::client_access::native::",
        "identity::enrollment_grant::withdrawal_tests::",
        "schema::catalog::vera_seed::",
    )},
    "gents-shared-home": {("--lib",): (
        "account_recovery::",
        "autoswitch::",
        "device_channel::",
        "device_desk::",
        "device_hub::",
        "device_state::",
        "device_sync::",
        "devices::",
        "hybrid_switch::",
        "offline_recovery::",
        "pairing::",
        "reach::",
        "role::",
        "terms::",
        "test_support::shared_home::",
        "voter::",
    )},
    "gents-tools": {("--lib",): ("surface::source_policy::embedded_vera_tests::",)},
    "gents-toolcalls": {("--lib",): ("call::lifecycle::recovery::vera_tests::",)},
    "gents": {("--test", "e2e_triggers"): ("sealed_pairing_p2p_e2e::",)},
    "gents-cli": {
        ("--lib",): (
            "cli::args::bulletin::",
            "cli::args::tests::",
            "cli::tests::",
            "commands::bulletin::",
            "commands::docs_bundle::tests::",
            "commands::p2p::shared_pairing::",
        ),
        ("--test", "integration"): ("cli_runtime::cli_home_document_access::vera_tests::",),
    },
}

# Packages with no test of their own, each with why. The list only shrinks: a
# listed package that runs a test fails the gate, as does an unlisted one that
# runs none.
NO_TESTS = {
    "fixture-domain-plugin": "a fixture; gents-fixture-host's tests exercise it",
    "gents-callback-fixture-create-workspace": "a fixture; gents-automation's callback tests run it",
    "gents-core-packs": "only embeds the archives its build script finds; gents-cli's init tests install them",
    "gents-workspace-hack": "holds no code; it unifies dependency features",
}

# With GATE_PORTABLE_SHARDS above zero the portable groups' crates build once
# (`build:portable`). With one slice its build jobs run the tests themselves;
# with more, the build is a nextest archive and `shard:portable` runs it as
# that many slices on their own runners, compiling nothing. Test binaries must
# then find source files and binaries through the runtime CARGO_MANIFEST_DIR,
# NEXTEST_WORKSPACE_ROOT and CARGO_BIN_EXE_<name>: the build checkout is gone.
ARCHIVE = "portable"
ARCHIVE_SOURCE = "gents-archive-src"
# The archive's Cargo profile unless PROFILE names another: workspace crates at
# opt-level 0, dependencies at 1. Against `test` (opt-level 1 throughout) a cold
# build of gents, gents-cli and gents-desktop-core spent 629 rather than 1,165
# unit-seconds on workspace crates and compiled the gents lib test target in 51
# rather than 140 s, while gents-desktop-core's 363 tests took 122.9 s against
# 122.4 s (M-series laptop, 10 jobs, 2026-11-17).
ARCHIVE_PROFILE = "ci-native"
NEXTEST = "cargo-nextest"

# The scheduled reports consume gate outputs. The repository guard tests them
# on every run, independently of the product jobs they measure.
REPORTING_FILES = {
    f"scripts/ci/{name}" for name in (
        "ci-latency-batch.py", "ci-latency-report.py", "test_ci_latency.py",
        "coverage_overlap.py", "test_coverage_overlap.py",
    )
}

# A change here can alter any build or the gate itself, so it selects everything.
# Every script a selected job runs is here, under CONTRACT_PATHS or TS_PATHS;
# test_gate.py fails when one would classify as inert.
GLOBAL_PATHS = (
    "Makefile", "scripts/ci/", ".github/workflows/ci.yml", ".github/actions/",
    ".github/scripts/setup-", ".github/scripts/rustc-direct.sh",
    ".github/scripts/ensure-rust-build-space.py", ".github/scripts/desktop-runtime-journey.sh",
    ".github/scripts/show-sccache-stats.sh", ".github/scripts/check-isolated-runtime-runner.py",
    ".github/scripts/host-runtime-service.sh",
    "scripts/macos-clang-lld.sh", "scripts/linux-lld.sh", "scripts/measure-gents-binary.sh",
    "scripts/check-desktop-capabilities.sh", "third_party/", "examples/",
)
# Rust-only workspace config: affects formatting, lints, or every Rust crate
# without invalidating browser/Playwright/Bombadil, notarization or TLA+ specs.
FMT_PATHS = ("rustfmt.toml",)
LINT_PATHS = ("clippy.toml",)
RUST_GLOBAL_PATHS = ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/")
# Version lockstep in ts-packages (`scripts/version-lockstep/carriers.mjs`)
# reads both workspace Cargo.toml and Cargo.lock.
VERSION_LOCKSTEP_RUST_PATHS = ("Cargo.toml", "Cargo.lock")
CONTRACT_PATHS = (
    "contracts/", ".github/scripts/check-lean-", ".github/scripts/test-lean-",
    ".github/scripts/lean-import-layers.json", ".github/scripts/report-lean-import-layers.py",
    ".github/scripts/check-canonical-output-map.py", ".github/scripts/test-canonical-output-map.py",
)
TS_PATHS = (
    "apps/", "packages/", "package.json", "package-lock.json", ".oxlintrc.json",
    "scripts/check-desktop-package-boundaries.mjs",
    "scripts/clean-desktop-package-dist.mjs", "scripts/pack-desktop-packages.sh",
    "scripts/packed-desktop-consumer/", ".github/scripts/install-browser-deps.sh",
    "scripts/bump-version.sh", "scripts/version-lockstep/",
)
# The starter bundle manifest: the Makefile builds the packs it lists,
# gents-core-packs compiles it in and the lockstep check in ts-packages holds
# it to pinned git sources, so it is an input of all three.
STARTER_BUNDLE = "release/starter-bundle.json"
# The synced Engineer persona inputs: gents-core-packs compiles its prompt and
# its self_config grant in.
ENGINEER_PACK = "crates/gents-core-packs/engineer/"
CORE_PACK_PATHS = (
    "crates/gents-core-packs/", "crates/gents-pack/", STARTER_BUNDLE,
    "scripts/resolve-starter-pack-source.sh", "scripts/starter-bundle-stamp.sh",
)
NOTARY_PATHS = (
    ".github/scripts/notarize-staged-artifact.sh",
    ".github/scripts/notary_json.py",
    ".github/scripts/test-notarize-staged-artifact.py",
    ".github/workflows/notarize-staged-artifact.yml",
    ".github/scripts/test-release-signing-mode.py",
    ".github/workflows/release-macos.yml",
)
VERSION_CARRIER_FILES = (
    "apps/gents-desktop/src-tauri/tauri.conf.json",
    "apps/fixture-host/src-tauri/tauri.conf.json",
)
# Checked by the hosted control jobs, which run on every pull request.
CONTROL_PATHS = (".github/", "scripts/")
INERT_PATHS = ("docs/", "release/", "LICENSE", ".gitignore", ".gitattributes", ".gate/")

TS_JOBS = {
    "ts-packages": [
        "npm run check:package-boundaries",
        "npm run test:version-lockstep",
        "npm run build:packages",
        "npm run test --workspace @source-inc/gents-desktop-client",
        "npm run test --workspace @source-inc/review-demo-ui",
        "npm run build --workspace @source-inc/fixture-host-ui",
        "./scripts/pack-desktop-packages.sh target/desktop-npm-ci",
    ],
    "ts-unit": [
        "npm run build:packages",
        "npm --prefix apps/gents-desktop run format:check",
        "npm run lint",
        "npm --prefix apps/gents-desktop run typecheck",
        "npm --prefix apps/gents-desktop run build",
        "npm --prefix apps/gents-desktop test",
    ],
    # The mobile interaction budgets drive Chromium; run them beside ts-unit and
    # the browser shards rather than serially after Vitest.
    "ts-mobile-perf": [
        "npm run build:packages",
        "npm --prefix apps/gents-desktop run build:sandbox",
        "npm --prefix apps/gents-desktop run perf:mobile -- --runs=3 --output=test-results/mobile-performance/ci",
    ],
    # The dev server serves the journeys; ts-unit is what proves the production
    # build, so only the plugin frames' runtime is built here.
    "ts-browser": [
        "npm run build:packages",
        "npm --prefix apps/gents-desktop run build:sandbox",
        "npm --prefix apps/gents-desktop run test:ui:e2e",
    ],
    "ts-fuzz": [
        "npm run build:packages",
        "npm --prefix apps/gents-desktop run test:ui:fuzz -- --time-limit 30s",
    ],
}
# The browser journeys run as this many shards of the desktop-ui job on hosted
# ubuntu-latest runners: at 3 shards each ran 11 to 17 minutes (runs
# 48849008783, 48856096266, 48867130878); 6 shards roughly halves wall-clock.
BROWSER_SHARDS = 6
TS_LEAN = [
    "npm run build --workspace @source-inc/gents-desktop-client",
    "npm run build --workspace @source-inc/gents-desktop-ui",
    "npm run build --workspace @source-inc/gents-desktop-chat",
    "npm run build --workspace @source-inc/gents-desktop-fleet",
    "npm test --workspace @source-inc/gents-desktop-chat",
    "npm run test:lean-conformance --workspace @source-inc/gents-desktop-app",
]


def fail(message):
    print(f"gate: {message}", file=sys.stderr)
    sys.exit(2)


# Sanitizing an artifact name to `[A-Za-z0-9._-]`: GitHub bans space, " ,
# : < > | ? * \ /, and leading/trailing whitespace in artifact names (and
# rejects an empty one). Unit keys legitimately contain several of these —
# `build:portable:3` or `ts-browser:1/3` — so the ci-latency upload name is
# built here rather than in the action's YAML, and test_gate.py asserts it.
LATENCY_ARTIFACT_FORBIDDEN = ' ",:<>|?*\\/'


def latency_artifact_name(unit):
    """The upload-artifact name for a gate unit's latency sample (W53)."""
    name = "ci-latency-" + re.sub(rf"[{re.escape(LATENCY_ARTIFACT_FORBIDDEN)}\s/]", "-", unit).strip("-")
    if not name or len(name) > 256:
        fail(f"artifact name for unit {unit!r} is empty or over 256 characters")
    return name


def latency_sample_paths(unit):
    """Where the gate-record action stages a unit's latency sample (W53)."""
    directory = Path(os.environ["RUNNER_TEMP"]) / "latency-sample"
    return directory, latency_artifact_name(unit)


def latency_sample(unit):
    """Stage a unit's latency sample for the ci-latency collector (W53).

    Writes record.json ({unit, run_id}) — the collector's source of the
    exact unit key — into the staging directory and prints the sanitized
    artifact name, NUL-terminated for `read -d ""`.
    """
    directory, name = latency_sample_paths(unit)
    directory.mkdir(parents=True, exist_ok=True)
    with open(directory / "record.json", "w") as record:
        json.dump({"unit": unit, "run_id": os.environ.get("GITHUB_RUN_ID", "")}, record)
    sys.stdout.write(f"{name}\0")


def workspace():
    """Member name -> (directory, workspace dependencies of every kind)."""
    return parse_workspace(workspace_metadata())


@functools.cache
def workspace_metadata():
    raw = subprocess.run(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
                         cwd=ROOT, check=True, stdout=subprocess.PIPE).stdout
    return json.loads(raw)


def parse_workspace(metadata):
    root = metadata["workspace_root"].rstrip("/") + "/"
    names = {package["name"] for package in metadata["packages"]}
    members = {}
    for package in metadata["packages"]:
        directory = os.path.dirname(package["manifest_path"])[len(root):]
        deps = {dep["name"] for dep in package["dependencies"]
                if dep.get("path") and dep["name"] in names and dep["name"] != package["name"]}
        members[package["name"]] = (directory, deps)
    return members


def check_groups(members):
    assigned = [package for group in GROUPS for package in group.packages]
    duplicates = sorted({package for package in assigned if assigned.count(package) > 1})
    missing = sorted(set(members) - set(assigned))
    unknown = sorted(set(assigned) - set(members))
    if duplicates or missing or unknown:
        fail(f"GROUPS in scripts/ci/gate.py must hold each workspace member once: "
             f"missing {missing}, unknown {unknown}, duplicated {duplicates}")
    stale = sorted(NO_TESTS.keys() - set(members))
    if stale:
        fail(f"NO_TESTS names packages outside the workspace: {stale}")


def dependents(members, changed):
    reverse = {name: set() for name in members}
    for name, (_, deps) in members.items():
        for dep in deps:
            reverse[dep].add(name)
    affected, queue = set(changed), list(changed)
    while queue:
        for user in reverse[queue.pop()]:
            if user not in affected:
                affected.add(user)
                queue.append(user)
    return affected


def under(path, prefixes):
    return any(path == prefix or path.startswith(prefix) for prefix in prefixes)


def crate_of(path, members):
    """The workspace member whose directory holds `path`, if any."""
    return max((name for name, (directory, _) in members.items() if path.startswith(directory + "/")),
               key=lambda name: len(members[name][0]), default=None)


def classify(path, members):
    """One file -> the tags it selects."""
    if path in REPORTING_FILES:
        return {"inert"}
    tags = set()
    if under(path, CORE_PACK_PATHS):
        tags.add("core-packs")
    if under(path, GLOBAL_PATHS):
        return tags | {"all"}
    if under(path, FMT_PATHS):
        return tags | {"fmt"}
    if under(path, LINT_PATHS):
        return tags | {"lint"}
    if under(path, RUST_GLOBAL_PATHS):
        extra = {"rust-all", "ts-packages"} if path in VERSION_LOCKSTEP_RUST_PATHS else {"rust-all"}
        return tags | extra
    if path.startswith(PROOFS + "/"):
        return tags | {"proofs"}
    if under(path, CONTRACT_PATHS):
        return tags | {"contract"}
    embedded = path == STARTER_BUNDLE or path.startswith(ENGINEER_PACK)
    owner = "gents-core-packs" if embedded else crate_of(path, members)
    if owner:
        # Q271 A: these carry the product version, which the lockstep check
        # reads in ts-packages, so they also select it.
        if path in VERSION_CARRIER_FILES or path == STARTER_BUNDLE:
            return tags | {f"crate:{owner}", "ts"}
        return tags | {f"crate:{owner}"}
    if under(path, TS_PATHS):
        return tags | {"ts"}
    if under(path, NOTARY_PATHS):
        return tags | {"notary"}
    if tags or under(path, CONTROL_PATHS) or under(path, INERT_PATHS) or ("/" not in path and path.endswith(".md")):
        return tags | {"inert"}
    return {"all"}


def inventory():
    return json.loads(INVENTORY.read_text())


def runner(role, roles=None, fork=None, fallback=None, host_group=None, event=None):
    """The runs-on value for a role: its labels, a hosted label for a fork pull
    request (never a self-hosted runner) or a role whose pool is still hosted,
    or the role's fallback while the repository variable GENTS_CI_FALLBACK is
    `hosted`. `host_group` adds one of the role's `host_groups` labels to its
    own labels, pinning the job to that group's hosts."""
    return placement(role, roles, fork, fallback, host_group, event)["runs_on"]


def placement(role, roles=None, fork=None, fallback=None, host_group=None, event=None):
    """Where a job of `role` runs (`runs_on`) and the Cargo build jobs and test
    threads its runner may use (empty: the workflow's defaults). The role's
    `jobs` divide a host's cores between the runners it registers, so its
    concurrent jobs cannot oversubscribe it. A pull request's self-hosted job
    also requires the reserve label (`shared`)."""
    roles = roles or inventory()["roles"]
    labels = route(role, roles, fork, fallback)
    entry = roles.get(role, {})
    if labels == entry.get("labels"):
        groups = entry.get("host_groups", [])
        if host_group is not None and host_group not in groups:
            fail(f"role {role!r} has no host group {host_group!r} in {INVENTORY.relative_to(ROOT)}")
        jobs = entry.get("jobs", {})
    else:
        host_group = None
        target = entry.get("fallback")
        jobs = roles[target].get("jobs", {}) if labels == roles.get(target, {}).get("labels") else {}
    if (event or os.environ.get("GATE_EVENT")) == "pull_request":
        labels = shared(labels)
    if host_group is not None:
        labels = [*labels, host_group]
    return {"runs_on": labels, "build_jobs": str(jobs.get("build", "")), "test_threads": str(jobs.get("test", ""))}


def light_build_role():
    """The role of a Rust build small enough for a `linux` runner: `linux`
    while it routes to its own self-hosted runners, which share their hosts'
    toolchain and compiler cache with the portable ones, else `portable`."""
    return "linux" if isinstance(route("linux", inventory()["roles"]), list) else "portable"


def reserve_label():
    """The label every runner but the merge queue's reserved ones carries."""
    return inventory()["reserve"]["label"]


def shared(labels):
    """A self-hosted label list narrowed to the runners outside the queue's reserve."""
    if isinstance(labels, list) and "self-hosted" in labels:
        return [*labels, reserve_label()]
    return labels


def reservation(runners, reserve=None, roles=None):
    """The repository's self-hosted runners (the Actions API's `runners`) split
    into those that carry the reserve label and those kept for the merge queue.

    For each role, `reserve` many runners with the role's labels are kept:
    first those serving the fewest roles, so pull requests lose the least
    capability, then from the role's host group with the most runners still
    shared, so the reserve spreads over hosts. A role must keep a shared
    runner. Returns (reserved names, shared names)."""
    roles = roles or inventory()["roles"]
    reserve = reserve if reserve is not None else inventory()["reserve"]["roles"]
    labels = {runner["name"]: {label["name"] for label in runner["labels"]} for runner in runners}
    serves = {name: [role for role, entry in roles.items() if set(entry["labels"]) <= have]
              for name, have in labels.items()}
    reserved = set()
    for role, count in sorted(reserve.items()):
        groups = roles[role].get("host_groups", [])
        group_of = {name: next((group for group in groups if group in labels[name]), None) for name in labels}
        for _ in range(count):
            candidates = sorted((name for name in labels if role in serves[name] and name not in reserved),
                                reverse=True)
            if len(candidates) < 2:
                fail(f"role {role!r} has {len(candidates)} unreserved runners; reserving one would leave "
                     "pull requests none")
            in_group = {group: sum(1 for name in candidates if group_of[name] == group) for group in groups}
            reserved.add(min(candidates, key=lambda name: (len(serves[name]), -in_group.get(group_of[name], 0))))
    return sorted(reserved), sorted(set(labels) - reserved)


def reconcile_runners(apply=False):
    """Print, and with `apply` make, the label changes that give every
    unreserved runner the reserve label and take it from the reserved ones."""
    repository = os.environ.get("GITHUB_REPOSITORY", "gents-ai/gents")
    raw = subprocess.run(["gh", "api", "--paginate", f"repos/{repository}/actions/runners", "--jq", ".runners[]"],
                         check=True, stdout=subprocess.PIPE, text=True).stdout
    runners = [json.loads(line) for line in raw.splitlines() if line.strip()]
    label = reserve_label()
    reserved, unreserved = reservation(runners)
    by_name = {runner["name"]: runner for runner in runners}
    for name in reserved + unreserved:
        runner = by_name[name]
        has = any(item["name"] == label for item in runner["labels"])
        wanted = name in unreserved
        state = "shared" if wanted else "reserved for the merge queue"
        change = "" if has == wanted else (" (add label)" if wanted else " (remove label)")
        print(f"{name}: {state}{change}")
        if apply and has != wanted:
            path = f"repos/{repository}/actions/runners/{runner['id']}/labels"
            command = ["gh", "api", "-X", "POST", path, "-f", f"labels[]={label}"] if wanted else \
                ["gh", "api", "-X", "DELETE", f"{path}/{label}"]
            subprocess.run(command, check=True, stdout=subprocess.DEVNULL)


def host_groups(role, roles=None, fork=None, fallback=None):
    """The role's host groups when its jobs run on its own runners, else none."""
    roles = roles or inventory()["roles"]
    entry = roles[role]
    return entry.get("host_groups", []) if route(role, roles, fork, fallback) == entry["labels"] else []


def partitions(role, roles=None, fork=None, fallback=None):
    """How many hash partitions the role's in-build slice runs as: its
    `partitions` on its own runners, else one."""
    roles = roles or inventory()["roles"]
    entry = roles[role]
    return entry.get("partitions", 1) if route(role, roles, fork, fallback) == entry["labels"] else 1


def route(role, roles, fork=None, fallback=None):
    """The labels a role's job runs on, before any host group."""
    fork = os.environ.get("GATE_FORK") == "true" if fork is None else fork
    fallback = os.environ.get("GATE_FALLBACK") == "hosted" if fallback is None else fallback
    if role not in roles:
        fail(f"no runner role {role!r} in {INVENTORY.relative_to(ROOT)}")
    entry = roles[role]
    # `"pool": "hosted"` keeps a role on its hosted runner until runners with
    # its labels exist (the browser role waits for its hosts' system libraries).
    if fork or entry.get("pool") == "hosted":
        return entry.get("hosted", HOSTED_LINUX)
    overrides = os.environ.get("GATE_RUNNER_OVERRIDES", "").strip()
    if overrides:
        try:
            override = json.loads(overrides).get(role)
        except (json.JSONDecodeError, AttributeError):
            override = None
            fail(f"GATE_RUNNER_OVERRIDES must be a JSON object of role to label list, got {overrides!r}")
        if override is not None:
            if not (isinstance(override, list) and override and all(isinstance(label, str) and label for label in override)):
                fail(f"GATE_RUNNER_OVERRIDES[{role!r}] must be a non-empty JSON list of labels")
            return override
    if fallback and "fallback" in entry:
        target = entry["fallback"]
        return route(target, roles, fork, False) if target in roles else target
    return entry["labels"]


# ---- tests that compile only on macOS ----

CFG_TOKEN = re.compile(r'\s*(?:([A-Za-z_]\w*)\s*(?:=\s*"([^"]*)")?|([(),]))')


def cfg_holds(expression, platform, features):
    """Evaluate a `cfg(...)` predicate for `linux` (the portable runners) or
    `macos` (the Studios). Features are on only when the gate enables them."""
    tokens, position = [], 0
    while position < len(expression):
        match = CFG_TOKEN.match(expression, position)
        if not match or match.end() == position:
            break
        tokens.append(match.groups())
        position = match.end()
    tokens.reverse()

    def value():
        name, literal, punctuation = tokens.pop()
        if name in ("any", "all", "not") and tokens and tokens[-1][2] == "(":
            tokens.pop()
            items = []
            while tokens and tokens[-1][2] != ")":
                items.append(value())
                if tokens and tokens[-1][2] == ",":
                    tokens.pop()
            if tokens:
                tokens.pop()
            return any(items) if name == "any" else all(items) if name == "all" else not items[0]
        if literal is not None:
            if name == "target_os":
                return literal == platform
            if name == "target_vendor":
                return (literal == "apple") == (platform == "macos")
            if name == "target_arch":
                return literal == ("aarch64" if platform == "macos" else "x86_64")
            if name == "target_family":
                return literal == "unix"
            if name == "feature":
                return literal in features
            return False
        return name not in ("windows", "miri")

    return value() if tokens else True


CFG_ATTRIBUTE = re.compile(r"#!?\[cfg\((.*)\)\]\s*$", re.S)
PATH_ATTRIBUTE = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')
TEST_ATTRIBUTE = re.compile(r"#\[(?:\w+::)*test\b")
ITEM = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:async|unsafe|const)\s+)*(fn|mod)\s+(\w+)\s*([;{(<])?")


def cfg_of(attribute):
    match = CFG_ATTRIBUTE.match(" ".join(attribute.split()))
    return match.group(1) if match else None


def compiled(attributes, platform, features):
    return all(cfg_holds(condition, platform, features)
               for condition in map(cfg_of, attributes) if condition is not None)


@functools.cache
def macos_only_tests(package):
    """The tests of a crate that compile only on macOS: cargo test target
    arguments -> libtest name filters (an empty list runs the whole target).

    Each test target's module tree is walked from its root, as rustc would on
    macOS with the gate's features: a test function, a module or a file under
    `cfg` that holds on macOS and not on Linux is selected. A filter is a name
    substring, so it may also select a same-named test elsewhere in the target.
    """
    package_info = next(entry for entry in workspace_metadata()["packages"] if entry["name"] == package)
    features = {feature.split("/", 1)[1] for feature in PACKAGE_FEATURES.get(package, "").split(",")
                if feature.startswith(package + "/")}
    found = {}
    for target in package_info["targets"]:
        kinds = set(target["kind"])
        if not kinds & {"lib", "bin", "test"} or not set(target.get("required-features") or []) <= features:
            continue
        arguments = ("--lib",) if "lib" in kinds else ("--bin", target["name"]) if "bin" in kinds \
            else ("--test", target["name"])
        filters = set()
        walk_module(Path(target["src_path"]), True, features, filters, set())
        if filters:
            found[arguments] = [] if "" in filters else sorted(filters)
    return found


def walk_module(path, owns_directory, features, filters, seen):
    """Collect the macOS-only tests of one module file and the modules it declares."""
    if path in seen or not path.is_file():
        return
    seen.add(path)
    lines = path.read_text(errors="replace").splitlines()
    inner = [line.strip() for line in lines[:40] if line.strip().startswith("#![cfg(")]
    if not compiled(inner, "macos", features):
        return
    if not compiled(inner, "linux", features):
        filters.add("" if owns_directory and path.name != "mod.rs" and path.parent.name in ("tests", "src")
                    else (path.parent.name if path.name == "mod.rs" else path.stem) + "::")
        return
    directory = path.parent if owns_directory or path.name == "mod.rs" else path.parent / path.stem
    attributes, pending = [], ""
    for line in lines:
        text = line.strip()
        if pending or (text.startswith("#[") and not text.startswith("#![")):
            pending += " " + text
            if pending.count("[") <= pending.count("]"):
                attributes.append(pending.strip())
                pending = ""
            continue
        if not text or text.startswith("//"):
            continue
        item = ITEM.match(line)
        if item and compiled(attributes, "macos", features):
            kind, name, end = item.groups()
            only = not compiled(attributes, "linux", features)
            if kind == "mod" and only:
                filters.add(name + "::")
            elif kind == "mod" and end == ";":
                explicit = next((match.group(1) for match in map(PATH_ATTRIBUTE.match, attributes) if match), None)
                if explicit:
                    walk_module(path.parent / explicit, False, features, filters, seen)
                else:
                    child = directory / f"{name}.rs"
                    walk_module(child if child.is_file() else directory / name / "mod.rs", False, features,
                                filters, seen)
            elif kind == "fn" and only and any(TEST_ATTRIBUTE.match(attribute) for attribute in attributes):
                filters.add(name)
        attributes = []


def tla_specs(files, members, everything):
    """The TLA+ specs a change selects by their headers: every spec when it
    changes everything or a header does not parse (the runner then reports it)."""
    tla_check = load_tla_check()
    try:
        nodes = tla_check.graph()
    except tla_check.HeaderError:
        return ["*"]
    if everything:
        return sorted(nodes)
    return tla_check.select(files, nodes, lambda path: crate_of(path, members))


def portable_shards():
    """GATE_PORTABLE_SHARDS: 0 or empty keeps one job per portable group."""
    raw = os.environ.get("GATE_PORTABLE_SHARDS", "").strip()
    if not raw:
        return 0
    if not raw.isdigit() or int(raw) > 32:
        fail(f"GATE_PORTABLE_SHARDS must be a whole number from 0 to 32, got {raw!r}")
    return int(raw)


def vera_tests(packages):
    """The packages whose `vera` tests a job runs, space-separated: those of the
    job's packages that have them, on a pull request as in the merge queue."""
    return " ".join(package for package in packages if package in VERA_TESTS)


def test_entry(group, job, role, packages, go, **extra):
    """One `test` matrix job: `job` is the group, or `<group>@macos` for a portable
    group's scheduled macOS run."""
    if role == "runtime" and os.environ.get("GATE_RUNTIME_ISOLATED") == "true":
        role = "runtime-isolated"
    return {"job": f"test:{job}", "group": group.name, "role": role, **placement(role),
            "packages": " ".join(packages), "vera": vera_tests(packages), "timeout": group.timeout, "go": go,
            **extra}


def balance(entries):
    """Spread portable test jobs over the role's host groups, longest first onto
    the group with the least work (by timeout): GitHub hands queued jobs to any
    matching runner, which can put a whole run on one host while another idles."""
    groups = host_groups("portable")
    if not groups:
        return
    load = {group: 0 for group in groups}
    for entry in sorted(entries, key=lambda entry: (-entry["timeout"], entry["job"])):
        group = min(groups, key=lambda name: (load[name], groups.index(name)))
        load[group] += entry["timeout"]
        entry.update(placement("portable", host_group=group))


def scope(tags, members, everything=False, tier="full"):
    """What a change with these classify() tags reaches: the crates it changes,
    those it builds and lints (their dependents), those whose tests it affects
    and tests at `tier`, and whether it reaches the frontend or the proofs."""
    everything = everything or "all" in tags
    rust_all = everything or "rust-all" in tags
    changed = set(members) if rust_all else {tag[6:] for tag in tags if tag.startswith("crate:")}
    built = dependents(members, changed)
    # Proofs change what the contract's consumers replay, not what compiles.
    affected = dependents(members, changed | {"gents-lean-contract"}) if "proofs" in tags else built
    # A draft tests the crates it changes; their dependents are still compiled
    # and linted, and tested once the pull request is ready for review.
    tested = affected if tier == "full" or "proofs" in tags else changed
    ts = everything or "ts" in tags
    return {"everything": everything, "rust_all": rust_all, "changed": changed, "built": built,
            "affected": affected, "tested": tested, "ts": ts,
            "ts_packages": ts or "ts-packages" in tags, "proofs": everything or "proofs" in tags}


# Measured test CPU-seconds per crate (from CI run 52114971282, 2026-12-27)
# for compile+test-aware LPT bin-packing of disjoint portable crate partitions.
# Any unlisted tested crate (under ~10 CPU-s) defaults to
# DEFAULT_PARTITION_WEIGHT so adding a crate balances automatically.
PORTABLE_PARTITION_WEIGHTS = {
    "gents": 2166,
    "gents-cli": 1167,
    "gents-session": 1080,
    "gents-eval": 1072,
    "gents-toolcalls": 881,
    "gents-automation": 464,
    "gents-pack": 453,
    "gents-tools": 361,
    "gents-observe": 333,
    "gents-store": 299,
    "gents-inference": 285,
    "gents-lean-vocab": 254,
    "gents-client-ops": 230,
    "gents-loop": 149,
    "gents-protocol": 149,
    "gents-documents": 147,
    "gents-plugin-exec": 117,
    "gents-host": 94,
    "gents-p2p": 67,
    "gents-claude": 23,
    "gents-lean-contract": 22,
    "gents-shared-home": 22,
    "gents-voice": 20,
    "gents-client-host": 13,
    "gents-shell": 12,
}
# Measured test-target compile wall-seconds for crates whose own lib/test
# targets add significant compile work on top of their dependency chain
# (Cargo --timings in CI run 52114971282). Converted to test-CPU-second
# equivalents via PARTITION_COMPILE_WEIGHT_SCALE so compile-heavy crates
# (gents-eval, gents-lean-vocab) are not stacked into the same partition.
PORTABLE_COMPILE_SECONDS = {
    "gents-eval": 250,
    "gents-lean-vocab": 195,
    "gents-session": 145,
    "gents": 120,
    "gents-toolcalls": 110,
    "gents-store": 95,
    "gents-observe": 90,
    "gents-p2p": 84,
    "gents-tools": 75,
    "gents-pack": 53,
    "gents-host": 49,
    "gents-cli": 47,
    "gents-documents": 47,
    "gents-inference": 42,
    "gents-plugin-exec": 40,
    "gents-automation": 31,
}
PARTITION_COMPILE_WEIGHT_SCALE = 4
DEFAULT_PARTITION_WEIGHT = 5
# Test-CPU-second equivalent compile-floor cost per serial workspace dependency
# layer in a bucket (keeps deep buckets like gents-cli, gents-eval and gents
# from absorbing medium shallow crates) plus extra penalty for deepening an
# existing bucket (keeps lightweight upper-layer crates like gents-client-host
# in a bucket that already compiles the deep chain).
PARTITION_DEPTH_FLOOR_WEIGHT = 450
PARTITION_DEPTH_PENALTY = 200
# gents-shared-home's 129 Vera tests took 2,584 of the six crates' 3,388 test
# CPU-seconds (run 53032168579: gents-cli 360, gents-tools 271, gents-store 126,
# gents 40, gents-toolcalls 7) and build nothing above the store, so they run
# alone; the other crates share one build up to gents-cli.
VERA_ALONE = frozenset({"gents-shared-home"})


def vera_partitions(packages):
    """The selected Vera packages as one or two disjoint builds, each in package order."""
    selected = vera_tests(packages).split()
    alone = [package for package in selected if package in VERA_ALONE]
    rest = [package for package in selected if package not in VERA_ALONE]
    return [part for part in (alone, rest) if part]


def parse_depths(metadata):
    """Longest non-dev workspace dependency chain length per crate."""
    names = {package["name"] for package in metadata["packages"]}
    deps = {
        package["name"]: {
            dep["name"] for dep in package["dependencies"]
            if dep.get("path") and dep["name"] in names and dep["name"] != package["name"]
            and dep.get("kind") != "dev"
        }
        for package in metadata["packages"]
    }
    depths = {}

    def depth(name, visiting):
        if name in depths:
            return depths[name]
        if name in visiting:
            return 0
        visiting.add(name)
        value = 0 if not deps[name] else 1 + max(depth(child, visiting) for child in deps[name])
        visiting.remove(name)
        depths[name] = value
        return value

    for name in names:
        depth(name, set())
    return depths


@functools.cache
def workspace_depths():
    """Cached non-dev workspace dependency depths for compile-depth-aware packing."""
    return parse_depths(workspace_metadata())


def partition_crates(packages, count, depths=None):
    """Split `packages` into `count` disjoint, load-balanced crate buckets.

    Each tested crate (not in NO_TESTS) is placed by compile+test-aware
    Longest-Processing-Time bin-packing; when `depths` (crate -> non-dev
    workspace dependency depth) is provided, a bucket's score includes its
    compile-depth floor (PARTITION_DEPTH_FLOOR_WEIGHT per layer) plus
    PARTITION_DEPTH_PENALTY per extra layer added, so deep heavy crates stay
    isolated while lightweight upper-layer crates stay with buckets already
    compiling deep chains. Each helper crate from TEST_HELPER_PACKAGES attaches
    to at most one selected owner (never transitively merging distinct heavy
    owners; `archive_packages` still builds helpers for any other owner's
    bucket); NO_TESTS crates are assigned to the lightest compatible bucket so
    `check_listing` still verifies every package once. Original package order
    is preserved inside each bucket.
    """
    if count <= 1:
        return [list(packages)]
    order = {package: index for index, package in enumerate(packages)}
    present = set(packages)
    helper_owner = {}
    for owner, helpers in TEST_HELPER_PACKAGES.items():
        if owner not in present:
            continue
        for helper in helpers:
            if helper in present and helper != owner and helper not in helper_owner:
                helper_owner[helper] = owner
    co_located = {}
    for helper, owner in helper_owner.items():
        co_located.setdefault(owner, []).append(helper)
    for owner in co_located:
        co_located[owner].sort(key=order.__getitem__)
    bundled = set(helper_owner)
    units = []
    no_tests = []
    for package in packages:
        if package in bundled:
            continue
        if package in NO_TESTS:
            no_tests.append(package)
            continue
        members = [package, *co_located.get(package, ())]
        weight = sum(
            PORTABLE_PARTITION_WEIGHTS.get(member, DEFAULT_PARTITION_WEIGHT)
            + PORTABLE_COMPILE_SECONDS.get(member, 0) * PARTITION_COMPILE_WEIGHT_SCALE
            for member in members
        )
        depth = max((depths.get(member, 0) for member in members), default=0) if depths else 0
        units.append((weight, depth, order[package], members))
    bucket_count = min(count, len(units))
    if bucket_count <= 1:
        return [list(packages)]
    buckets = [[] for _ in range(bucket_count)]
    loads = [0] * bucket_count
    max_depths = [-1] * bucket_count

    def bucket_score(idx, depth):
        if not depths:
            return loads[idx], 0, loads[idx], idx
        new_depth = max(max_depths[idx], depth)
        extra = max(0, depth - max_depths[idx])
        score = loads[idx] + new_depth * PARTITION_DEPTH_FLOOR_WEIGHT + extra * PARTITION_DEPTH_PENALTY
        return score, extra, loads[idx], idx

    for weight, depth, _, members in sorted(units, key=lambda item: (-item[0], -item[1], item[2])):
        _, _, _, target = min(
            (0, 0, 0, idx) if loads[idx] == 0 else bucket_score(idx, depth)
            for idx in range(bucket_count)
        )
        buckets[target].extend(members)
        loads[target] += weight
        max_depths[target] = max(max_depths[target], depth)
    for package in no_tests:
        depth = depths.get(package, 0) if depths else 0
        _, _, _, target = min(
            (bucket_score(idx, depth)[0], len(buckets[idx]), loads[idx], idx)
            for idx in range(bucket_count)
        )
        buckets[target].append(package)
        max_depths[target] = max(max_depths[target], depth)
    return [sorted(bucket, key=order.__getitem__) for bucket in buckets]


def plan(files, members, everything=False, only=None, tier="full", mirrors=False):
    check_groups(members)
    tags, reasons = set(), {}
    for path in files:
        for tag in classify(path, members):
            tags.add(tag)
            reasons.setdefault(tag, path)
    reach = scope(tags, members, everything, tier)
    everything, changed, built = reach["everything"], reach["changed"], reach["built"]
    affected, tested, ts, proofs = reach["affected"], reach["tested"], reach["ts"], reach["proofs"]
    rust = bool(changed)
    lint_config = "lint" in tags
    lint_workspace = everything or reach["rust_all"] or lint_config
    tla = tla_specs(files, members, everything)
    # The live suites (`live-e2e`) run after merge; lint them when they or a
    # crate they use changed, or when clippy.toml changed.
    live_e2e_lint = [package for package in ("gents", "gents-cli") if package in built or lint_config]
    # The `vera` feature check of the CLI. Where the CLI is tested, its Vera
    # tests compile every gents-cli target the feature changes (the library
    # and `integration`), so the check runs only where it is built and not
    # tested, or for a focused rerun.
    lint_vera = "gents-cli" in built and (bool(only) or "gents-cli" not in tested)
    # The builds beside the product's: each variant runs as its own matrix job
    # so the heavy checks (live-e2e clippy, CLI vera) run in parallel rather
    # than serially on one runner. `desktop-capabilities` runs a lightweight
    # JSON/shell check and `wasi` builds one small crate, so both use the
    # `linux` role instead of occupying a `portable` Rust build runner.
    lint_variants = []
    if live_e2e_lint:
        lint_variants.append({"variant": "live-e2e", "packages": live_e2e_lint, "role": "portable"})
    if lint_vera:
        lint_variants.append({"variant": "vera-cli", "role": "portable"})
    if "gents-loop" in built:
        lint_variants.append({"variant": "wasi", "role": light_build_role()})
    if "gents-desktop-tauri" in built:
        lint_variants.append({"variant": "desktop-capabilities", "role": "linux"})
    for entry in lint_variants:
        where = placement(entry["role"])
        entry.update(unit=f"lint-variants:{entry['variant']}", runs_on=where["runs_on"],
                     build_jobs=where["build_jobs"])
    lint_passes = []
    if rust:
        lint_passes.append({"pass": "check", "unit": "lint:check"})
    if rust or lint_config:
        lint_passes.append({"pass": "clippy", "unit": "lint:clippy"})
    jobs = {
        "fmt": rust or "fmt" in tags,
        "lint": bool(lint_passes),
        "lint-variants": bool(lint_variants),
        "lean-contract": proofs,
        "contract": rust or ts or proofs or "contract" in tags or bool(tla),
        "notary-control": everything or "notary" in tags,
        "ts-packages": reach["ts_packages"],
        "ts-unit": ts,
        "ts-mobile-perf": ts,
        "ts-browser": ts,
        "ts-fuzz": ts,
    }
    portable = [group for group in GROUPS if group.runner == "portable"]
    portable_tested = [package for group in portable for package in group.packages if package in tested]
    matrix = []
    for group in GROUPS:
        selected = [package for package in group.packages if package in tested]
        if selected:
            matrix.append(test_entry(group, group.name, group.runner, selected, bool(AFTERBURNER & set(selected))))
        if group.name == NATIVE:
            # A second macOS job, so the native crates and the ported tests build and run side by side.
            macos = [package for package in portable_tested if macos_only_tests(package)]
            journey = bool(JOURNEY & set(tested))
            if macos or journey:
                matrix.append(test_entry(group, MACOS_ONLY, group.runner, [], bool(AFTERBURNER & set(macos)),
                                         macos_tests=macos, journey=journey))
    for group in portable:
        selected = [package for package in group.packages if package in tested]
        if mirrors and group.macos and selected:
            matrix.append(test_entry(group, f"{group.name}@macos", group.macos, selected,
                                     bool(AFTERBURNER & set(selected))))
    for entry in matrix:
        jobs[entry["job"]] = True
    archives, shards, vera = [], [], []
    count = portable_shards()
    portable_names = {group.name for group in portable}
    if count:
        grouped = [entry for entry in matrix
                   if entry["job"] == f"test:{entry['group']}" and entry["group"] in portable_names]
        # `only` names a portable group as test:<group>, which selects its
        # crates' archive and Vera tests, or the whole archive, or every Vera test.
        whole = only and {f"build:{ARCHIVE}", f"shard:{ARCHIVE}"} & only
        vera_units = {item for item in (only or ()) if item.startswith(f"vera:{ARCHIVE}:")}
        every_vera = only and (f"vera:{ARCHIVE}" in only or bool(vera_units))
        archived = [package for entry in grouped if not only or whole or entry["job"] in only
                    for package in entry["packages"].split()]
        parts = vera_partitions([package for entry in grouped if not only or every_vera or entry["job"] in only
                                 for package in entry["packages"].split()])
        # The Vera tests build and run in their own jobs from the start of the
        # run, on any free portable runner: inside the build job they held the
        # archive, and so every slice, back for 24.5 minutes (run 53032168579).
        vera = [{"archive": ARCHIVE, "run": True, "packages": " ".join(packages), "timeout": 60, "go": False,
                 "partition": index, "partitions": len(parts), **placement("portable")}
                for index, packages in enumerate(parts, 1)
                if not vera_units or f"vera:{ARCHIVE}" in only or f"vera:{ARCHIVE}:{index}" in vera_units]
        for entry in grouped:
            jobs.pop(entry["job"], None)
        matrix = [entry for entry in matrix if entry["job"] in jobs]
        if archived:
            # At most one slice per crate with tests, so every slice runs some.
            tested_crates = len([package for package in archived if package not in NO_TESTS])
            count = min(count, tested_crates)
            # One slice runs in the build job itself: no archive transfer, which
            # from the minisforums costs more than the tests (1.24 GB: 3.5 min
            # up, 14 min down in dispatch 43775099812).
            single = count == 1
            go = bool(AFTERBURNER & set(archived))
            entry = {"archive": ARCHIVE, "run": single, "packages": " ".join(archived),
                     "timeout": 150 if single else 90, "go": go}
            # The slice that runs in the build job splits into up to the role's
            # `partitions` disjoint crate partitions; each job builds and links
            # only its own crates from the runner's compiler cache and kept
            # target tree and runs all of their tests there, on any free
            # portable runner.
            count_partitions = min(partitions("portable"), tested_crates) if single else 0
            buckets = partition_crates(archived, count_partitions, workspace_depths()) if count_partitions > 1 else []
            if len(buckets) > 1:
                archives += [{**entry, **placement("portable"),
                              "packages": " ".join(bucket),
                              "go": bool(AFTERBURNER & set(bucket)),
                              "partition": index, "partitions": len(buckets)}
                             for index, bucket in enumerate(buckets, 1)]
            else:
                archives.append({**entry, **placement("portable")})
            # Slices compile nothing, so like the partitions they take any free
            # portable runner instead of waiting for one host group's.
            shards = [] if single else [
                {"archive": ARCHIVE, "index": index, "count": count, "timeout": 90, "go": go,
                 **placement("portable")}
                for index in range(1, count + 1)]
    balance([entry for entry in matrix if entry["role"] == "portable"])
    if only:
        if "lint" not in only:
            lint_passes = [entry for entry in lint_passes if entry["unit"] in only]
        if "lint-variants" not in only:
            lint_variants = [entry for entry in lint_variants if entry["unit"] in only]
        jobs = {job: wanted and job in only for job, wanted in jobs.items()}
        if lint_passes:
            jobs["lint"] = True
        if lint_variants:
            jobs["lint-variants"] = True
        matrix = [entry for entry in matrix if entry["job"] in only]
    if archives:
        jobs[f"build:{ARCHIVE}"] = True
        jobs[f"shard:{ARCHIVE}"] = bool(shards)
    if vera:
        jobs[f"vera:{ARCHIVE}"] = True
    desktop_ui = [{"suite": "unit", "unit": "ts-unit"}] if jobs.get("ts-unit") else []
    if jobs.get("ts-mobile-perf"):
        desktop_ui.append({"suite": "mobile-perf", "unit": "ts-mobile-perf"})
    if jobs.get("ts-browser"):
        desktop_ui += [{"suite": "browser", "shard": f"{index}/{BROWSER_SHARDS}",
                        "unit": f"ts-browser:{index}/{BROWSER_SHARDS}"} for index in range(1, BROWSER_SHARDS + 1)]
    for entry in matrix:
        entry["unit"] = entry["job"]
    for entry in archives:
        entry["unit"] = f"build:{entry['archive']}" + (f":{entry['partition']}" if entry.get("partition") else "")
    for entry in vera:
        entry["unit"] = f"vera:{entry['archive']}:{entry['partition']}"
    placed = {role: placement(role) for role in WORKFLOW_ROLES}
    return {
        "tier": tier,
        "everything": everything,
        "reason": reasons.get("all", ""),
        "changed": sorted(changed),
        "built": sorted(built),
        "affected": sorted(affected),
        "jobs": sorted(job for job, wanted in jobs.items() if wanted),
        "matrix": matrix,
        "archives": archives,
        "shards": shards,
        "vera": vera,
        "desktop_ui": desktop_ui,
        "lint_passes": lint_passes,
        "lint_variants": lint_variants,
        "contract": {
            # write_owner_structure scans every crate's sources from
            # gents-lean-vocab, which the foundation group runs when selected.
            "ratchets": rust and "gents-lean-vocab" not in tested,
            "ts_lean": ts or proofs,
            "lean": proofs or "contract" in tags,
            # TLA+ specs whose header names a changed crate or Lean owner, or
            # whose own files or imported generated modules changed.
            "tla": tla,
        },
        "core_packs": everything or "core-packs" in tags,
        "lint_workspace": lint_workspace,
        "live_e2e_lint": live_e2e_lint,
        "lint_vera": lint_vera,
        "runs_on": {role: where["runs_on"] for role, where in placed.items()},
        # The Cargo build jobs each role's runners may use (empty: the workflow's default).
        "build_jobs": {role: where["build_jobs"] for role, where in placed.items()},
    }


def changed_files(base):
    merge_base = subprocess.run(["git", "merge-base", base, "HEAD"], cwd=ROOT, check=True,
                                stdout=subprocess.PIPE, text=True).stdout.strip()
    committed = subprocess.run(["git", "diff", "--name-only", merge_base], cwd=ROOT, check=True,
                               stdout=subprocess.PIPE, text=True).stdout.split("\n")
    untracked = subprocess.run(["git", "ls-files", "--others", "--exclude-standard"], cwd=ROOT, check=True,
                               stdout=subprocess.PIPE, text=True).stdout.split("\n")
    return sorted({path for path in committed + untracked if path})


def resolve_plan(arguments):
    if os.environ.get("GATE_PLAN"):
        return json.loads(os.environ["GATE_PLAN"])
    only = set(filter(None, os.environ.get("GATE_ONLY", "").replace(",", " ").split())) or None
    everything = getattr(arguments, "everything", False) or os.environ.get("GATE_EVERYTHING") == "true"
    if everything:
        files = []
    elif getattr(arguments, "files", None):
        files = [line.strip() for line in Path(arguments.files).read_text().splitlines() if line.strip()]
    else:
        files = changed_files(arguments.base)
    tier = "draft" if os.environ.get("GATE_TIER") == "draft" else "full"
    mirrors = os.environ.get("GATE_EVENT") == "schedule"
    if mirrors:
        # The scheduled run is the portable groups that have a macOS role, on
        # macOS: platform differences the Linux runs cannot see surface daily.
        only = {f"test:{group.name}@macos" for group in GROUPS if group.macos}
    return plan(files, workspace(), everything, only, tier, mirrors)


# ---- running ----

RESULT = re.compile(r"test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;")
STARTED = re.compile(r"^test (\S+)(?: - should panic)? \.\.\. ")
FINISHED = re.compile(r"^test (\S+)(?: - should panic)? \.\.\. (?:ok|FAILED|ignored|failed)\b")
SLOW = re.compile(r"^test (\S+) has been running for over \d+ seconds")
TEST_TIMEOUT = int(os.environ.get("GATE_TEST_TIMEOUT", "600"))

results = []


def profile_flags():
    profile = os.environ.get("PROFILE", "")
    return ["--profile", profile] if profile else []


def sh(command, cwd=ROOT, env=None):
    shown = command if isinstance(command, str) else shlex.join(command)
    print(f"\n$ {shown}", flush=True)
    started = time.time()
    status = subprocess.run(command, cwd=cwd, env=env, shell=isinstance(command, str)).returncode
    results.append((shown, "ok" if status == 0 else f"exit {status}", "", time.time() - started))
    return status == 0


PIPE_DRAIN_IDLE = 3.0
PIPE_DRAIN_CAP = 60.0


def output_lines(process, state, stream=None):
    """`process`'s output by line until EOF. A descendant that outlives the
    process can hold the pipe open forever, so once the process has exited the
    read stops after PIPE_DRAIN_IDLE seconds without output, or PIPE_DRAIN_CAP
    seconds in all, and sets state["pipe_held"]."""
    pipe = process.stdout if stream is None else stream
    selector = selectors.DefaultSelector()
    selector.register(pipe, selectors.EVENT_READ)
    pending = b""
    exited_at = last_output = None
    try:
        while True:
            if exited_at is None and process.poll() is not None:
                exited_at = last_output = time.monotonic()
            ready = selector.select(0.1)
            now = time.monotonic()
            chunk = os.read(pipe.fileno(), 65536) if ready else None
            if chunk == b"":
                break
            if chunk:
                last_output = now if exited_at is not None else None
                pending += chunk
                *lines, pending = pending.split(b"\n")
                yield from (line + b"\n" for line in lines)
            if exited_at is not None and (now - exited_at >= PIPE_DRAIN_CAP
                                          or (not chunk and now - last_output >= PIPE_DRAIN_IDLE)):
                state["pipe_held"] = True
                break
        if pending:
            yield pending
    finally:
        selector.close()


def pipe_held_verdict(process):
    """Names and kills what still holds `process`'s output pipe."""
    holders = subprocess.run(["ps", "-g", str(process.pid), "-o", "pid=,ppid=,command="],
                             capture_output=True, text=True, check=False)
    print(f"Leftover process group {process.pid}:\n{holders.stdout or '(none reported)'}", flush=True)
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    return (f"output pipe still held by a descendant after {process.pid} exited with code "
            f"{process.returncode}")


def cargo_test(label, arguments, harness=(), expect_tests=True, capture=True, isolate_target=False):
    """`cargo test` that fails when it runs no test or when a test hangs.

    libtest has no per-test deadline. It reports a test still running after 60
    seconds, so a captured run is killed once such a test has not finished
    TEST_TIMEOUT seconds later, and any run is killed after TEST_TIMEOUT
    seconds without output once tests have started, naming the tests in flight.
    """
    command = ["cargo", "test", *profile_flags(), *arguments, "--no-fail-fast"]
    env = dict(os.environ)
    env.setdefault("RUST_MIN_STACK", "16777216")
    if isolate_target and env.get("CARGO_TARGET_DIR"):
        command += ["--target-dir", env.pop("CARGO_TARGET_DIR")]
    if harness:
        command += ["--", *harness]
    print(f"\n$ {shlex.join(command)}", flush=True)
    started = time.time()
    state = {"last": time.time(), "passed": 0, "failed": 0, "ignored": 0, "running": {}, "slow": {},
             "testing": False}
    hung = []
    with load_test_env().hermetic_test_env(env) as isolated_env:
        process = subprocess.Popen(command, cwd=ROOT, env=isolated_env, stdout=subprocess.PIPE,
                                   stderr=subprocess.STDOUT, start_new_session=True)

        def read():
            for raw in output_lines(process, state):
                line = raw.decode("utf-8", "replace")
                sys.stdout.write(line)
                sys.stdout.flush()
                state["last"] = time.time()
                text = line.strip()
                if text.startswith(("Running ", "Doc-tests ")):
                    state["testing"] = True
                if match := RESULT.search(text):
                    for key, value in zip(("passed", "failed", "ignored"), match.groups()):
                        state[key] += int(value)
                    state["running"].clear()
                    state["slow"].clear()
                elif match := FINISHED.match(text):
                    state["running"].pop(match.group(1), None)
                    state["slow"].pop(match.group(1), None)
                elif match := SLOW.match(text):
                    state["slow"].setdefault(match.group(1), time.time())
                elif match := STARTED.match(text):
                    if not capture:
                        state["running"].clear()
                    state["running"][match.group(1)] = time.time()

        reader = threading.Thread(target=read, daemon=True)
        reader.start()
        while process.poll() is None:
            time.sleep(1)
            now = time.time()
            overdue = [name for name, since in state["slow"].items() if now - since > TEST_TIMEOUT] if capture else []
            if overdue or (state["testing"] and now - state["last"] > TEST_TIMEOUT):
                hung = sorted(overdue or state["slow"] or state["running"]) or ["<no test in flight: build or harness>"]
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                break
        process.wait()
        reader.join()
        process.stdout.close()
        ran = state["passed"] + state["failed"]
        if state.get("pipe_held"):
            verdict = pipe_held_verdict(process)
        elif hung:
            verdict = f"hung after {TEST_TIMEOUT}s: {', '.join(hung)}"
        elif process.returncode != 0:
            verdict = f"exit {process.returncode}"
        elif expect_tests and ran == 0:
            verdict = "selected zero tests"
        elif not expect_tests and ran > 0:
            verdict = "ran tests but is listed in NO_TESTS; remove it from the list"
        else:
            verdict = "ok"
    counts = f"{state['passed']} passed, {state['failed']} failed, {state['ignored']} ignored"
    results.append((label, verdict, counts, time.time() - started))
    if verdict != "ok":
        print(f"::error::{label}: {verdict} ({counts})", flush=True)
    return verdict == "ok"


def latency_json():
    """The W53 per-run latency JSON block gate.py writes to $GITHUB_STEP_SUMMARY."""
    latency = {
        "steps": [
            {"step": label, "seconds": round(seconds, 1)}
            for label, _, _, seconds in results
        ],
        "total_seconds": round(sum(seconds for *_, seconds in results), 1),
    }
    return json.dumps(latency, indent=2)


def report():
    lines = ["| step | result | tests | seconds |", "|---|---|---|---|"]
    lines += [f"| `{label}` | {verdict} | {counts} | {seconds:.0f} |" for label, verdict, counts, seconds in results]
    table = "\n".join(lines)
    print("\n" + table, flush=True)
    # W53: machine-readable latency block for cross-run tracking.
    latency_block = latency_json()
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
            summary.write(table + "\n")
            summary.write(
                "\n```json\n" + latency_block + "\n```\n"
            )
    # Also drop it where the latency collector can find it (W53).
    path = os.environ.get("GATE_LATENCY_JSON", os.path.join(os.environ.get("RUNNER_TEMP", "."), "latency.json"))
    os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
    with open(path, "w") as f:
        f.write(latency_block)
    return all(verdict == "ok" or verdict.startswith("skipped: missing ")
               for _, verdict, _, _ in results)


def package_flags(selection):
    if selection["everything"] or selection.get("lint_workspace"):
        return ["--workspace"]
    return [flag for package in selection["built"] for flag in ("-p", package)]


def rust_target_installed(target):
    """True when `rustup` already has `target` installed for the active toolchain."""
    try:
        probe = subprocess.run(["rustup", "target", "list", "--installed"],
                               cwd=ROOT, check=False, capture_output=True, text=True)
    except OSError:
        return False
    return probe.returncode == 0 and target in probe.stdout.splitlines()


def run_fmt(selection):
    sh(["cargo", "fmt", "--all", "--check"])


LINT_PASSES = ("check", "clippy")


def run_lint(selection, lint_pass=None):
    if lint_pass is not None and lint_pass not in LINT_PASSES:
        fail(f"unknown lint pass {lint_pass}")
    configured = [entry["pass"] for entry in selection.get("lint_passes", [])]
    if lint_pass is not None:
        if configured and lint_pass not in configured:
            print(f"gate: lint:{lint_pass} is not selected by this plan; nothing to do")
            return
        passes = [lint_pass]
    else:
        passes = configured or list(LINT_PASSES)
    if not system_preflight():
        return
    packages, profile = package_flags(selection), profile_flags()
    if "check" in passes:
        # gents-workspace-hack keeps per-crate and joint test builds on one feature
        # set (the archive builds every portable crate in one invocation). `verify`
        # and `manage-deps` do not fit its dev-dependency-only, unify-target-host =
        # "none" setup, so the check is that the generated hack is current.
        sh(["cargo", "hakari", "generate", "--diff"])
        # The product build: no test targets, so no dev-dependency features.
        # Dev-dependencies (gents-workspace-hack, test-fixtures) flip features for
        # --all-targets, so the two passes share no workspace clippy artifacts;
        # keep Pass 1 as plain cargo check to verify production compilation without
        # paying clippy-driver's lint overhead twice.
        sh(["cargo", "check", *packages, *profile])
    if "clippy" in passes:
        sh(["cargo", "clippy", *packages, "--all-targets", *profile, "--", "-D", "warnings"])


LINT_VARIANTS = ("live-e2e", "vera-cli", "wasi", "desktop-capabilities")


def run_lint_variants(selection, variant=None):
    if variant is not None and variant not in LINT_VARIANTS:
        fail(f"unknown lint variant {variant}")
    entries = selection.get("lint_variants", [])
    if variant is not None:
        entries = [entry for entry in entries if entry["variant"] == variant]
        if not entries:
            print(f"gate: lint-variants:{variant} is not selected by this plan; nothing to do")
            return
    if any(entry["variant"] != "desktop-capabilities" for entry in entries) and not system_preflight():
        return
    profile = profile_flags()
    for entry in entries:
        kind = entry["variant"]
        if kind == "live-e2e":
            # Live suites run after merge; they must still compile and lint clean.
            # Combine selected packages into one Cargo invocation so the shared runtime
            # chain is checked once under a unified feature set instead of twice.
            live_e2e = entry.get("packages") or selection.get("live_e2e_lint", [])
            packages = [flag for package in live_e2e for flag in ("-p", package)]
            features = ",".join(f"{package}/live-e2e" for package in live_e2e)
            sh(["cargo", "clippy", *packages, "--tests", "--features", features, *profile, "--", "-D", "warnings"],
               env={**os.environ, **side_tree_env("live-e2e")})
        elif kind == "vera-cli":
            sh(["cargo", "check", "-p", "gents-cli", "--tests", "--features", "vera", *profile],
               env={**os.environ, **side_tree_env("vera")})
        elif kind == "wasi":
            if not rust_target_installed("wasm32-wasip1"):
                sh(["rustup", "target", "add", "wasm32-wasip1"])
            sh(["cargo", "build", "-p", "gents-loop", "--target", "wasm32-wasip1", *profile],
               env={**os.environ, **side_tree_env("wasm32-wasip1")})
        elif kind == "desktop-capabilities":
            sh(["./scripts/check-desktop-capabilities.sh"])
        else:
            fail(f"unknown lint variant {kind}")


def run_notary_control():
    if sys.platform != "darwin":
        print(f"gate: notary-control runs only on macOS; skipping on {sys.platform}")
        return
    python = os.environ.get("PYTHON") or sys.executable
    sh(["bash", "-n", ".github/scripts/notarize-staged-artifact.sh"])
    sh([python, ".github/scripts/test-notarize-staged-artifact.py"])
    sh([python, ".github/scripts/test-release-signing-mode.py"])


CONTRACT_JSON_BEGIN = b"---BEGIN GENTS LEAN CONTRACT JSON---"
CONTRACT_JSON_END = b"---END GENTS LEAN CONTRACT JSON---"
CONTRACT_CACHE_TARGET = "Proofs.Conformance.Contracts:olean"
LEAN_ROOT_CONFIG_FILES = ("lakefile.lean", "lakefile.toml", "lake-manifest.json", "lean-toolchain")
LEAN_CONTRACT_SNAPSHOT_NAME = "contracts.snapshot"
LEAN_CONTRACT_HASH_NAME = "sources_hash.txt"
LEAN_CONTRACT_ARTIFACT_SUBDIR = Path(".gate") / "lean-contract"


def lean_contract_artifact_dir():
    """Directory where `lean-contract` stages its snapshot and downstream jobs
    download or restore it (`.gate/lean-contract` in CI)."""
    if os.environ.get("GATE_LEAN_CONTRACT_DIR"):
        path = Path(os.environ["GATE_LEAN_CONTRACT_DIR"])
        return path if path.is_absolute() else ROOT / path
    if os.environ.get("GITHUB_ACTIONS"):
        return ROOT / LEAN_CONTRACT_ARTIFACT_SUBDIR
    return None


LEAN_PROOFS_MARK_NAME = "validated.json"


def lean_proofs_dir():
    """Directory holding the snapshot a whole `contract` pass validated
    (GATE_LEAN_PROOFS_DIR; `.gate/lean-proofs` in CI), or None."""
    if not os.environ.get("GATE_LEAN_PROOFS_DIR"):
        return None
    path = Path(os.environ["GATE_LEAN_PROOFS_DIR"])
    return path if path.is_absolute() else ROOT / path


def file_sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def validated_proofs_snapshot(proofs):
    """The snapshot a whole `contract` pass recorded for the current Lean
    sources, or None. The `lean-contract` job's snapshot does not stand for
    one: that job builds only the contracts target, never the `Proofs` roots
    or the export check."""
    directory = lean_proofs_dir()
    if directory is None or not proofs.is_dir():
        return None
    snapshot_path = directory / LEAN_CONTRACT_SNAPSHOT_NAME
    try:
        mark = json.loads((directory / LEAN_PROOFS_MARK_NAME).read_text())
        if (mark == {"sources_hash": lean_sources_hash(proofs), "snapshot_sha256": file_sha256(snapshot_path)}
                and snapshot_has_sentinels(snapshot_path)):
            return snapshot_path
    except (OSError, ValueError):
        pass
    return None


def record_validated_proofs(proofs, snapshot_path):
    """Record `snapshot_path` as validated by a whole `contract` pass over the current Lean sources."""
    directory = lean_proofs_dir()
    if directory is None:
        return
    directory.mkdir(parents=True, exist_ok=True)
    (directory / LEAN_PROOFS_MARK_NAME).unlink(missing_ok=True)
    shutil.copyfile(snapshot_path, directory / LEAN_CONTRACT_SNAPSHOT_NAME)
    mark = {"sources_hash": lean_sources_hash(proofs),
            "snapshot_sha256": file_sha256(directory / LEAN_CONTRACT_SNAPSHOT_NAME)}
    (directory / LEAN_PROOFS_MARK_NAME).write_text(json.dumps(mark) + "\n")


def verified_contract_snapshot(snapshot_path, hash_path, expected_hash):
    """True when `snapshot_path` has valid sentinels and `hash_path` matches `expected_hash`."""
    if not (snapshot_path.is_file() and hash_path.is_file()):
        return False
    try:
        recorded_hash = hash_path.read_text().strip()
    except OSError:
        return False
    return recorded_hash == expected_hash and snapshot_has_sentinels(snapshot_path)


def try_load_prebuilt_contract_snapshot(proofs):
    """Return a verified pre-built contract snapshot path (and bind
    GENTS_LEAN_CONTRACT_FILE) when one matching `lean_sources_hash(proofs)` was
    supplied via GENTS_LEAN_CONTRACT_FILE or `lean_contract_artifact_dir()`.

    An explicit GENTS_LEAN_CONTRACT_FILE must have a matching `sources_hash.txt`
    sidecar beside it; any missing, unverified, or stale explicit override is
    unset from `os.environ` so it cannot leak into downstream test processes."""
    if not proofs.is_dir():
        return None
    expected_hash = lean_sources_hash(proofs)
    explicit = os.environ.get("GENTS_LEAN_CONTRACT_FILE")
    if explicit is not None:
        explicit_trimmed = explicit.strip()
        if explicit_trimmed:
            explicit_path = Path(explicit_trimmed)
            hash_sidecar = explicit_path.with_name(LEAN_CONTRACT_HASH_NAME)
            if verified_contract_snapshot(explicit_path, hash_sidecar, expected_hash):
                return explicit_path
        os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
    directory = lean_contract_artifact_dir()
    if directory is None:
        return None
    snapshot_path = directory / LEAN_CONTRACT_SNAPSHOT_NAME
    hash_path = directory / LEAN_CONTRACT_HASH_NAME
    if not verified_contract_snapshot(snapshot_path, hash_path, expected_hash):
        return None
    os.environ["GENTS_LEAN_CONTRACT_FILE"] = str(snapshot_path)
    return snapshot_path


def export_prebuilt_contract_snapshot(proofs, source_path=None):
    """Stage the verified contract snapshot and its sources hash into
    `lean_contract_artifact_dir()` for CI artifact upload / cache save."""
    directory = lean_contract_artifact_dir()
    if directory is None or not proofs.is_dir():
        return False
    expected_hash = lean_sources_hash(proofs)
    directory.mkdir(parents=True, exist_ok=True)
    snapshot_path = directory / LEAN_CONTRACT_SNAPSHOT_NAME
    hash_path = directory / LEAN_CONTRACT_HASH_NAME
    staged_snapshot = directory / f".{LEAN_CONTRACT_SNAPSHOT_NAME}.staged.{os.getpid()}"
    staged_hash = directory / f".{LEAN_CONTRACT_HASH_NAME}.staged.{os.getpid()}"
    try:
        if source_path is not None:
            if not snapshot_has_sentinels(source_path):
                print(f"::warning::lean-contract: refusing to export snapshot without sentinels: {source_path}",
                      flush=True)
                return False
            if Path(source_path).resolve() == snapshot_path.resolve():
                if verified_contract_snapshot(snapshot_path, hash_path, expected_hash):
                    return True
                print(f"::warning::lean-contract: staged snapshot in {directory} failed hash verification", flush=True)
                return False
            shutil.copyfile(source_path, staged_snapshot)
            os.replace(staged_snapshot, snapshot_path)
        else:
            if not try_copy_fresh_contract_cache(proofs, staged_snapshot):
                print(f"::warning::lean-contract: failed to export prebuilt snapshot into {directory}: "
                      "persistent contract cache unavailable or stale", flush=True)
                return False
            os.replace(staged_snapshot, snapshot_path)
        staged_hash.write_text(expected_hash + "\n")
        os.replace(staged_hash, hash_path)
    except OSError as error:
        staged_snapshot.unlink(missing_ok=True)
        staged_hash.unlink(missing_ok=True)
        print(f"::warning::lean-contract: failed to export prebuilt snapshot into {directory}: {error}", flush=True)
        return False
    return True


def mathlib_cache_hash(proofs):
    """SHA-256 of the pinned Lean toolchain and Lake manifest that govern
    Mathlib's precompiled cache."""
    hasher = hashlib.sha256()
    hasher.update(b"gents-mathlib-cache-v1\0")
    for name in ("lean-toolchain", "lake-manifest.json"):
        data = (proofs / name).read_bytes()
        encoded = name.encode("utf-8")
        hasher.update(struct.pack("<Q", len(encoded)))
        hasher.update(encoded)
        hasher.update(struct.pack("<Q", len(data)))
        hasher.update(data)
    return hasher.hexdigest()


def lean_sources_hash(proofs):
    """SHA-256 fingerprint of Lean sources and root build config, matching
    crates/gents-lean-contract/src/lib.rs::compute_sources_hash."""
    files = []
    for current, dirs, names in os.walk(proofs, followlinks=False):
        dirs[:] = sorted(name for name in dirs if not name.startswith(".") and name != "target")
        current_path = Path(current)
        is_root = current_path == proofs
        for name in sorted(names):
            if not (name.endswith(".lean") or (is_root and name in LEAN_ROOT_CONFIG_FILES)):
                continue
            path = current_path / name
            if path.is_file():
                files.append((path.relative_to(proofs).as_posix(), path))
    files.sort(key=lambda item: item[0])
    hasher = hashlib.sha256()
    hasher.update(b"gents-lean-sources-v1\0")
    for relative, path in files:
        encoded = relative.encode("utf-8")
        data = path.read_bytes()
        hasher.update(struct.pack("<Q", len(encoded)))
        hasher.update(encoded)
        hasher.update(struct.pack("<Q", len(data)))
        hasher.update(data)
    return hasher.hexdigest()


def contract_cache_paths(proofs):
    cache_dir = proofs / ".lake/build/gents-generator-output"
    stem = CONTRACT_CACHE_TARGET.replace(":", ".")
    return cache_dir / stem, cache_dir / f"{stem}.built"


def contract_cache_keys(proofs):
    """(built_marker_key, output_cache_key) for Proofs.Conformance.Contracts:olean,
    or None if the .olean or Lake .trace is missing/unreadable."""
    olean = proofs / ".lake/build/lib/lean/Proofs/Conformance/Contracts.olean"
    trace_path = proofs / ".lake/build/lib/lean/Proofs/Conformance/Contracts.trace"
    toolchain_path = proofs / "lean-toolchain"
    if not (olean.is_file() and trace_path.is_file() and toolchain_path.is_file()):
        return None
    try:
        dep_hash = json.loads(trace_path.read_text()).get("depHash")
        toolchain = toolchain_path.read_text()
    except (OSError, ValueError):
        return None
    if not isinstance(dep_hash, str):
        return None
    sources_hash = lean_sources_hash(proofs)
    built_key = json.dumps({
        "depHash": dep_hash,
        "sourcesHash": sources_hash,
        "target": CONTRACT_CACHE_TARGET,
        "toolchain": toolchain,
    }, sort_keys=True, separators=(",", ":"))
    output_key = json.dumps({
        "depHash": dep_hash,
        "input": None,
        "sourcesHash": sources_hash,
        "target": CONTRACT_CACHE_TARGET,
        "toolchain": toolchain,
    }, sort_keys=True, separators=(",", ":"))
    return built_key, output_key


def contract_cache_fresh(proofs):
    """True when the persistent gents-lean-contract snapshot cache matches the
    current Lean sources, toolchain and Lake trace."""
    keys = contract_cache_keys(proofs)
    if keys is None:
        return False
    _, output_key = keys
    cache_path, _ = contract_cache_paths(proofs)
    if not cache_path.is_file():
        return False
    try:
        with open(cache_path, "rb") as handle:
            first_line = handle.readline()
    except OSError:
        return False
    return first_line == (output_key + "\n").encode("utf-8")


def try_copy_fresh_contract_cache(proofs, destination):
    """Copy the cached contract snapshot payload (without its key header line) to
    `destination` when fresh. Returns True on cache hit."""
    keys = contract_cache_keys(proofs)
    if keys is None:
        return False
    _, output_key = keys
    cache_path, _ = contract_cache_paths(proofs)
    if not cache_path.is_file():
        return False
    expected_header = (output_key + "\n").encode("utf-8")
    try:
        with open(cache_path, "rb") as src:
            if src.readline() != expected_header:
                return False
            with open(destination, "wb") as dst:
                shutil.copyfileobj(src, dst)
    except OSError:
        return False
    return snapshot_has_sentinels(destination)


def write_contract_cache(proofs, snapshot_path):
    """Populate gents-lean-contract's shared cache from `snapshot_path` atomically."""
    keys = contract_cache_keys(proofs)
    if keys is None:
        return False
    built_key, output_key = keys
    cache_path, marker_path = contract_cache_paths(proofs)
    cache_path.parent.mkdir(parents=True, exist_ok=True)
    pid = os.getpid()
    staged_marker = marker_path.with_name(f".{marker_path.name}.staged.{pid}")
    staged_cache = cache_path.with_name(f".{cache_path.name}.staged.{pid}")
    try:
        staged_marker.write_text(built_key)
        os.replace(staged_marker, marker_path)
        with open(staged_cache, "wb") as dst, open(snapshot_path, "rb") as src:
            dst.write((output_key + "\n").encode("utf-8"))
            shutil.copyfileobj(src, dst)
        os.replace(staged_cache, cache_path)
    except OSError:
        staged_marker.unlink(missing_ok=True)
        staged_cache.unlink(missing_ok=True)
        return False
    return True


def lean_exe_env(proofs, lake="lake"):
    """Environment for linking Lean 4.18 native executables on macOS 26+.

    Lean 4.18's bundled LLVM 15 ld64.lld omits SG_READ_ONLY on __DATA_CONST,
    which macOS 26+ dyld rejects. Linking with Apple's /usr/bin/clang and the
    toolchain's lib directory produces a working native executable.
    """
    env = dict(os.environ)
    if sys.platform != "darwin" or env.get("LEAN_CC") or not Path("/usr/bin/clang").is_file():
        return env
    probe = subprocess.run([lake, "env", "lean", "--print-prefix"], cwd=proofs,
                           check=False, capture_output=True, text=True)
    prefix = probe.stdout.strip()
    if probe.returncode != 0 or not prefix:
        return env
    lib_dir = str(Path(prefix) / "lib")
    existing = env.get("LIBRARY_PATH", "")
    env["LEAN_CC"] = "/usr/bin/clang"
    env["LIBRARY_PATH"] = f"{lib_dir}:{existing}" if existing else lib_dir
    return env


def snapshot_has_sentinels(path):
    """True when `path` begins and ends with the Lean contract JSON sentinels."""
    try:
        size = path.stat().st_size
        if size == 0:
            return False
        with open(path, "rb") as handle:
            head = handle.read(4096)
            handle.seek(max(0, size - 4096))
            tail = handle.read(4096)
    except OSError:
        return False
    return CONTRACT_JSON_BEGIN in head and CONTRACT_JSON_END in tail


def emit_contract_snapshot(proofs, lake, snapshot_path):
    """Materialize the Lean contract snapshot once into `snapshot_path`.

    Reuses the SHA-256 verified cache when fresh; otherwise builds and runs the
    compiled `contracts` executable (falling back to `lake env lean --run`) and
    updates the shared cache for downstream jobs and test processes."""
    started = time.time()
    if try_copy_fresh_contract_cache(proofs, snapshot_path):
        print(f"\n$ reuse fresh Lean contract snapshot cache -> {snapshot_path}", flush=True)
        results.append(("emit contract snapshot (cached)", "ok", "", time.time() - started))
        return True
    exe_name = "contracts.exe" if sys.platform == "win32" else "contracts"
    exe_path = proofs / ".lake/build/bin" / exe_name
    build_env = lean_exe_env(proofs, lake)
    label = "emit contract snapshot (lean_exe)"
    print(f"\n$ {shlex.join([lake, 'build', 'contracts'])} && {exe_path} > {snapshot_path}", flush=True)
    built = subprocess.run([lake, "build", "contracts"], cwd=proofs, env=build_env, check=False)
    emitted = False
    if built.returncode == 0 and exe_path.is_file():
        with open(snapshot_path, "wb") as handle:
            ran = subprocess.run([str(exe_path)], cwd=proofs, stdout=handle, check=False)
        emitted = ran.returncode == 0 and snapshot_has_sentinels(snapshot_path)
    if not emitted:
        print("gate: compiled `contracts` executable unavailable; falling back to `lake env lean --run`", flush=True)
        label = "emit contract snapshot (lean --run)"
        with open(snapshot_path, "wb") as handle:
            ran = subprocess.run([lake, "env", "lean", "--run", "Proofs/Conformance/Contracts.lean"],
                                 cwd=proofs, stdout=handle, check=False)
        emitted = ran.returncode == 0 and snapshot_has_sentinels(snapshot_path)
    if emitted:
        write_contract_cache(proofs, snapshot_path)
    verdict = "ok" if emitted else "failed to emit Lean contract snapshot"
    results.append((label, verdict, "", time.time() - started))
    if not emitted:
        print(f"::error::{label}: {verdict}", flush=True)
    return emitted


def run_lean_contract(selection):
    lean = LeanContract.start()
    if lean is None:
        problem = "lake not found on PATH; cannot build Lean contract"
        print(f"::error::lean-contract: {problem}", flush=True)
        results.append(("lean-contract", problem, "", 0))
        return
    try:
        lean.wait()
    finally:
        lean.stop()


def run_contract(selection):
    """The proofs, the files generated from them and the structure rules.

    A change that reaches nothing `lake build` reads, on a runner holding the
    snapshot a whole pass of this job validated for the same Lean sources
    (`validated_proofs_snapshot`), reuses it instead of building the proofs
    and emitting it again: the build, the snapshot and the export check are
    functions of files the change left alone. The canonical output map is
    still checked there, since it also names Rust files. Every other change,
    and a runner without that snapshot, builds, and records its snapshot once
    every check passed."""
    proofs = ROOT / PROOFS
    lake = os.environ.get("LAKE", "lake")
    first = len(results)
    sh(r"! grep -rn -E '(^|[^[:alnum:]_])sorry([^[:alnum:]_]|$)' --include='*.lean' --exclude-dir=.lake .", cwd=proofs)
    sh("python3 .github/scripts/test-lean-import-closure.py")
    sh("python3 .github/scripts/test-lean-import-layers.py")
    previous_contract = os.environ.get("GENTS_LEAN_CONTRACT_FILE")
    validated = None if selection["contract"].get("lean", True) else validated_proofs_snapshot(proofs)
    with tempfile.TemporaryDirectory(prefix="gents-contract-snapshot-") as scratch:
        try:
            if validated is None:
                # lakefile.lean marks importClosure, importLayers, canonicalOutputMap and Proofs as default targets.
                sh([lake, "build"], cwd=proofs)
                snapshot_path = Path(scratch) / "contracts.snapshot"
                if not emit_contract_snapshot(proofs, lake, snapshot_path):
                    return
            else:
                print(f"\n$ Using validated Lean contract snapshot -> {validated}; skipping lake build", flush=True)
                snapshot_path = validated
            os.environ["GENTS_LEAN_CONTRACT_FILE"] = str(snapshot_path)
            quoted = shlex.quote(str(snapshot_path))
            export = f" --check-export --contract {quoted}" if validated is None else ""
            sh(f"python3 .github/scripts/test-canonical-output-map.py && "
               f"python3 .github/scripts/check-canonical-output-map.py{export}")
            sh(f"python3 .github/scripts/test-lean-rust-decoders.py && "
               f"python3 .github/scripts/check-lean-rust-decoders.py --contract {quoted}")
            # Generated decoders, the family schema and the one-consumer-per-family scan.
            cargo_test("gents-lean-vocab", ["-p", "gents-lean-vocab", "--lib", "--examples"])
            # The `cargo test` above already built this example; under `dev` it would
            # build its dependencies again.
            sh(["cargo", "run", *(profile_flags() or ["--profile", "test"]), "-p", "gents-lean-vocab", "--example",
                "regenerate_household_policy", "--", "--check"])
            if selection["contract"]["ratchets"]:
                cargo_test("gents-lean-vocab write_owner_structure",
                           ["-p", "gents-lean-vocab", "--test", "write_owner_structure"])
            tla = selection["contract"].get("tla", [])
            if tla:
                sh(["python3", str(TLA_CHECK), "check-headers"])
                sh(["python3", str(TLA_CHECK.with_name("test_tlc_trace.py"))])
                sh(["python3", str(TLA_CHECK), "traces", "--check"])
                # After `traces --check` installed the JDK and tla2tools.jar, so its live TLC test runs.
                sh(["python3", str(TLA_CHECK.with_name("test_tla_check.py"))])
                selected = ["--all"] if tla == ["*"] else [flag for spec in tla for flag in ("--spec", spec)]
                sh(["python3", str(TLA_CHECK), "run", *selected])
            if selection["contract"]["ts_lean"]:
                sh(["cargo", "build", *(profile_flags() or ["--profile", "test"]),
                    "-p", "gents-lean-contract", "--bin", "gents-lean-generator"])
                for command in TS_LEAN:
                    sh(command)
            if validated is None and all(verdict == "ok" for _, verdict, _, _ in results[first:]):
                record_validated_proofs(proofs, snapshot_path)
        finally:
            if previous_contract is None:
                os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
            else:
                os.environ["GENTS_LEAN_CONTRACT_FILE"] = previous_contract


def run_ts(job):
    for command in TS_JOBS[job]:
        sh(command)


def group_options(group):
    harness = []
    if group.threads:
        harness.append(f"--test-threads={group.threads}")
    if group.nocapture:
        harness.append("--nocapture")
    return {"harness": harness, "capture": not group.nocapture, "isolate_target": group.isolate_target}


def feature_flags(package):
    if package in PACKAGE_FEATURES:
        return ["--features", PACKAGE_FEATURES[package]]
    return []


def linux_system_library_problem(*, exists=None, which_fn=shutil.which, run_fn=subprocess.run):
    """Return an actionable error message when a Linux runner lacks pkg-config
    or any library in LINUX_SYSTEM_LIBRARIES, or None when all are present."""
    if exists is not None:
        missing_packages = list(
            dict.fromkeys(package for name, package in LINUX_SYSTEM_LIBRARIES.items() if not exists(name))
        )
        if not missing_packages:
            return None
        return (
            f"this runner lacks the system packages {' '.join(missing_packages)}, "
            f"which the portable crates link on Linux; {LINUX_PROVISIONING_HINT}"
        )

    if not which_fn("pkg-config"):
        packages = " ".join(dict.fromkeys(LINUX_SYSTEM_LIBRARIES.values()))
        return (
            f"pkg-config is not installed on this Linux runner (required to verify "
            f"system packages: {packages}); {LINUX_PROVISIONING_HINT}"
        )

    modules = list(LINUX_SYSTEM_LIBRARIES.keys())
    fast = run_fn(
        ["pkg-config", "--exists", *modules],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    if fast.returncode == 0:
        return None

    missing_packages = []
    missing_modules = []
    for module, package in LINUX_SYSTEM_LIBRARIES.items():
        probe = run_fn(
            ["pkg-config", "--exists", module],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        if probe.returncode != 0:
            missing_modules.append(module)
            if package not in missing_packages:
                missing_packages.append(package)

    if not missing_packages:
        return None
    return (
        f"this runner lacks the system packages {' '.join(missing_packages)}, "
        f"which the portable crates link on Linux "
        f"(missing pkg-config modules: {', '.join(missing_modules)}); {LINUX_PROVISIONING_HINT}"
    )


def system_preflight(platform=None, exists=None):
    """False, with the missing packages named, when this Linux host lacks a
    system library the portable crates link."""
    if (platform or sys.platform) != "linux":
        return True
    started = time.time()
    problem = linux_system_library_problem(exists=exists)
    if not problem:
        return True
    print(f"::error::{problem}", flush=True)
    results.append(("system library preflight", problem, "", time.time() - started))
    return False


def run_test(selection, name):
    entry = next((entry for entry in selection["matrix"] if entry["job"] == f"test:{name}"), None)
    group = next((group for group in GROUPS if entry and group.name == entry["group"]), None)
    if group is None or entry is None:
        fail(f"test group {name} is not selected by this plan")
    packages = entry["packages"].split()
    if group.name == NATIVE:
        run_native(entry, packages)
        return
    if not system_preflight():
        return
    try_load_prebuilt_contract_snapshot(ROOT / PROOFS)
    options = group_options(group)
    # One crate per build: a crate that compiles only through the features
    # another selected crate turns on must fail here.
    for package in packages:
        cargo_test(package, ["-p", package, *feature_flags(package)], expect_tests=package not in NO_TESTS,
                   **options)
    for package in entry.get("vera", "").split():
        for target, filters in VERA_TESTS[package].items():
            cargo_test(f"{package} (vera)", ["-p", package, *target, "--features", "vera"],
                       **{**options, "harness": [*filters, *options["harness"]]})


def target_arguments(package):
    """Cargo's target flags for each lib, bin and test target of a package."""
    info = next(entry for entry in workspace_metadata()["packages"] if entry["name"] == package)
    found = set()
    for target in info["targets"]:
        kinds = set(target["kind"])
        if "lib" in kinds:
            found.add(("--lib",))
        elif "bin" in kinds:
            found.add(("--bin", target["name"]))
        elif "test" in kinds:
            found.add(("--test", target["name"]))
    return found


def macos_invocations(packages):
    """The macOS-only test targets as few `cargo nextest run` invocations as select
    no other target: Cargo applies an invocation's target flags to every package
    in it, so `gents --lib` and `gents-toolcalls --test integration` together
    would also build gents' own integration tests. Each item is (packages, flags)."""
    invocations = []
    for package in packages:
        wanted = set(macos_only_tests(package))
        for invocation in invocations:
            flags = invocation[1] | wanted
            if all(target_arguments(member) & flags == set(macos_only_tests(member))
                   for member in [*invocation[0], package]):
                invocation[0].append(package)
                invocation[1] = flags
                break
        else:
            invocations.append([[package], wanted])
    return [(members, sorted(flags)) for members, flags in invocations]


def binary_id(package, target):
    """nextest's binary id for a package's target flags."""
    if target == ("--lib",):
        return package
    if target[0] == "--bin":
        return f"{package}::bin/{target[1]}"
    return f"{package}::{target[1]}"


def target_filterset(package, targets):
    """A nextest filterset for target and libtest name filters."""
    terms = []
    for target, filters in sorted(targets.items()):
        selected = f"binary_id(={binary_id(package, target)})"
        if filters:
            selected += " & (" + " | ".join(f"test(~{name})" for name in filters) + ")"
        terms.append(f"({selected})")
    return " | ".join(terms)


def macos_filterset(packages):
    return " | ".join(filterset for package in packages
                      if (filterset := target_filterset(package, macos_only_tests(package))))


def vera_package_filterset(package):
    return target_filterset(package, VERA_TESTS[package])


def run_vera_tests(packages, lean=None):
    """The `vera` tests of an archive's packages, built apart from the archive in
    one unified `cargo nextest run` against the runner's shared target tree and
    compiler cache: enabling the feature in the archive would build every
    archived crate against a gents-store with the Vera node, while splitting by
    target kind gives Cargo different package/feature graphs and recompiles the
    shared stack twice."""
    if not packages:
        return
    os.environ.pop("GENTS_TEST_BINARIES_PREBUILT", None)
    targets = sorted({target for package in packages for target in VERA_TESTS[package]})
    target_flags = [flag for target in targets for flag in target]
    features = ",".join(f"{package}/vera" for package in packages)
    filterset = " | ".join(vera_package_filterset(package) for package in packages)
    expected = {binary_id(package, target) for package in packages for target in VERA_TESTS[package]}
    native_tests(f"{' '.join(packages)} (vera)", packages, [*target_flags, "--features", features],
                 filterset, expected, profile=os.environ.get("PROFILE") or ARCHIVE_PROFILE,
                 lean=lean, exact_binaries=True)


def native_tests(label, packages, flags, filterset, expected, profile=None, extra_features=(), lean=None,
                 exact_binaries=False):
    """One `cargo nextest run`: one build, one parallel pool across its crates and binaries.

    Its JUnit report then fails a crate, or a macOS-only target, that ran no
    test, as `cargo_test` did. `expected` holds binary ids, or packages for
    every binary of one unless `exact_binaries` is set. When `lean` is a cold deferred `LeanContract`, builds
    with `nextest run --no-run` beside `lake build` and waits for the contract
    before running tests.
    """
    build_args = [*[flag for package in packages for flag in ("-p", package)], *flags]
    features = sorted({
        *(feature for package in packages for feature in feature_flags(package)[1:]),
        *extra_features,
    })
    if features:
        build_args += ["--features", ",".join(features)]
    profile = profile or os.environ.get("PROFILE")
    if profile:
        build_args += ["--cargo-profile", profile]
    # Tests that spawn Cargo for plugin builds must not inherit the job's target directory.
    target_dir = os.environ.get("CARGO_TARGET_DIR")
    drop = ()
    if target_dir:
        build_args += ["--target-dir", target_dir]
        drop = ("CARGO_TARGET_DIR",)
    run_args = list(build_args)
    if filterset:
        run_args += ["-E", filterset]
    run_args += ["--profile", "ci", "--no-tests", "fail"]
    if os.environ.get("RUST_TEST_THREADS"):
        run_args += ["--test-threads", os.environ["RUST_TEST_THREADS"]]
    if lean is not None:
        if getattr(lean, "cached", True):
            if not lean.wait():
                return
        else:
            if not nextest(["run", "--no-run", *build_args], label=f"build {label}", drop_env=drop):
                return
            if not lean.wait():
                return
    junit = ROOT / "target" / "nextest" / "ci" / "junit.xml"
    junit.unlink(missing_ok=True)
    nextest(["run", *run_args], label=label, drop_env=drop)
    if not junit.exists():
        return
    ran = junit_outcomes(junit)
    problems = []
    for key in sorted(expected):
        count = sum(1 for binary, _ in ran
                    if binary == key or (not exact_binaries and binary.startswith(key + "::")))
        if key in NO_TESTS and count:
            problems.append(f"{key} ran tests but is listed in NO_TESTS; remove it from the list")
        elif key not in NO_TESTS and not count:
            problems.append(f"{key} selected zero tests")
    for problem in problems:
        print(f"::error::{label}: {problem}", flush=True)
    results.append((f"{label}: selection", "ok" if not problems else "; ".join(problems), f"{len(ran)} ran", 0))


def run_native(entry, packages):
    if sys.platform != "darwin":
        fail(f"test:{entry['job']} runs tests that compile only on macOS; this host is {sys.platform}")
    lean = LeanContract.start()
    try:
        if packages:
            native_tests(" ".join(packages), packages, [], None, set(packages), lean=lean)
        macos_packages = list(entry.get("macos_tests", []))
        journey = bool(entry.get("journey"))
        if not macos_packages and not journey:
            return
        # Combine macOS-only tests and the native client runtime journey into one
        # package/feature graph so Cargo compiles the shared runtime stack, all
        # test harnesses and the runtime binaries (`gents` and `gents-client-host`
        # via `--test integration`, `gents-media-host` via `--test protocol`) in
        # one nextest build instead of a separate `cargo build` that leaves
        # `lib (test)` targets unbuilt.
        unified_packages = list(dict.fromkeys([
            *macos_packages,
            *(["gents-cli", "gents-client-host", "gents-media-host"] if journey else []),
        ]))
        target_pairs = sorted({
            *(target for package in macos_packages for target in macos_only_tests(package)),
            *({("--test", "integration"), ("--test", "protocol")} if journey else set()),
        })
        target_flags = [flag for pair in target_pairs for flag in pair]
        extra_features = ("gents-client-host/runtime-e2e",) if journey else ()
        terms = []
        expected = {binary_id(package, target) for package in macos_packages for target in macos_only_tests(package)}
        if macos_packages:
            terms.append(f"({macos_filterset(macos_packages)})")
        if journey:
            terms.append("(binary_id(=gents-client-host::integration) & test(/^runtime::/))")
            expected.add("gents-client-host::integration")
            if os.environ.get("GITHUB_ACTIONS") and os.environ.get("CARGO_TARGET_DIR"):
                sh(["python3", ".github/scripts/ensure-rust-build-space.py", os.environ["CARGO_TARGET_DIR"]])
        label = " ".join(unified_packages) + (" (macOS only + runtime journey)" if journey else " (macOS only)")
        native_tests(label, unified_packages, target_flags, " | ".join(terms), expected,
                     extra_features=extra_features, lean=None if packages else lean)
    finally:
        if lean is not None:
            lean.stop()


SUMMARY = re.compile(r"^\s*Summary \[\s*([\d.]+)s\] (\d+) tests? run: (.*)$")


# Slices of one run can share a host, and each test process starts its own
# embedded node: 3 slices at 12 threads took a 32-core minisforum from load
# 20 to over 100, where 8 threads each kept it under 80 (dispatch 43739322437).
SLICE_THREADS = 8


def archive_dir():
    """Where `build:` writes the archive and `shard:` reads it (the workflow's artifact directory)."""
    if os.environ.get("GATE_ARCHIVE_DIR"):
        return Path(os.environ["GATE_ARCHIVE_DIR"])
    if os.environ.get("GITHUB_ACTIONS") and os.environ.get("RUNNER_TEMP"):
        return Path(os.environ["RUNNER_TEMP"]) / "gents-tests"
    return ROOT / "target" / "gents-tests"


def nextest(arguments, cwd=ROOT, label=None, expect=None, extra_env=None, drop_env=(), stdout_file=None):
    """`cargo nextest`, recording the summary's counts. When `stdout_file` is
    given, stdout is written directly to that path (e.g. clean JSON from
    `nextest list`) while stderr streams live through the pipe-drain guard."""
    command = ["cargo", "nextest", *arguments]
    env = {**os.environ, **(extra_env or {})}
    for name in drop_env:
        env.pop(name, None)
    env.setdefault("RUST_MIN_STACK", "16777216")
    print(f"\n$ {shlex.join(command)}", flush=True)
    started = time.time()
    counts = ""
    state = {}
    isolate = bool(arguments) and arguments[0] == "run" and "--no-run" not in arguments
    env_ctx = load_test_env().hermetic_test_env(env) if isolate else contextlib.nullcontext(env)
    with env_ctx as run_env:
        if stdout_file is not None:
            with open(stdout_file, "wb") as sink:
                process = subprocess.Popen(command, cwd=cwd, env=run_env, stdout=sink, stderr=subprocess.PIPE,
                                           start_new_session=True)
                for raw in output_lines(process, state, stream=process.stderr):
                    line = raw.decode("utf-8", "replace")
                    sys.stdout.write(line)
                    sys.stdout.flush()
                process.wait()
                process.stderr.close()
        else:
            process = subprocess.Popen(command, cwd=cwd, env=run_env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                       start_new_session=True)
            for raw in output_lines(process, state):
                line = raw.decode("utf-8", "replace")
                sys.stdout.write(line)
                sys.stdout.flush()
                if match := SUMMARY.match(line.rstrip()):
                    counts = f"{match.group(2)} run: {match.group(3).strip()}"
            process.wait()
            process.stdout.close()
        if state.get("pipe_held"):
            verdict = pipe_held_verdict(process)
        else:
            verdict = "ok" if process.returncode == 0 else f"exit {process.returncode}"
    results.append((label or shlex.join(command), verdict, counts, time.time() - started))
    if verdict != "ok":
        print(f"::error::{label}: {verdict} ({counts})", flush=True)
    return verdict == "ok"


def parse_listed_tests(raw):
    """Parse `cargo nextest list --message-format json` stdout into
    (package -> (tests, ignored), list[Path] of test binaries)."""
    tests, binaries = {}, []
    for suite in json.loads(raw)["rust-suites"].values():
        binaries.append(Path(suite["binary-path"]))
        package = suite["package-name"]
        total, ignored = tests.get(package, (0, 0))
        cases = suite["testcases"].values()
        tests[package] = (total + len(cases), ignored + sum(1 for case in cases if case.get("ignored")))
    return tests, binaries


def listed_tests(selection, workspace):
    """Package -> (tests, ignored) that `cargo nextest list <selection>` finds, and
    the paths of its test binaries. `selection` names an archive or a build."""
    raw = subprocess.run(["cargo", "nextest", "list", *selection, "--message-format", "json", "--run-ignored", "all"],
                         cwd=workspace, check=True, stdout=subprocess.PIPE).stdout
    return parse_listed_tests(raw)


def junit_outcomes(path):
    """(binary id, test name) -> passed, from nextest's JUnit report."""
    outcomes = {}
    if not Path(path).exists():
        return outcomes
    for case in ElementTree.parse(path).getroot().iter("testcase"):
        failed = any(child.tag in ("failure", "error", "flakyFailure", "rerunFailure") for child in case)
        skipped = any(child.tag == "skipped" for child in case)
        if not skipped:
            outcomes[(case.get("classname"), case.get("name"))] = not failed
    return outcomes


def unrelocatable(binaries, source):
    """Binaries holding the build checkout's path: compile-time env!("CARGO_MANIFEST_DIR"),
    CARGO_BIN_EXE_<name> or CARGO_TARGET_TMPDIR, which a shard's checkout cannot satisfy."""
    needle = re.compile(re.escape(str(source).encode()) + rb"/(?!target/)")
    found = []
    for binary in binaries:
        if binary.is_file() and needle.search(binary.read_bytes()):
            found.append(binary.name)
    return sorted(found)


DOC_FENCE = re.compile(r"^\s*(?://[/!]|#!?\[doc\s*=).*```(?!\s*(?:text|ignore)\b)")


def doctests(packages):
    """Doc comments that rustdoc would test. nextest does not run doctests and
    none exist today, so the archive job refuses the first one instead of
    letting it go unrun; add a `cargo test --doc` step when one is wanted."""
    members = workspace()
    found = []
    for package in packages:
        for path in sorted((ROOT / members[package][0]).rglob("*.rs")):
            if "target" in path.relative_to(ROOT).parts:
                continue
            for number, line in enumerate(path.read_text(errors="replace").splitlines(), 1):
                if DOC_FENCE.match(line):
                    found.append(f"{path.relative_to(ROOT)}:{number}")
    return found


def run_build(selection, name, partition=None):
    """Build every selected crate's tests once, in one Cargo invocation.

    A slice that runs here builds and runs them in this checkout. For shards
    they go into a nextest archive, built in CI from a worktree under
    RUNNER_TEMP that the runner removes after the job, so a test binary can
    only reach source files through the runtime paths a shard remaps to its own
    checkout. `build:<name>:<partition>` runs only that partition of the tests;
    `build:<name>` (`make gate`) runs them all.
    """
    entries = [entry for entry in selection["archives"] if entry["archive"] == name]
    if partition is None:
        if not entries:
            fail(f"build {name} is not selected by this plan")
        entry = {key: value for key, value in entries[0].items() if key not in ("partition", "partitions")}
        entry["packages"] = " ".join(dict.fromkeys(pkg for item in entries for pkg in item["packages"].split()))
        entry["go"] = any(item.get("go") for item in entries)
    else:
        entry = next((entry for entry in entries if entry.get("partition") == partition), None)
        if entry is None:
            fail(f"build {name}:{partition} is not selected by this plan")
    lean = LeanContract.start() if entry.get("run") else None
    try:
        build_and_run(entry, name, lean)
    finally:
        if lean is not None:
            lean.stop()


def run_vera(selection, name, partition=None):
    """The Vera tests of the portable crates: `vera:<name>:<partition>` runs one
    partition's build, `vera:<name>` (`make gate`) all of them in one."""
    entries = [entry for entry in selection["vera"] if entry["archive"] == name
               and partition in (None, entry["partition"])]
    if not entries:
        fail(f"vera {name}{'' if partition is None else f':{partition}'} is not selected by this plan")
    if not system_preflight():
        return
    lean = LeanContract.start()
    try:
        run_vera_tests([package for entry in entries for package in entry["packages"].split()], lean=lean)
    finally:
        if lean is not None:
            lean.stop()


def show_timings(report, count=15):
    """The compile's slowest units from Cargo's --timings report, so a job's
    log says where its compile went."""
    try:
        text = report.read_text()
        units = json.loads(re.search(r"const UNIT_DATA = (\[.*?\]);\n", text, re.S).group(1))
    except (OSError, AttributeError, ValueError):
        return
    end = max((unit["start"] + unit["duration"] for unit in units), default=0)
    print(f"\nCompile: {len(units)} units in {end:.0f} s; the slowest:", flush=True)
    for unit in sorted(units, key=lambda unit: -unit["duration"])[:count]:
        print(f"  {unit['duration']:7.1f} s  from {unit['start']:6.1f} s  {unit['name']} {unit['target'].strip()}",
              flush=True)


class LeanContract:
    """The Lean conformance contract the Lean-backed tests load, built beside
    the Rust compile rather than before it (rust-runner `lean-contract: deferred`):
    it took 2.5 to 10 minutes ahead of the compile in PR #3926's runs. Tests
    must not start before it is built: they would each build it on first use
    under a shared lock, with their output captured.

    When the persistent SHA-256 cache already holds a fresh snapshot for the
    current Lean sources, skips `lake build` completely so Cargo gets 100% of
    the host's CPUs; when cold, builds `contracts` (falling back to `:olean`)
    and warms the shared cache once before tests start."""

    TARGET = "contracts"
    FALLBACK_TARGET = "Proofs.Conformance.Contracts:olean"

    def __init__(self, process, log, cached=False, check_seconds=0.0, prebuilt_path=None):
        self.process = process
        self.log = log
        self.cached = cached
        self.check_seconds = check_seconds
        self.prebuilt_path = prebuilt_path

    @classmethod
    def start(cls):
        started = time.time()
        proofs = ROOT / PROOFS
        prebuilt = try_load_prebuilt_contract_snapshot(proofs)
        if prebuilt is not None:
            print(f"\n$ Using prebuilt Lean contract snapshot -> {prebuilt}; skipping lake build", flush=True)
            return cls(None, None, cached=True, check_seconds=time.time() - started, prebuilt_path=prebuilt)
        if not shutil.which("lake"):
            return None
        if contract_cache_fresh(proofs):
            print("\n$ Lean contract snapshot cache is fresh; skipping lake build", flush=True)
            return cls(None, None, cached=True, check_seconds=time.time() - started)
        log = tempfile.NamedTemporaryFile(prefix="gate-lean-contract-", suffix=".log", delete=False)
        print(f"\n$ lake build {cls.TARGET} (beside the Rust compile; output in {log.name})", flush=True)
        process = subprocess.Popen(["lake", "build", cls.TARGET], cwd=proofs, env=lean_exe_env(proofs),
                                   stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        return cls(process, log, cached=False)

    def wait(self):
        """True once the contract snapshot is warm; falls back to the olean target if native linking fails."""
        proofs = ROOT / PROOFS
        if self.cached:
            if self.prebuilt_path is None:
                export_prebuilt_contract_snapshot(proofs)
            else:
                directory = lean_contract_artifact_dir()
                if directory is not None and self.prebuilt_path.resolve() != (directory / LEAN_CONTRACT_SNAPSHOT_NAME).resolve():
                    export_prebuilt_contract_snapshot(proofs, source_path=self.prebuilt_path)
            results.append(("lean contract (cached)", "ok", "", self.check_seconds))
            return True
        wait_started = time.time()
        code = self.process.wait()
        self.log.close()
        target = self.TARGET
        exe_built = code == 0
        if code != 0:
            print(f"gate: lake build {self.TARGET} exited {code}; falling back to {self.FALLBACK_TARGET}", flush=True)
            with open(self.log.name, "ab") as handle:
                fallback = subprocess.run(["lake", "build", self.FALLBACK_TARGET], cwd=proofs,
                                          stdout=handle, stderr=subprocess.STDOUT, check=False)
            code = fallback.returncode
            target = self.FALLBACK_TARGET
        emit_failed = False
        if code == 0 and not contract_cache_fresh(proofs):
            # Materialize the snapshot once into gents-lean-contract's shared cache
            # so parallel test processes hit the warm cache immediately.
            with tempfile.NamedTemporaryFile(prefix="gate-lean-snap-", suffix=".txt", delete=False) as snap:
                snap_path = Path(snap.name)
            try:
                exe_name = "contracts.exe" if sys.platform == "win32" else "contracts"
                exe_path = proofs / ".lake/build/bin" / exe_name
                emitted = False
                if exe_built and exe_path.is_file():
                    with open(snap_path, "wb") as handle:
                        ran = subprocess.run([str(exe_path)], cwd=proofs, stdout=handle, check=False)
                    emitted = ran.returncode == 0 and snapshot_has_sentinels(snap_path)
                if not emitted:
                    with open(snap_path, "wb") as handle:
                        ran = subprocess.run(["lake", "env", "lean", "--run", "Proofs/Conformance/Contracts.lean"],
                                             cwd=proofs, stdout=handle, check=False)
                    emitted = ran.returncode == 0 and snapshot_has_sentinels(snap_path)
                if emitted:
                    write_contract_cache(proofs, snap_path)
                    export_prebuilt_contract_snapshot(proofs, source_path=snap_path)
                else:
                    emit_failed = True
            finally:
                snap_path.unlink(missing_ok=True)
        elif code == 0:
            export_prebuilt_contract_snapshot(proofs)
        if code != 0:
            verdict = f"exit {code}"
        elif emit_failed:
            verdict = "failed to emit lean contract snapshot"
        else:
            verdict = "ok"
        results.append((f"lake build {target} (wait)", verdict, "", time.time() - wait_started))
        if verdict != "ok":
            sys.stdout.write(Path(self.log.name).read_text(errors="replace")[-20000:])
            print(f"::error::lake build {target} (wait): {verdict}", flush=True)
        return verdict == "ok"

    def stop(self):
        if self.process is not None and self.process.poll() is None:
            os.killpg(self.process.pid, signal.SIGTERM)
            self.process.wait()
        if self.log is not None:
            self.log.close()
            Path(self.log.name).unlink(missing_ok=True)


# Packages whose tests run another package's binary from beside the test
# binary when GENTS_TEST_BINARIES_PREBUILT is set: the build must include that
# package too, or a plan that tests only the first (a draft, a partition) finds
# no helper (#3950).
TEST_HELPER_PACKAGES = {
    "gents": ("gents-fs-runner",),
    "gents-tools": ("gents-fs-runner",),
}


def archive_packages(packages):
    """The packages an archive builds: the tested ones and the helpers their tests run."""
    helpers = [helper for package in packages for helper in TEST_HELPER_PACKAGES.get(package, ())]
    return list(dict.fromkeys([*packages, *helpers]))


def build_arguments(packages):
    """The Cargo selection of a portable build: its packages and their helpers, features and profile."""
    features = [PACKAGE_FEATURES[package] for package in packages
                if package in PACKAGE_FEATURES]
    arguments = [flag for package in archive_packages(packages) for flag in ("-p", package)]
    if features:
        arguments += ["--features", ",".join(features)]
    return [*arguments, "--cargo-profile", os.environ.get("PROFILE") or ARCHIVE_PROFILE]


def build_and_run(entry, name, lean):
    """A slice that runs in its build job builds and runs in this checkout: an
    archive is written only for shards to run on other runners. Archiving the
    in-job slice wrote about 20 GB per job and extracted it twice, and one job
    failed extracting it with ENOSPC (2026-11-20)."""
    packages = entry["packages"].split()
    if not system_preflight():
        return
    if entry.get("run"):
        build_here(entry, name, lean, packages)
    else:
        build_archive(name, packages)


def build_here(entry, name, lean, packages):
    selection = build_arguments(packages)
    # One `cargo nextest list --message-format json` builds every test binary
    # of the selection, writes Cargo's timing report and emits the test list
    # for `check_listing` without a second Cargo/nextest pass.
    with tempfile.TemporaryDirectory(prefix="gents-nextest-list-") as scratch:
        listing_path = Path(scratch) / "listing.json"
        built = nextest(["list", *selection, "--timings", "--message-format", "json", "--run-ignored", "all"],
                        label=f"build {name}: {len(packages)} crates", stdout_file=listing_path)
        show_timings(Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "target") / "cargo-timings" / "cargo-timing.html")
        if not built:
            return
        listed = None
        if listing_path.is_file() and listing_path.stat().st_size > 0:
            try:
                listed = parse_listed_tests(listing_path.read_bytes())
            except (OSError, ValueError, KeyError) as error:
                results.append((f"check {name} build", f"listing parse failed: {error}", "", 0))
                return
    problems = check_listing(name, packages, selection, ROOT, listed=listed)
    if problems is None:
        return
    built = lean is None or lean.wait()
    if not problems and built:
        # Tests that would otherwise `cargo build` a helper binary use the one built beside them.
        os.environ["GENTS_TEST_BINARIES_PREBUILT"] = "1"
        nextest(["run", *selection, *test_run_arguments(entry)], label=f"run {name}")


def build_archive(name, packages):
    source = ROOT
    if os.environ.get("GITHUB_ACTIONS") and os.environ.get("RUNNER_TEMP"):
        source = Path(os.environ["RUNNER_TEMP"]) / ARCHIVE_SOURCE
        subprocess.run(["git", "worktree", "remove", "--force", str(source)], cwd=ROOT,
                       stderr=subprocess.DEVNULL, check=False)
        subprocess.run(["git", "worktree", "prune"], cwd=ROOT, check=False)
        if not sh(["git", "worktree", "add", "--detach", str(source), "HEAD"]):
            return
    output = archive_dir()
    output.mkdir(parents=True, exist_ok=True)
    archive = output / f"{name}.tar.zst"
    arguments = ["archive", *build_arguments(packages), "--archive-file", str(archive), "--timings"]
    built = nextest(arguments, cwd=source, label=f"build {name}: {len(packages)} crates")
    show_timings(Path(os.environ.get("CARGO_TARGET_DIR") or source / "target") / "cargo-timings" / "cargo-timing.html")
    if not built:
        return
    check_listing(name, packages, ["--archive-file", str(archive), "--workspace-remap", str(source)], source,
                  output=output)


def check_listing(name, packages, selection, source, output=None, listed=None):
    """The per-package test counts against NO_TESTS, the doctest check and, for an
    archive (`output`), relocatability. None when the listing failed, else the problems."""
    started = time.time()
    if listed is not None:
        tests, binaries = listed
    else:
        try:
            tests, binaries = listed_tests(selection, source)
        except subprocess.CalledProcessError as error:
            results.append((f"check {name} build", f"listing failed: exit {error.returncode}", "",
                            time.time() - started))
            return None
    problems = []
    for package in packages:
        total, _ = tests.get(package, (0, 0))
        if package in NO_TESTS and total:
            problems.append(f"{package} has {total} tests but is listed in NO_TESTS; remove it from the list")
        elif package not in NO_TESTS and not total:
            problems.append(f"{package} selected zero tests")
    if fences := doctests(packages):
        problems.append(f"doc comments hold code blocks rustdoc would test, which nextest does not run "
                        f"(tag them text or ignore, or add a doctest step): {', '.join(fences[:10])}")
    if output is not None:
        # Shards run the binaries from another checkout; the build job's own run uses this one.
        if stuck := unrelocatable(binaries, source):
            problems.append(f"test binaries embed the build checkout's path {source}: {', '.join(stuck)}")
        (output / f"{name}.tests.json").write_text(json.dumps(tests, indent=2, sort_keys=True))
    total = sum(count for count, _ in tests.values())
    ignored = sum(count for _, count in tests.values())
    for problem in problems:
        print(f"::error::{problem}", flush=True)
    results.append((f"check {name} build", "ok" if not problems else "; ".join(problems),
                    f"{total} tests listed, {ignored} ignored", time.time() - started))
    return problems


def test_run_arguments(entry):
    """The in-job run's nextest options: the CI profile and the job's test threads.
    Partitioned builds already assign disjoint crates per partition."""
    arguments = ["--profile", "ci"]
    if os.environ.get("RUST_TEST_THREADS"):
        arguments += ["--test-threads", os.environ["RUST_TEST_THREADS"]]
    return arguments


def run_shard(selection, name, index=None):
    """Run one slice of an archive against this checkout; without an index, all of it."""
    archive = archive_dir() / f"{name}.tar.zst"
    arguments = ["run", "--archive-file", str(archive), "--workspace-remap", str(ROOT), "--profile", "ci"]
    label = f"shard {name}"
    if index is not None:
        entry = next((entry for entry in selection["shards"]
                      if entry["archive"] == name and entry["index"] == index), None)
        if entry is None:
            fail(f"shard {name}:{index} is not selected by this plan")
        arguments += ["--partition", f"slice:{index}/{entry['count']}"]
        label = f"shard {name} {index}/{entry['count']}"
    threads = os.environ.get("RUST_TEST_THREADS")
    if index is not None:
        threads = str(min(int(threads or SLICE_THREADS), SLICE_THREADS))
    if threads:
        arguments += ["--test-threads", threads]
    # Tests that would otherwise `cargo build` a helper binary use the archived one.
    try_load_prebuilt_contract_snapshot(ROOT / PROOFS)
    os.environ["GENTS_TEST_BINARIES_PREBUILT"] = "1"
    nextest(arguments, label=label)


def using_kache():
    """True when RUSTC_WRAPPER points to kache (rather than sccache or direct rustc)."""
    wrapper = os.environ.get("RUSTC_WRAPPER", "").strip()
    return bool(wrapper) and Path(wrapper).name == "kache"


# The side trees' directories inside a kept tree;
# .github/scripts/ensure-rust-build-space.py reclaims them first.
SIDE_TREES = ("live-e2e", "vera", "wasm32-wasip1")


def side_tree_env(name):
    """A lint variant's build environment.

    The live-e2e, vera and wasm32-wasip1 builds each compile under a feature
    set or target no other build shares (11 min from scratch on a Studio,
    #3926). Under sccache (which does not serve these well under host
    contention) they drop RUSTC_WRAPPER and build incrementally in their own
    tree inside the kept one, so incremental units do not clobber the main
    tree; the side tree survives `git clean` and counts toward the runner's
    reclamation. Under kache they keep RUSTC_WRAPPER with CARGO_INCREMENTAL=0
    and build in the job's tree: Cargo keys a unit by its features and target
    and nothing incremental is written, so the variants and the product build
    reuse the units they share.
    """
    if name not in SIDE_TREES:
        fail(f"unknown side tree {name}")
    if using_kache():
        return {"CARGO_INCREMENTAL": "0"}
    target = os.environ.get("CARGO_TARGET_DIR")
    env = {"CARGO_TARGET_DIR": str(Path(target) / name)} if target else {}
    return {**env, "CARGO_INCREMENTAL": "1", "RUSTC_WRAPPER": ""}


def keep_core_packs_fresh():
    """Give gents-core-packs' build script a core packs directory that outlives the checkout.

    The build script creates and watches its directory (default
    target/core-packs). The checkout's `git clean` deletes that directory
    before every job, and a directory created during a build reruns the script
    once more, which recompiles gents-cli and gents-client-host above it. A CI
    runner therefore keeps an empty directory beside its Cargo target. Empty,
    it embeds the same no archives a missing directory does.
    """
    if os.environ.get("GENTS_CORE_PACKS_DIR"):
        return
    if os.environ.get("GITHUB_ACTIONS") and os.environ.get("CARGO_TARGET_DIR"):
        directory = Path(os.environ["CARGO_TARGET_DIR"]) / "core-packs-none"
        os.environ["GENTS_CORE_PACKS_DIR"] = str(directory)
    else:
        directory = ROOT / "target" / "core-packs"
    directory.mkdir(parents=True, exist_ok=True)


def node_prerequisites():
    minimum = json.loads((ROOT / "package.json").read_text())["engines"]["node"]
    match = re.fullmatch(r">=(\d+)", minimum)
    if not match:
        fail(f"cannot check the Node.js requirement {minimum!r}")
    version = int(match[1])
    return {
        f"Node.js {minimum}": (("node", "--version"), r"^v?(\d+)\.", version),
        "npm": (("npm", "--version"),),
    }


LEAN_PREREQUISITE = "Lean (install elan and use the repository toolchain)"
NEXTEST_PREREQUISITE = "cargo nextest (cargo install cargo-nextest --locked)"

HAKARI_PREREQUISITE = "cargo hakari (cargo install cargo-hakari)"
CLIPPY_PREREQUISITE = "cargo clippy"

DIRECT_JOBS = {
    "fmt": (run_fmt, {"cargo fmt": (("cargo", "fmt", "--version"),)}),
    "lint": (run_lint, {
        HAKARI_PREREQUISITE: (("cargo", "hakari", "--version"),),
        CLIPPY_PREREQUISITE: (("cargo", "clippy", "--version"),),
    }),
    "lint:check": (lambda selection: run_lint(selection, "check"), {
        HAKARI_PREREQUISITE: (("cargo", "hakari", "--version"),),
    }),
    "lint:clippy": (lambda selection: run_lint(selection, "clippy"), {
        CLIPPY_PREREQUISITE: (("cargo", "clippy", "--version"),),
    }),
    "lint-variants": (run_lint_variants, {}),
    "lean-contract": (run_lean_contract, {}),
    "contract": (run_contract, {
        "Python 3.10+": (("python3", "--version"), r"^Python 3\.(\d+)", 10),
    }),
    "notary-control": (lambda _selection: run_notary_control(), {}),
}


def local_prerequisites(selection, job):
    tools = dict(DIRECT_JOBS.get(job, (None, {}))[1])
    if job == "lint" and selection.get("lint_passes"):
        tools = {}
        for entry in selection["lint_passes"]:
            tools.update(DIRECT_JOBS.get(entry["unit"], (None, {}))[1])
    if job in TS_JOBS or (job == "contract" and selection["contract"].get("ts_lean")):
        tools.update(node_prerequisites())
    if job in ("contract", "lean-contract") or job.startswith(("build:", "test:", "vera:")):
        tools[LEAN_PREREQUISITE] = (("lake", "--version"), None, None, ROOT / PROOFS)
    if job == "contract" and (lake := os.environ.get("LAKE", "lake")) != "lake":
        tools[f"LAKE ({lake})"] = ((lake, "--version"), None, None, ROOT / PROOFS)
    if job.startswith(("build:", "shard:", "vera:")) or job in {f"test:{NATIVE}", f"test:{MACOS_ONLY}"}:
        tools[NEXTEST_PREREQUISITE] = (("cargo", "nextest", "--version"),)
    if job == "lint-variants":
        variants = {entry["variant"] for entry in selection.get("lint_variants", [])}
        if variants & {"live-e2e", "vera-cli", "wasi"}:
            tools["cargo"] = (("cargo", "--version"),)
        if "live-e2e" in variants:
            tools[CLIPPY_PREREQUISITE] = DIRECT_JOBS["lint:clippy"][1][CLIPPY_PREREQUISITE]
        if "wasi" in variants:
            tools["wasm32-wasip1 (rustup target add wasm32-wasip1)"] = (
                ("rustup", "target", "list", "--installed"), r"(?m)^wasm32-wasip1$")
    return tools


def missing_local_prerequisites(selection):
    @functools.cache
    def available(command, pattern=None, minimum=None, cwd=ROOT):
        try:
            result = subprocess.run(command, cwd=cwd, capture_output=True, text=True, timeout=5)
        except (OSError, subprocess.TimeoutExpired):
            return False
        if result.returncode:
            return False
        if pattern is None:
            return True
        found = re.search(pattern, result.stdout)
        return bool(found and (minimum is None or int(found[1]) >= minimum))

    missing = {}
    for job in selection["jobs"]:
        absent = [name for name, probe in local_prerequisites(selection, job).items()
                  if not available(*probe)]
        if absent:
            missing[job] = absent
    for job in selection["jobs"]:
        if job.startswith("shard:"):
            build_job = f"build:{job.split(':', 2)[1]}"
            if build_job in missing:
                missing[job] = list(dict.fromkeys([*missing.get(job, []), *missing[build_job]]))
    return missing


def run(selection, job):
    keep_core_packs_fresh()
    if job.startswith(("shard:", "build:", "vera:")) and job.count(":") == 2:
        prefix, name, raw_index = job.split(":")
        if f"{prefix}:{name}" not in selection["jobs"]:
            print(f"gate: {prefix}:{name} is not selected by this plan; nothing to do")
            return
        index = int(raw_index) if raw_index.isdigit() else raw_index
        {"shard": run_shard, "build": run_build, "vera": run_vera}[prefix](selection, name, index)
        return
    if job.startswith("lint:"):
        if job in DIRECT_JOBS and "lint" not in selection["jobs"]:
            print(f"gate: {job} is not selected by this plan; nothing to do")
            return
        run_lint(selection, job.split(":", 1)[1])
        return
    if job.startswith("lint-variants:"):
        variant = job.split(":", 1)[1]
        if variant not in LINT_VARIANTS:
            fail(f"unknown lint variant {variant}")
        if "lint-variants" not in selection["jobs"]:
            print(f"gate: {job} is not selected by this plan; nothing to do")
            return
        run_lint_variants(selection, variant)
        return
    if job not in selection["jobs"]:
        print(f"gate: {job} is not selected by this plan; nothing to do")
        return
    if job in DIRECT_JOBS:
        DIRECT_JOBS[job][0](selection)
    elif job in TS_JOBS:
        run_ts(job)
    elif job.startswith("test:"):
        run_test(selection, job[5:])
    elif job.startswith("build:"):
        run_build(selection, job[6:])
    elif job.startswith("shard:"):
        run_shard(selection, job[6:])
    elif job.startswith("vera:"):
        run_vera(selection, job[5:])
    else:
        fail(f"unknown job {job}")


# The workflow job that runs each plan job, and the jobs every event runs.
WORKFLOW_JOBS = {
    "fmt": "fmt", "lint": "lint", "lint-variants": "lint-variants", "lean-contract": "lean-contract",
    "contract": "contract", "notary-control": "notary-control-tests", "ts-packages": "desktop-packages",
    "ts-unit": "desktop-ui", "ts-mobile-perf": "desktop-ui", "ts-browser": "desktop-ui",
    "ts-fuzz": "desktop-ui-bombadil",
}
# Matrix jobs: a plan job `<prefix>:<name>` runs in the workflow job `<prefix>`.
MATRIX_JOBS = ("test", "build", "shard", "vera")
ALWAYS = ("plan", "repository-guard", "publish-control-tests", "triage-hygiene")


def workflow_job(job):
    prefix = job.split(":", 1)[0]
    return prefix if prefix in MATRIX_JOBS and ":" in job else WORKFLOW_JOBS[job]


# ---- reuse: never run a unit twice on the same inputs (reuse.py) ----

# Plan entry fields that say where a unit runs, not what it does; the platform
# stands for them in its key.
PLACEMENT = ("runs_on", "build_jobs", "test_threads", "timeout", "unit")


def workflow_role(job):
    """The runner role ci.yml routes a non-matrix workflow job to."""
    block = re.search(rf"^  {re.escape(job)}:\n(.*?)(?=^  \S|\Z)", CI_WORKFLOW.read_text(), re.M | re.S)
    return re.search(r"runs_on\.([\w-]+)", block.group(1)).group(1)


def reuse_units(selection):
    """Each unit of work the plan selected that may be reused: a job, or an
    entry of a job's matrix, with the files its key covers (`reaches`). Rust
    builds and tests cover every file the gate does not classify inert: tests
    in 19 crates read beyond their crate's dependency closure (the structure
    ratchets and the consumer scan read every crate's sources), so the crate
    graph is not their closure. Shards are never reused: they run an archive
    their build job uploads."""
    def placed(entry):
        return {key: value for key, value in entry.items() if key not in PLACEMENT}

    def routed(job):
        return selection["runs_on"][workflow_role(WORKFLOW_JOBS[job])]

    units = []
    jobs = set(selection["jobs"])
    if "fmt" in jobs:
        units.append({"unit": "fmt", "job": "fmt", "slice": {}, "closure": "fmt", "runs_on": routed("fmt")})
    if "lint" in jobs:
        lint_all = bool(selection.get("everything") or selection.get("lint_workspace"))
        lint = {"workspace": True} if lint_all else {"built": selection.get("built")}
        for entry in selection.get("lint_passes", []):
            closure = "lint" if entry["pass"] == "clippy" else "gated"
            units.append({"unit": entry["unit"], "job": "lint", "slice": {**placed(entry), **lint},
                          "closure": closure, "runs_on": routed("lint")})
    for entry in selection.get("lint_variants", []):
        closure = "lint" if entry["variant"] == "live-e2e" else "gated"
        units.append({"unit": entry["unit"], "job": "lint-variants", "slice": placed(entry),
                      "closure": closure, "runs_on": entry["runs_on"]})
    if "lean-contract" in jobs:
        units.append({"unit": "lean-contract", "job": "lean-contract", "slice": {}, "closure": "gated",
                      "runs_on": routed("lean-contract")})
    if "contract" in jobs:
        units.append({"unit": "contract", "job": "contract", "slice": selection["contract"], "closure": "gated",
                      "runs_on": routed("contract")})
    if "notary-control" in jobs:
        units.append({"unit": "notary-control", "job": "notary-control", "slice": {}, "closure": "notary",
                      "runs_on": routed("notary-control")})
    if "ts-packages" in jobs:
        units.append({"unit": "ts-packages", "job": "ts-packages", "slice": {}, "closure": "ts-packages",
                      "runs_on": routed("ts-packages")})
    if "ts-fuzz" in jobs:
        units.append({"unit": "ts-fuzz", "job": "ts-fuzz", "slice": {}, "closure": "ts",
                      "runs_on": routed("ts-fuzz")})
    for entry in selection.get("desktop_ui", []):
        units.append({"unit": entry["unit"], "job": entry["unit"].split(":", 1)[0], "slice": placed(entry),
                      "closure": "ts", "runs_on": routed(f"ts-{entry['suite']}")})
    for entry in selection["matrix"]:
        units.append({"unit": entry["unit"], "job": entry["job"], "slice": placed(entry), "closure": "gated",
                      "runs_on": entry["runs_on"]})
    for entry in selection["archives"]:
        if entry.get("run"):
            units.append({"unit": entry["unit"], "job": f"build:{entry['archive']}", "slice": placed(entry),
                          "closure": "gated", "runs_on": entry["runs_on"]})
    for entry in selection.get("vera", []):
        units.append({"unit": entry["unit"], "job": f"vera:{entry['archive']}", "slice": placed(entry),
                      "closure": "gated", "runs_on": entry["runs_on"]})
    return units


def reaches(closure, tags, reach):
    """Whether a file with these classify() tags and scope() is in a unit's
    closure: `tree` holds every file, `gated` every file the gate does not
    classify inert or fmt/lint-config-only, `lint` adds `clippy.toml`, `fmt`
    the crates' files and `rustfmt.toml`, `notary` the notarization scripts,
    `ts-packages` the frontend plus Rust version-lockstep carriers, and `ts`
    the frontend's (each with the paths that select everything)."""
    if closure == "tree":
        return True
    if closure == "gated":
        return tags != {"inert"} and not (tags <= {"fmt", "lint"})
    if closure == "lint":
        return tags != {"inert"} and tags != {"fmt"}
    if closure == "fmt":
        return bool(reach["changed"]) or "fmt" in tags
    if closure == "notary":
        return "notary" in tags or "all" in tags
    if closure == "ts-packages":
        return reach["ts_packages"]
    return reach["ts"]


def unit_keys(selection, members, entries):
    """unit -> its plan job, input key and platform, the key covering the
    files of `entries` (reuse.tree) in the unit's closure."""
    reuse = load_reuse()
    reach = {}
    tagged = []
    for path, mode, blob in entries:
        tags = frozenset(classify(path, members))
        if tags not in reach:
            reach[tags] = scope(tags, members)
        tagged.append((tags, (path, mode, blob)))
    keys = {}
    for unit in reuse_units(selection):
        files = [entry for tags, entry in tagged if reaches(unit["closure"], tags, reach[tags])]
        runner_platform = reuse.platform(unit["runs_on"])
        keys[unit["unit"]] = {"job": unit["job"], "platform": runner_platform,
                              "key": reuse.key(unit["unit"], unit["slice"], runner_platform, files)}
    return keys


def apply_reuse(selection, members, lookup, repository=None, entries=None):
    """The plan with its reuse record: every unit's key and, when `lookup`, the
    run that passed it. A reused unit leaves its matrix, and `run` holds the
    plan jobs some unit of which still runs."""
    reuse = load_reuse()
    keys = unit_keys(selection, members, entries if entries is not None else reuse.tree(ROOT))
    found = reuse.lookup(repository, sorted({info["key"] for info in keys.values()})) if lookup else {}
    for info in keys.values():
        info["run"] = found.get(info["key"])
    reused = {unit for unit, info in keys.items() if info["run"]}
    selection["reuse"] = keys
    for name in ("matrix", "archives", "vera", "desktop_ui", "lint_passes", "lint_variants"):
        selection[name] = [entry for entry in selection[name] if entry["unit"] not in reused]
    selection["run"] = sorted(job for job in selection["jobs"] if job not in reused_jobs(selection))
    return selection


def reused_jobs(selection):
    """The plan jobs every unit of which was reused."""
    units = {}
    for info in selection.get("reuse", {}).values():
        units.setdefault(info["job"], []).append(bool(info.get("run")))
    return {job for job, runs in units.items() if all(runs)}


def reuse_report(selection, repository):
    """A markdown table of each unit: reused from a run, or run."""
    reuse = load_reuse()
    lines = ["| unit | result |", "|---|---|"]
    for unit, info in sorted(selection.get("reuse", {}).items()):
        result = f"reused [run {info['run']}]({reuse.run_url(repository, info['run'])})" if info.get("run") else "ran"
        lines.append(f"| `{unit}` | {result} |")
    return "\n".join(lines) + "\n"


def verdict(needs, fork=False):
    """The `gate` job's decision from its `toJSON(needs)`: a list of problems, empty to pass.

    A job is skipped both when the plan did not select it and when a job it
    needs failed, so a skip passes only for a job the plan left out.
    """
    problems = {}
    known = set(ALWAYS) | set(WORKFLOW_JOBS.values()) | set(MATRIX_JOBS)
    for name in sorted(set(needs) - known):
        problems[name] = "gate needs it but gate.py does not know it; add it to WORKFLOW_JOBS or ALWAYS"
    for name in sorted(known - set(needs)):
        problems[name] = "missing from the gate job's needs"
    for name, job in sorted(needs.items()):
        if job.get("result") not in ("success", "skipped"):
            problems[name] = job.get("result")
    for name in ALWAYS:
        result = needs.get(name, {}).get("result")
        if result != "success":
            problems.setdefault(name, f"runs on every event but was {result}")
    raw = needs.get("plan", {}).get("outputs", {}).get("plan")
    if not raw:
        problems.setdefault("plan", "produced no plan")
        return [f"{name}: {problem}" for name, problem in problems.items()]
    selection = json.loads(raw)
    # A job whose every unit passed before on the same input key did not run.
    reused = reused_jobs(selection)
    for job in selection["jobs"]:
        if job in reused:
            continue
        owner = workflow_job(job)
        result = needs.get(owner, {}).get("result")
        if result != "success":
            reason = (" because this pull request comes from a fork: self-hosted jobs never run fork code. "
                      "A maintainer pushes the change to a branch of this repository to test it"
                      if fork and result == "skipped" else "")
            problems.setdefault(owner, f"the plan selected {job} but it was {result}{reason}")
    return [f"{name}: {problem}" for name, problem in problems.items()]


def emit(selection):
    print(json.dumps(selection, indent=2))
    output = os.environ.get("GITHUB_OUTPUT")
    if output:
        with open(output, "a") as handle:
            handle.write(f"plan={json.dumps(selection)}\n")
            handle.write(f"matrix={json.dumps({'include': selection['matrix']})}\n")
            handle.write(f"jobs={json.dumps(selection.get('run', selection['jobs']))}\n")
            handle.write(f"tests={'true' if selection['matrix'] else 'false'}\n")
            handle.write(f"archives={json.dumps({'include': selection['archives']})}\n")
            handle.write(f"shards={json.dumps({'include': selection['shards']})}\n")
            handle.write(f"vera={json.dumps({'include': selection['vera']})}\n")
            handle.write(f"desktop_ui={json.dumps({'include': selection['desktop_ui']})}\n")
            handle.write(f"lint_passes={json.dumps({'include': selection['lint_passes']})}\n")
            handle.write(f"lint_variants={json.dumps({'include': selection['lint_variants']})}\n")
            proofs_dir = ROOT / PROOFS
            sources_hash = lean_sources_hash(proofs_dir) if proofs_dir.is_dir() else ""
            handle.write(f"lean_sources_hash={sources_hash}\n")
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a") as handle:
            scope = f"everything ({selection['reason'] or 'not a pull request'})" if selection["everything"] else \
                f"{len(selection['affected'])} affected crates from {len(selection['changed'])} changed"
            if selection["tier"] == "draft":
                scope += "; draft: tests cover the changed crates, dependents are tested when ready for review"
            handle.write(f"### Gate plan\n\nScope: {scope}\n\nJobs: {', '.join(selection['jobs']) or 'none'}\n\n")
            for entry in selection.get("lint_passes", []):
                handle.write(f"- `{entry['unit']}`\n")
            for entry in selection.get("lint_variants", []):
                detail = f": {' '.join(entry['packages'])}" if entry.get("packages") else ""
                handle.write(f"- `{entry['unit']}`{detail}\n")
            for entry in selection["matrix"]:
                extra = f"; macOS-only tests of {' '.join(entry['macos_tests'])}" if entry.get("macos_tests") else ""
                extra += "; the native client journey" if entry.get("journey") else ""
                handle.write(f"- `{entry['job']}`: {entry['packages'] or 'no crates of its own'}{extra}\n")
            for entry in selection["archives"]:
                if entry.get("partition") and entry.get("partitions"):
                    handle.write(f"- `build:{entry['archive']}:{entry['partition']}`, running partition "
                                 f"{entry['partition']} of {entry['partitions']} on {entry['runs_on'][-1]}: "
                                 f"{entry['packages']}\n")
                    continue
                handle.write(f"- `build:{entry['archive']}`, then {len(selection['shards'])} "
                             f"`shard:{entry['archive']}` slices: {entry['packages']}\n")
            for entry in selection["vera"]:
                handle.write(f"- `{entry['unit']}`, the Vera tests of partition {entry['partition']} of "
                             f"{entry['partitions']} on {entry['runs_on'][-1]}: {entry['packages']}\n")
            if selection.get("reuse"):
                handle.write("\n### Reuse\n\nA unit is skipped only if an identical input key passed before on "
                             "the same platform.\n\n")
                handle.write(reuse_report(selection, os.environ.get("GITHUB_REPOSITORY", "")))


def main():
    parser = argparse.ArgumentParser()
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("plan", "run", "all"):
        command = commands.add_parser(name)
        command.add_argument("--base", default=os.environ.get("BASE") or "origin/main")
        command.add_argument("--files")
        command.add_argument("--everything", action="store_true")
        if name == "run":
            command.add_argument("job")
        if name == "all":
            command.add_argument("--skip-missing", action="store_true",
                                 help="skip jobs with missing local prerequisites")
    commands.add_parser("packages").add_argument("groups", nargs="+")
    commands.add_parser("verdict", help="decide the gate job from NEEDS (its toJSON(needs))")
    commands.add_parser("record", help="record that a plan unit passed on this runner").add_argument("unit")
    commands.add_parser("latency-sample", help="print the W53 latency sample's staging directory and "
                                               "sanitized artifact name, NUL-separated").add_argument("unit")
    commands.add_parser("runners", help="reserve runners for the merge queue (.github/ci-runners.json `reserve`)") \
        .add_argument("--apply", action="store_true")
    fresh_cmd = commands.add_parser(
        "contract-fresh", help="exit 0 when a prebuilt or persistent Lean contract snapshot is fresh")
    fresh_cmd.add_argument("--prebuilt", action="store_true", help="count only a prebuilt snapshot, which needs no Lean")
    fresh_cmd.add_argument("--validated", action="store_true",
                           help="count only the snapshot a whole contract pass validated (GATE_LEAN_PROOFS_DIR)")
    lean_hash_cmd = commands.add_parser(
        "lean-sources-hash", help="print the SHA-256 fingerprint of Lean sources and root build config"
    )
    lean_hash_cmd.add_argument("proofs_dir", nargs="?", type=Path, default=ROOT / PROOFS)
    mathlib_hash_cmd = commands.add_parser(
        "mathlib-cache-hash", help="print the SHA-256 stamp for the pinned Mathlib cache"
    )
    mathlib_hash_cmd.add_argument("proofs_dir", nargs="?", type=Path, default=ROOT / PROOFS)
    arguments = parser.parse_args()
    if arguments.command == "contract-fresh":
        proofs_dir = ROOT / PROOFS
        if arguments.validated:
            sys.exit(0 if validated_proofs_snapshot(proofs_dir) is not None else 1)
        fresh = try_load_prebuilt_contract_snapshot(proofs_dir) is not None or (
            not arguments.prebuilt and contract_cache_fresh(proofs_dir))
        sys.exit(0 if fresh else 1)
    if arguments.command == "lean-sources-hash":
        print(lean_sources_hash(arguments.proofs_dir))
        return
    if arguments.command == "mathlib-cache-hash":
        print(mathlib_cache_hash(arguments.proofs_dir))
        return
    if arguments.command == "runners":
        reconcile_runners(arguments.apply)
        return
    if arguments.command == "latency-sample":
        # One NUL-terminated field: the consumer's `read -d ""` reads a
        # single record, and the staging directory is the action's constant.
        latency_sample(arguments.unit)
        return
    if arguments.command == "verdict":
        needs = json.loads(os.environ["NEEDS"])
        problems = verdict(needs, os.environ.get("GATE_FORK") == "true")
        for problem in problems:
            print(f"::error::{problem}")
        raw = needs.get("plan", {}).get("outputs", {}).get("plan")
        if raw and os.environ.get("GITHUB_STEP_SUMMARY"):
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
                summary.write("### Gate units\n\n" + reuse_report(json.loads(raw), os.environ.get("GITHUB_REPOSITORY", "")))
        sys.exit(1 if problems else 0)
    if arguments.command == "record":
        if not os.environ.get("GATE_PLAN"):
            fail("record reads the plan from GATE_PLAN")
        recorded = load_reuse().record(arguments.unit, json.loads(os.environ["GATE_PLAN"]).get("reuse", {}).get(
            arguments.unit))
        if recorded and os.environ.get("GITHUB_OUTPUT"):
            with open(os.environ["GITHUB_OUTPUT"], "a") as output:
                output.write(f"name={recorded[0]}\npath={recorded[1]}\n")
        return
    if arguments.command == "packages":
        print(" ".join(package for group in GROUPS if group.name in arguments.groups for package in group.packages))
        return
    if sys.platform == "darwin" and arguments.command in ("all", "run"):
        from macos_linker import configure
        configure(ROOT)
    selection = resolve_plan(arguments)
    if arguments.command == "plan":
        # GATE_REUSE: `lookup` skips units that passed before, `record` only keys them.
        mode = os.environ.get("GATE_REUSE", "")
        if mode in ("lookup", "record"):
            selection = apply_reuse(selection, workspace(), mode == "lookup", os.environ.get("GITHUB_REPOSITORY"))
        elif mode:
            fail(f"GATE_REUSE must be lookup, record or empty, got {mode!r}")
        emit(selection)
        return
    missing = missing_local_prerequisites(selection) if arguments.command == "all" else {}
    if missing and not arguments.skip_missing:
        fail("missing prerequisites:\n" + "\n".join(
            f"  {job}: {', '.join(tools)}" for job, tools in missing.items()
        ))
    for job in [arguments.job] if arguments.command == "run" else selection["jobs"]:
        if job in missing:
            results.append((job, "skipped: missing " + ", ".join(missing[job]), "", 0))
        else:
            run(selection, job)
    if not report():
        sys.exit(1)


if __name__ == "__main__":
    main()

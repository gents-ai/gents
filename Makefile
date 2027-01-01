SHELL := /bin/sh

CARGO ?= cargo
ifeq ($(shell uname -s),Darwin)
GENTS_BUILD_ENV := python3 scripts/ci/macos_linker.py
endif
GENTS_CARGO := $(GENTS_BUILD_ENV) $(CARGO)
GENTS_TEST_CARGO := $(GENTS_BUILD_ENV) python3 scripts/ci/test_env.py -- $(CARGO)
CARGO_TARGET_DIR ?= target
LAKE ?= lake
NPM ?= npm

DESKTOP_DIR := apps/gents-desktop
DESKTOP_LOCAL_TAURI_CONFIG := src-tauri/tauri.local-sign.conf.json
PROOFS_DIR := crates/gents/proofs
FUZZ_TIME ?= 30s
# Cargo profile for the build and test recipes; agent worktrees use
# PROFILE=fast-dev, which keeps file:line backtraces for workspace crates and
# drops dependency debug info.
PROFILE ?=
export RUST_MIN_STACK ?= 16777216
CARGO_PROFILE_FLAG := $(if $(PROFILE),--profile $(PROFILE),)
SWEEP_DAYS ?= 7

.DEFAULT_GOAL := help

.PHONY: help
help:
	@echo "Build:"
	@echo "  make build                 Build default Rust workspace members"
	@echo "  make build-cli             Build the Gents CLI"
	@echo "  make fast-dev-cli          Build CLI with lean dev debug artifacts"
	@echo "  PROFILE=<profile>          Cargo profile for build/test recipes (agents: fast-dev)"
	@echo "  make sweep [SWEEP_DAYS=7]  Delete target artifacts untouched for SWEEP_DAYS days"
	@echo "  make build-desktop         Build the Tauri Rust shell"
	@echo "  make build-desktop-ui      Build the desktop frontend"
	@echo "  make build-android-apk     Build a debug Android APK for arm64 phones"
	@echo "  make core-packs            Build the Engineer's core packs into $(CORE_PACKS_DIR) for embedding"
	@echo
	@echo "Release (CI calls these; TARGET=<triple> optional, defaults to host):"
	@echo "  make release-cli           Build the release CLI (full features)"
	@echo "  make dist-cli              Build + package $(DIST_DIR)/gents-<triple>.tar.gz(+sha256)"
	@echo "  make dist-docs             Export $(DIST_DIR)/gents-docs-<version>.tar.gz + SHA256SUMS-docs.txt from RELEASE_BIN"
	@echo
	@echo "Measurements:"
	@echo "  make measure-build-graph   Report the normal CLI dependency graph"
	@echo "  make measure-release-cli   Build and report release binary metrics"
	@echo "  make measure-build-attribution  Cold build timing and linked-size attribution"
	@echo
	@echo "Checks:"
	@echo "  make fmt                   Format Rust and desktop UI code"
	@echo "  make fmt-check             Check Rust and desktop UI formatting"
	@echo "  make lint                  Check the product build, then clippy all targets (-D warnings)"
	@echo "  make lint-scripts          Check all tracked shell and Python scripts (shellcheck, procsub guard, ruff)"
	@echo "  make check-variants        Run CI lint-variants checks locally (live-e2e, vera, wasi, desktop-capabilities)"
	@echo "  make proofs                Build Lean proofs"
	@echo "  make lean-packages         Provision Lean proofs/.lake/packages from cache or Mathlib"
	@echo "  make gate [BASE=origin/main]  Run the pull request gate for this change (what CI runs)"
	@echo "  make gate-plan             Show the jobs the gate selects for this change"
	@echo "  make gate-run JOB=<job>    Run one gate job (fmt, lint, lint-variants, contract, test:<group>, ...)"
	@echo "  make lean-regen            Regenerate Lean decoders and family schema (FORCE=1 ignores the stamp)"
	@echo
	@echo "Tests:"
	@echo "  make test                  Run core Rust and CLI tests"
	@echo "  make test-agent            Run the runtime crates' tests (the CI runtime suite)"
	@echo "  make test-agent-conformance  Run runtime conformance tests"
	@echo "  make test-agent-e2e        Run live-inference agent E2E tests"
	@echo "  make test-cli              Run CLI tests"
	@echo
	@echo "Desktop UI:"
	@echo "  make desktop-ui            Run full desktop UI suite"
	@echo "  make desktop-ui-qa-sweep   Run desktop QA sweep (format/build/unit/e2e/screenshots/fuzz)"
	@echo "  make desktop-ui-unit       Run desktop unit tests"
	@echo "  make desktop-ui-e2e        Run desktop Playwright journeys"
	@echo "  make desktop-ui-invariants Run desktop Playwright invariant checks"
	@echo "  make desktop-ui-screenshots  Capture stable desktop screenshot artifacts"
	@echo "  make desktop-ui-fuzz       Run desktop Bombadil smoke (FUZZ_TIME=$(FUZZ_TIME))"
	@echo "  make desktop-ui-fuzz-long  Run longer desktop Bombadil sweep"
	@echo "  make desktop-ui-agent      Start the JSONL browser driver for LLM agents"
	@echo "  make desktop-ui-visual     Run desktop visual baseline checks"
	@echo "  make desktop-ui-live-e2e   Run live browser-to-runtime desktop smoke"
	@echo "  make desktop-ui-live-e2e-real  Run live browser smoke against a configured real provider"
	@echo "  make desktop-native-preflight  Build frontend/Rust shell and print Tauri CLI version"
	@echo "  make desktop-native-stage-sidecar  Build and stage the release CLI for a Tauri bundle"
	@echo "  make desktop-native-dev    Launch the native Tauri dev app for manual QA"
	@echo "  make desktop-native-build  Build the native Tauri app bundle"
	@echo
	@echo "Live:"
	@echo "  make live-cli              Run live CLI end-to-end tests"
	@echo "  make live-onboarding       Run bare gents against real launchd and a PTY (macOS)"
	@echo "  make live-eval             Run live inference eval-driver tests"
	@echo "  make live-agent            Run live inference runtime tests"
	@echo "  make live-delivery         Run live delivery stress tests"
	@echo "  make live-triggers         Run live workspace trigger cycles"
	@echo "  make live-client           Run live native client conversations and goals"
	@echo "  make live-editor           Run a live installed-editor journey"
	@echo "  make live-desktop-smoke    Run live desktop smoke suites"
	@echo
	@echo "Packs (published from gents-ai/packs):"
	@echo "  gents config pack install gents/code_review"
	@echo "  gents config pack wire gents/review_changes --agent AGENT --targets-from gents/code_review"
	@echo
	@echo "Worktrees:"
	@echo "  make worktree BRANCH=<branch> [DIR=<dest>] [BASE=<ref>]"
	@echo "                             Create a worktree with target/ and proofs/.lake"
	@echo "                             cloned from this checkout (APFS clonefile)"

.PHONY: sweep
sweep:
	@command -v cargo-sweep >/dev/null 2>&1 || $(GENTS_CARGO) install cargo-sweep --locked
	$(GENTS_CARGO) sweep --time $(SWEEP_DAYS)

.PHONY: worktree
worktree:
	@test -n "$(BRANCH)" || { echo "usage: make worktree BRANCH=<branch> [DIR=<dest>] [BASE=<ref>]" >&2; exit 2; }
	@WORKTREE_DIR="$(DIR)" WORKTREE_BASE="$(BASE)" scripts/worktree-bootstrap.sh "$(BRANCH)"

.PHONY: build build-cli build-desktop build-desktop-ui build-android-apk
build:
	$(GENTS_CARGO) build $(CARGO_PROFILE_FLAG)

build-cli:
	CARGO_TARGET_DIR="$(CARGO_TARGET_DIR)" $(GENTS_CARGO) build -p gents-cli $(CARGO_PROFILE_FLAG) $(CARGO_TARGET_FLAG)

build-desktop: core-packs
	GENTS_REQUIRE_CORE_PACKS=1 $(GENTS_CARGO) build -p gents-desktop-tauri $(CARGO_PROFILE_FLAG)

build-desktop-ui:
	$(NPM) --prefix $(DESKTOP_DIR) run build

# A debug APK for arm64 Android phones; see the script for what it needs.
build-android-apk:
	GENTS_ANDROID_PROFILE=$(or $(PROFILE),fast-dev) scripts/build-android-apk.sh

# ---- Release / packaging ----
# Produces the Linux release artifacts; the release workflow calls these so CI
# and local builds run the same commands. LTO, codegen-units and build
# parallelism are controlled by the caller's environment
# (CARGO_PROFILE_RELEASE_LTO, CARGO_BUILD_JOBS) — per-arch memory tuning lives
# in .github/workflows/release-linux.yml, not here.
TARGET ?=
DIST_DIR ?= dist
CARGO_TARGET_FLAG := $(if $(TARGET),--target $(TARGET),)
TARGET_TRIPLE := $(if $(TARGET),$(TARGET),$(shell rustc -Vv | awk '/^host:/ { print $$2 }'))
RELEASE_BIN := target/$(if $(TARGET),$(TARGET)/,)release/gents
RELEASE_ARTIFACT := gents-$(TARGET_TRIPLE)
RELEASE_VERSION ?= $(shell awk '/^\[workspace\.package\]$$/ { p = 1; next } /^\[/ { p = 0 } p && $$1 == "version" { gsub(/"/, "", $$3); print $$3; exit }' Cargo.toml)
DOCS_ARTIFACT := gents-docs-$(RELEASE_VERSION)

# ---- Core packs ----
# The Engineer's packs build with the runtime and are embedded in the CLI
# (crates/gents-core-packs). `make core-packs` compiles their plugins to
# wasm32-wasip1 and writes $(CORE_PACKS_DIR)/gents.<name>.pack with
# CORE_PACK_TOOL, a gents CLI (default: the one build-cli makes), from inside
# each pack's parent directory so the rust-toolchain.toml above it (with the
# wasm target) applies. A release build refuses to start without all of them
# (GENTS_REQUIRE_CORE_PACKS=1); CI builds them once and every release job
# embeds that same set. The packs are the ones the starter bundle manifest
# lists, each built from its pinned git source
# (scripts/resolve-starter-pack-source.sh), versioned there.
# crates/gents-core-packs/build.rs reads the same
# GENTS_STARTER_BUNDLE_MANIFEST and applies the same checks.
GENTS_STARTER_BUNDLE_MANIFEST ?= release/starter-bundle.json
CORE_PACKS_DIR ?= target/core-packs
STARTER_BUNDLE_SOURCES_DIR ?= $(CARGO_TARGET_DIR)/starter-bundle-sources
CLI_PROFILE_DIR := $(if $(filter-out dev,$(PROFILE)),$(PROFILE),debug)
CORE_PACK_TOOL ?=
CORE_PACK_TESTS ?=
CORE_PACK_BUILD_JOBS ?= 1
CORE_PACK_TEST_JOBS ?= 1

# Prints one tab-separated "<name> <plugins> <repo> <rev> <path>" line per
# pack of the manifest named by its argument (<plugins> is the declared plugin
# names joined by commas, or "-"), refusing a manifest gents-core-packs would
# refuse.
define STARTER_BUNDLE_PACKS
import json, posixpath, re, sys
path = sys.argv[1]
PROFILES = ("standard", "tool_caller", "opt_in_dynamic")
NAME = r"[a-z][a-z0-9_]*"
def refuse(reason):
    sys.exit(f"{path}: {reason}")
def check_git_pin(owner, source, expected_name=None):
    repo, rev, inside = (source.get(key) if isinstance(source, dict) else None for key in ("repo", "rev", "path"))
    if not isinstance(repo, str) or not repo or re.search(r"\s", repo) or repo.startswith("-"):
        refuse(f"{owner} has git.repo {repo!r}, which is not a repository URL")
    if not isinstance(rev, str) or not re.fullmatch(r"[0-9a-f]{40}", rev):
        refuse(f"{owner} has git.rev {rev!r}, which is not a full lowercase commit SHA")
    if (not isinstance(inside, str) or not inside or re.search(r"\s", inside) or inside.startswith("/")
            or posixpath.normpath(inside) != inside or ".." in inside.split("/")
            or (expected_name is not None and posixpath.basename(inside) != expected_name)):
        suffix = f" to a directory named {expected_name}" if expected_name is not None else ""
        refuse(f"{owner} has git.path {inside!r}, which is not a relative path{suffix}")
    return repo, rev, inside
try:
    with open(path) as manifest:
        doc = json.load(manifest)
        packs = doc["packs"]
except (OSError, ValueError, KeyError, TypeError) as error:
    refuse(f"not a starter bundle manifest: {error!r}")
if "engineer" in doc:
    check_git_pin("engineer", doc["engineer"])
if not isinstance(packs, list) or not packs:
    refuse('"packs" lists no packs')
seen = set()
for pack in packs:
    try:
        coordinate, source = pack["coordinate"], pack["source"]
        (kind, source), = source.items()
    except (KeyError, TypeError, ValueError, AttributeError):
        refuse(f'a pack needs "coordinate" and a "source" that is "git": {json.dumps(pack)}')
    name = re.fullmatch(f"gents/({NAME})", coordinate) if isinstance(coordinate, str) else None
    if not name:
        refuse(f"coordinate {coordinate!r} is not written gents/<name> with a snake_case name")
    name = name.group(1)
    if name in seen:
        refuse(f"{coordinate} is listed twice")
    seen.add(name)
    if pack.get("profile") not in PROFILES:
        refuse(f"{coordinate} has profile {pack.get('profile')!r}, not one of {', '.join(PROFILES)}")
    for field in ("purpose", "without"):
        if not isinstance(pack.get(field), str) or not pack[field]:
            refuse(f'{coordinate} needs a non-empty string "{field}"')
    plugins = pack.get("plugins")
    if not isinstance(plugins, list) or not all(isinstance(plugin, str) and re.fullmatch(NAME, plugin) for plugin in plugins):
        refuse(f'{coordinate} needs "plugins", an array of snake_case plugin names: {json.dumps(plugins)}')
    plugins = ",".join(plugins) or "-"
    if kind != "git":
        refuse(f'{coordinate} has a "source" that is not "git": {json.dumps(pack["source"])}')
    repo, rev, inside = check_git_pin(coordinate, source, name)
    print(name, plugins, repo, rev, inside, sep="\t")
endef
export STARTER_BUNDLE_PACKS

# Prints what the pack manifest named by its argument declares: its plugin
# names joined by commas (or "-"), then the names of its dependencies.
define STARTER_PACK_DECLARES
import json, sys
with open(sys.argv[1]) as manifest:
    pack = json.load(manifest)
print(",".join(plugin["name"] for plugin in pack.get("plugins") or []) or "-")
print(*(dependency.split("/")[-1] for dependency in pack.get("dependencies") or []))
endef
export STARTER_PACK_DECLARES

# Shell: sets `listed` to the starter bundle's packs as STARTER_BUNDLE_PACKS
# prints them.
define LIST_STARTER_BUNDLE
listed="$$(python3 -c "$$STARTER_BUNDLE_PACKS" "$(GENTS_STARTER_BUNDLE_MANIFEST)")"
endef

# Shell: sets `packs` to one tab-separated "<name> <directory>" line per pack
# of `listed` that `wanted` names (every pack when it is empty) and per
# dependency such a pack declares, each git source resolved to its checkout.
# Refuses a pack whose own manifest declares other plugins than the starter
# bundle manifest lists for it.
define RESOLVE_STARTER_BUNDLE
packs=""; resolved=" "; \
	while :; do \
		needed=""; \
		while IFS=$$'\t' read -r pack plugins repo rev path; do \
			case "$$resolved" in *" $$pack "*) continue ;; esac; \
			case " $$wanted " in "  "|*" $$pack "*) ;; *) continue ;; esac; \
			source="$$(scripts/resolve-starter-pack-source.sh "$(STARTER_BUNDLE_SOURCES_DIR)" "$$repo" "$$rev" "$$path")"; \
			{ read -r declared; read -r dependencies; } < <(python3 -c "$$STARTER_PACK_DECLARES" "$$source/manifest.json"); \
			[ "$$declared" = "$$plugins" ] || { echo "$(GENTS_STARTER_BUNDLE_MANIFEST) lists the plugins $$plugins for $$pack, but $$source/manifest.json declares $$declared; make the \"plugins\" of gents/$$pack in $(GENTS_STARTER_BUNDLE_MANIFEST) match" >&2; exit 1; }; \
			packs+="$$pack"$$'\t'"$$source"$$'\n'; resolved+="$$pack "; needed+=" $$dependencies"; \
		done <<< "$$listed"; \
		[ -n "$$wanted" ] && [ -n "$${needed// /}" ] || break; \
		wanted+="$$needed"; \
	done; packs="$${packs%$$'\n'}"
endef

# Runs `core-packs` build+verify or `core-packs-test` across resolved starter
# packs with bounded worker concurrency while keeping total Cargo jobs within
# CARGO_BUILD_JOBS, serializing test suites whose dependency closures overlap,
# and flushing each pack's output atomically.
define RUN_CORE_PACKS
import concurrent.futures, json, os, subprocess, sys

mode, jobs_raw, tool, extra = sys.argv[1:5]
jobs = max(1, int(jobs_raw))
all_entries = [tuple(line.split("\t", 1)) for line in sys.stdin.read().splitlines() if line.strip()]
entries = list(all_entries)
if mode == "test":
    wanted = set(extra.split())
    if wanted:
        entries = [(pack, source) for pack, source in entries if pack in wanted]
workers = min(jobs, max(1, len(entries)))
env = os.environ.copy()
cargo_jobs = env.get("CARGO_BUILD_JOBS", "")
if cargo_jobs.isdigit() and int(cargo_jobs) > 0:
    budget = int(cargo_jobs)
    workers = min(workers, budget)
    if workers > 1:
        env["CARGO_BUILD_JOBS"] = str(budget // workers)

direct_deps = {}
if mode == "test":
    for pack, source in all_entries:
        manifest_path = os.path.join(source, "manifest.json")
        deps = []
        if os.path.isfile(manifest_path):
            with open(manifest_path) as fh:
                deps = [dep.split("/")[-1] for dep in (json.load(fh).get("dependencies") or [])]
        direct_deps[pack] = deps

def resource_closure(pack):
    seen = {pack}
    stack = list(direct_deps.get(pack, ()))
    while stack:
        dep = stack.pop()
        if dep not in seen:
            seen.add(dep)
            stack.extend(direct_deps.get(dep, ()))
    return frozenset(seen)

resources = {pack: resource_closure(pack) if mode == "test" else frozenset((pack,)) for pack, _ in entries}

def run_one(entry):
    pack, source = entry
    capture = workers > 1
    out_kwargs = {"stdout": subprocess.PIPE, "stderr": subprocess.STDOUT, "text": True} if capture else {}
    if mode == "build":
        archive = os.path.join(extra, f"gents.{pack}.pack")
        build = subprocess.run(
            [tool, "config", "pack", "build", pack, "--out", archive],
            cwd=os.path.dirname(source), stdin=subprocess.DEVNULL, env=env, **out_kwargs)
        output = build.stdout or ""
        if build.returncode != 0:
            return pack, build.returncode, output
        verify = subprocess.run(
            [tool, "config", "pack", "verify", archive],
            stdin=subprocess.DEVNULL, env=env, **out_kwargs)
        output += verify.stdout or ""
        return pack, verify.returncode, output
    repo_root = subprocess.check_output(
        ["git", "-C", source, "rev-parse", "--show-toplevel"], text=True).strip()
    test_env = env.copy()
    test_env["GENTS"] = tool
    result = subprocess.run(
        [os.path.join(repo_root, "scripts", "test-pack.sh"), source],
        cwd=repo_root, stdin=subprocess.DEVNULL, env=test_env, **out_kwargs)
    return pack, result.returncode, result.stdout or ""

failed = []
if workers <= 1:
    for entry in entries:
        pack, rc, _ = run_one(entry)
        if rc != 0:
            failed.append(pack)
            if mode == "build":
                sys.exit(rc)
else:
    pending = list(entries)
    active_resources = set()
    running = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        while pending or running:
            submitted = False
            for idx, entry in enumerate(pending):
                if len(running) >= workers:
                    break
                pack_resources = resources[entry[0]]
                if pack_resources.isdisjoint(active_resources):
                    pending.pop(idx)
                    active_resources.update(pack_resources)
                    running[pool.submit(run_one, entry)] = (entry, pack_resources)
                    submitted = True
                    break
            if submitted:
                continue
            done, _ = concurrent.futures.wait(
                running, return_when=concurrent.futures.FIRST_COMPLETED)
            for future in done:
                _, pack_resources = running.pop(future)
                active_resources.difference_update(pack_resources)
                pack, rc, output = future.result()
                if output:
                    sys.stdout.write(output)
                    sys.stdout.flush()
                if rc != 0:
                    failed.append(pack)
if failed:
    ordered = [pack for pack, _ in entries if pack in failed]
    sys.stderr.write(f"failed: {' '.join(ordered)}\n")
    sys.exit(1)
endef
export RUN_CORE_PACKS

.PHONY: core-packs core-packs-test
core-packs core-packs-test: SHELL := /bin/bash

core-packs:
	@set -euo pipefail; \
	$(LIST_STARTER_BUNDLE); wanted=""; \
	$(RESOLVE_STARTER_BUNDLE); \
	tool="$(CORE_PACK_TOOL)"; \
	if [ -z "$$tool" ]; then $(MAKE) build-cli; tool="$(CARGO_TARGET_DIR)/$(CLI_PROFILE_DIR)/gents"; fi; \
	tool="$$(cd "$$(dirname "$$tool")" && pwd)/$$(basename "$$tool")"; \
	mkdir -p "$(CORE_PACKS_DIR)"; out="$$(cd "$(CORE_PACKS_DIR)" && pwd)"; \
	python3 -c "$$RUN_CORE_PACKS" build "$(CORE_PACK_BUILD_JOBS)" "$$tool" "$$out" <<< "$$packs"; \
	archives=(); \
	while IFS=$$'\t' read -r pack _; do \
		archives+=("gents.$$pack.pack"); \
	done <<< "$$packs"; \
	bash scripts/starter-bundle-stamp.sh "$(GENTS_STARTER_BUNDLE_MANIFEST)" > "$$out/SOURCE"; \
	cd "$$out"; if command -v sha256sum >/dev/null; then sha256sum "$${archives[@]}"; else shasum -a 256 "$${archives[@]}"; fi > SHA256SUMS-core-packs.txt
	@ls -l "$(CORE_PACKS_DIR)"

# Each starter pack's own suite (from its repository's scripts/test-pack.sh)
# against CORE_PACK_TOOL: every pack of the starter bundle, or those of them
# CORE_PACK_TESTS names; only the sources of the packs under test and of their
# dependencies are resolved.
core-packs-test:
	@test -n "$(CORE_PACK_TOOL)" || { echo "usage: make core-packs-test CORE_PACK_TOOL=<gents binary> [CORE_PACK_TESTS=<packs>]" >&2; exit 2; }
	@set -euo pipefail; \
	$(LIST_STARTER_BUNDLE); \
	wanted="$(strip $(CORE_PACK_TESTS))"; \
	for pack in $$wanted; do \
		grep -q "^$$pack"$$'\t' <<< "$$listed" || { echo "$$pack is not a pack of $(GENTS_STARTER_BUNDLE_MANIFEST)" >&2; exit 2; }; \
	done; \
	$(RESOLVE_STARTER_BUNDLE); \
	python3 -c "$$RUN_CORE_PACKS" test "$(CORE_PACK_TEST_JOBS)" "$(abspath $(CORE_PACK_TOOL))" "$(strip $(CORE_PACK_TESTS))" <<< "$$packs"

.PHONY: release-cli fast-dev-cli dist-cli dist-docs measure-build-graph measure-release-cli measure-build-attribution
release-cli:
	GENTS_REQUIRE_CORE_PACKS="$${GENTS_REQUIRE_CORE_PACKS:-1}" CARGO_TARGET_DIR="$(CARGO_TARGET_DIR)" $(GENTS_CARGO) build -p gents-cli --release --locked --features vera $(CARGO_TARGET_FLAG)

fast-dev-cli:
	$(GENTS_CARGO) build -p gents-cli --profile fast-dev --locked $(CARGO_TARGET_FLAG)

measure-build-graph:
	MEASURE_MODE=graph scripts/measure-gents-binary.sh

measure-release-cli:
	scripts/measure-gents-binary.sh

measure-build-attribution:
	scripts/measure-gents-build-attribution.sh

dist-cli: release-cli
	@rm -rf "$(DIST_DIR)/$(RELEASE_ARTIFACT)"
	@mkdir -p "$(DIST_DIR)/$(RELEASE_ARTIFACT)"
	cp "$(RELEASE_BIN)" "$(DIST_DIR)/$(RELEASE_ARTIFACT)/gents"
	chmod 0755 "$(DIST_DIR)/$(RELEASE_ARTIFACT)/gents"
	cp LICENSE "$(DIST_DIR)/$(RELEASE_ARTIFACT)/LICENSE"
	chmod 0644 "$(DIST_DIR)/$(RELEASE_ARTIFACT)/LICENSE"
	tar -C "$(DIST_DIR)" -czf "$(DIST_DIR)/$(RELEASE_ARTIFACT).tar.gz" "$(RELEASE_ARTIFACT)"
	cd "$(DIST_DIR)" && sha256sum "$(RELEASE_ARTIFACT).tar.gz" > "$(RELEASE_ARTIFACT).tar.gz.sha256"
	@rm -rf "$(DIST_DIR)/$(RELEASE_ARTIFACT)"
	@ls -lh "$(DIST_DIR)/$(RELEASE_ARTIFACT).tar.gz"*

# Exports from an already built binary (release-docs.yml passes the published
# Linux CLI as RELEASE_BIN). The binary refuses a --tag that does not name its
# own version, so a binary from another release cannot produce a mislabeled
# archive, and it archives the bundle itself so the bytes match on every host.
dist-docs:
	@rm -rf "$(DIST_DIR)/$(DOCS_ARTIFACT)" "$(DIST_DIR)/$(DOCS_ARTIFACT).tar.gz"
	@mkdir -p "$(DIST_DIR)"
	"$(RELEASE_BIN)" __docs-bundle --tag "v$(RELEASE_VERSION)" --out "$(DIST_DIR)/$(DOCS_ARTIFACT)" --archive "$(DIST_DIR)/$(DOCS_ARTIFACT).tar.gz"
	cd "$(DIST_DIR)" && sha256sum "$(DOCS_ARTIFACT).tar.gz" > SHA256SUMS-docs.txt
	@rm -rf "$(DIST_DIR)/$(DOCS_ARTIFACT)"
	@ls -lh "$(DIST_DIR)/$(DOCS_ARTIFACT).tar.gz" "$(DIST_DIR)/SHA256SUMS-docs.txt"

.PHONY: fmt fmt-check lint lint-scripts check-variants proofs lean-packages lean-regen
fmt:
	$(GENTS_CARGO) fmt --all
	$(NPM) --prefix $(DESKTOP_DIR) run format

fmt-check:
	$(GENTS_CARGO) fmt --all --check
	$(NPM) --prefix $(DESKTOP_DIR) run format:check

lint:
	$(GENTS_CARGO) check --workspace $(CARGO_PROFILE_FLAG)
	$(GENTS_CARGO) clippy --workspace --all-targets $(CARGO_PROFILE_FLAG) -- -D warnings

lint-scripts:
	python3 .github/scripts/check-repo-scripts.py --require-shellcheck

check-variants:
	$(GENTS_CARGO) clippy -p gents -p gents-cli --tests --features gents/live-e2e,gents-cli/live-e2e $(CARGO_PROFILE_FLAG) -- -D warnings
	$(GENTS_CARGO) check -p gents-cli --tests --features vera $(CARGO_PROFILE_FLAG)
	$(GENTS_CARGO) build -p gents-loop --target wasm32-wasip1 $(CARGO_PROFILE_FLAG)
	./scripts/check-desktop-capabilities.sh

proofs:
	cd $(PROOFS_DIR) && $(LAKE) build

lean-packages:
	@LAKE="$(LAKE)" scripts/provision-lean-packages.sh

# ---- Pull request gate ----
# scripts/ci/gate.py owns the selection (changed crates and their reverse
# dependents from cargo metadata) and every command; .github/workflows/ci.yml
# runs these same recipes, passing its plan in GATE_PLAN.
BASE ?= origin/main
GATE := python3 scripts/ci/gate.py

.PHONY: gate gate-plan gate-run gate-selftest
gate:
	$(GATE) all --base $(BASE)

gate-plan:
	@$(GATE) plan --base $(BASE)

gate-run:
	@test -n "$(JOB)" || { echo "usage: make gate-run JOB=<job> [BASE=<ref>]" >&2; exit 2; }
	$(GATE) run "$(JOB)" --base $(BASE)

gate-selftest:
	python3 scripts/ci/test_qualify_vera_cluster.py
	python3 scripts/ci/test_gate.py
	python3 scripts/ci/test_test_env.py
	python3 scripts/ci/test_runner_preflight.py
	python3 scripts/ci/test_archive_s3.py
	bash scripts/tests/macos-linker-cache.test.sh
	bash scripts/tests/provision-lean-packages.test.sh
	python3 scripts/test-check-ios-provisioning.py

.PHONY: tla-traces
tla-traces:
	python3 crates/gents/proofs/tla/scripts/tla_check.py traces

lean-regen:
	$(GENTS_CARGO) run -q -p gents-lean-vocab $(CARGO_PROFILE_FLAG) --example decoders_from_snapshot -- --regenerate $(if $(FORCE),--force,)

.PHONY: test test-agent test-agent-conformance test-agent-e2e test-cli test-eval-drivers test-evals live-configurator-eval
test: test-agent test-cli test-eval-drivers

RUNTIME_TEST_PACKAGES = $(shell $(GATE) packages store session runtime) gents-loop

test-agent:
	$(GENTS_TEST_CARGO) test --no-fail-fast $(addprefix -p ,$(RUNTIME_TEST_PACKAGES)) $(CARGO_PROFILE_FLAG)

test-agent-conformance:
	$(GENTS_TEST_CARGO) test -p gents --test integration conformance:: $(CARGO_PROFILE_FLAG)

test-eval-drivers:
	$(GENTS_TEST_CARGO) test -p gents-eval $(CARGO_PROFILE_FLAG)

test-evals:
	$(GENTS_TEST_CARGO) test -p gents-eval --test integration eval_runner_canary:: $(CARGO_PROFILE_FLAG)

live-configurator-eval:
	GENTS_EVAL_TARGET=$${GENTS_EVAL_TARGET:-workstation-1} scripts/evals/run-ladder.sh $${GENTS_EVAL_SUITE:-all} $${GENTS_EVAL_TRIALS:-3} $${GENTS_EVAL_CONCURRENCY:-4}

test-agent-e2e: live-agent

test-cli:
	$(GENTS_TEST_CARGO) test -p gents-cli $(CARGO_PROFILE_FLAG) -- --nocapture

.PHONY: desktop-ui desktop-ui-qa-sweep desktop-ui-unit desktop-ui-e2e desktop-ui-invariants desktop-ui-screenshots desktop-ui-fuzz desktop-ui-fuzz-long desktop-ui-agent desktop-ui-visual desktop-ui-live-e2e desktop-ui-live-e2e-real desktop-native-preflight desktop-native-dev desktop-native-build
desktop-ui:
	$(NPM) --prefix $(DESKTOP_DIR) run test:ui

desktop-ui-qa-sweep:
	$(NPM) --prefix $(DESKTOP_DIR) run test:ui:qa-sweep

desktop-ui-unit:
	$(NPM) --prefix $(DESKTOP_DIR) run test:ui:unit

desktop-ui-e2e:
	$(NPM) --prefix $(DESKTOP_DIR) run test:ui:e2e

desktop-ui-invariants:
	$(NPM) --prefix $(DESKTOP_DIR) run test:ui:invariants

desktop-ui-screenshots:
	$(NPM) --prefix $(DESKTOP_DIR) run test:ui:screenshots

desktop-ui-fuzz:
	$(NPM) --prefix $(DESKTOP_DIR) run test:ui:fuzz -- --time-limit $(FUZZ_TIME)

desktop-ui-fuzz-long:
	$(NPM) --prefix $(DESKTOP_DIR) run test:ui:fuzz:long

desktop-ui-agent:
	$(NPM) --prefix $(DESKTOP_DIR) run test:ui:agent

desktop-ui-visual:
	$(NPM) --prefix $(DESKTOP_DIR) run test:ui:visual

desktop-ui-live-e2e:
	$(NPM) --prefix $(DESKTOP_DIR) run test:ui:live:e2e

desktop-ui-live-e2e-real:
	$(NPM) --prefix $(DESKTOP_DIR) run test:ui:live:e2e:real

DESKTOP_CLI_PROFILE ?= release
DESKTOP_CLI_BUILD_DIR = $(CARGO_TARGET_DIR)/$(if $(TARGET),$(TARGET)/,)$(DESKTOP_CLI_PROFILE)
DESKTOP_CLI_BINARY = $(DESKTOP_CLI_BUILD_DIR)/gents

.PHONY: desktop-native-stage-sidecar
desktop-native-stage-sidecar: release-cli
	scripts/stage-tauri-sidecar.sh --source "$(DESKTOP_CLI_BINARY)" --target "$(TARGET_TRIPLE)"

desktop-native-preflight: build-cli
	$(GENTS_BUILD_ENV) $(NPM) --prefix $(DESKTOP_DIR) run test:ui:native:preflight

desktop-native-dev: core-packs
	GENTS_REQUIRE_CORE_PACKS=1 CARGO_TARGET_DIR="$(CARGO_TARGET_DIR)" $(GENTS_CARGO) build -p gents-cli $(CARGO_PROFILE_FLAG) $(CARGO_TARGET_FLAG)
	GENTS_REQUIRE_CORE_PACKS=1 $(GENTS_BUILD_ENV) $(NPM) --prefix $(DESKTOP_DIR) run tauri -- dev

desktop-native-build: desktop-native-stage-sidecar
	$(GENTS_BUILD_ENV) $(NPM) --prefix $(DESKTOP_DIR) run tauri -- build --config src-tauri/tauri.bundle.conf.json --config $(DESKTOP_LOCAL_TAURI_CONFIG)

.PHONY: live-eval live-cli live-onboarding live-agent live-triggers live-client live-editor live-desktop-smoke
live-cli: core-packs
	@if [ -z "$$GENTS_LIVE_DESKTOP_BIN" ]; then $(GENTS_CARGO) build -p gents-desktop --bin gents-desktop $(CARGO_PROFILE_FLAG); elif [ ! -x "$$GENTS_LIVE_DESKTOP_BIN" ]; then echo "GENTS_LIVE_DESKTOP_BIN must name an executable desktop binary" >&2; exit 2; fi
	GENTS_LIVE_TARGET=$${GENTS_LIVE_TARGET:-workstation-1} $(GENTS_CARGO) test -p gents-cli --features live-e2e --test integration $(if $(strip $(LIVE_FILTER)),$(LIVE_FILTER),cli_live_suite::) $(CARGO_PROFILE_FLAG) -- --ignored --skip cli_onboarding_live:: --nocapture --test-threads=1

LIVE_FILTER ?=

live-onboarding: core-packs
	GENTS_LIVE_TARGET=$${GENTS_LIVE_TARGET:-workstation-1} $(GENTS_CARGO) test -p gents-cli --features live-e2e,native-e2e --test integration $(if $(strip $(LIVE_FILTER)),$(LIVE_FILTER),cli_live_suite::cli_onboarding_live::) $(CARGO_PROFILE_FLAG) -- --ignored --nocapture --test-threads=1

live-agent:
	GENTS_LIVE_TARGET=$${GENTS_LIVE_TARGET:-workstation-1} $(GENTS_CARGO) test -p gents --features live-e2e --test integration $(if $(strip $(LIVE_FILTER)),$(LIVE_FILTER),e2e_live::) $(CARGO_PROFILE_FLAG) -- --nocapture --test-threads=1

live-triggers:
	$(GENTS_CARGO) build -p gents-fs-runner $(CARGO_PROFILE_FLAG)
	GENTS_LIVE_TARGET=$${GENTS_LIVE_TARGET:-workstation-1} $(GENTS_CARGO) test -p gents --features live-e2e --test e2e_triggers $(if $(strip $(LIVE_FILTER)),$(LIVE_FILTER),workspace_change_unit_cycle::change_unit_pack_) $(CARGO_PROFILE_FLAG) -- --nocapture --test-threads=1

live-client:
	$(GENTS_CARGO) build -p gents-cli $(CARGO_PROFILE_FLAG)
	GENTS_LIVE_TARGET=$${GENTS_LIVE_TARGET:-workstation-1} $(GENTS_CARGO) test -p gents-client-host --features runtime-e2e --test integration runtime::native_client_submits_signed_input_and_observes_live_and_durable_output $(CARGO_PROFILE_FLAG) -- --exact --ignored --nocapture --test-threads=1
	$(GENTS_CARGO) test -p gents-client-host --features runtime-e2e --test integration runtime::enrolled_client_resumes_a_durable_goal_and_observes_completion $(CARGO_PROFILE_FLAG) -- --exact --nocapture --test-threads=1
	GENTS_LIVE_TARGET=$${GENTS_LIVE_TARGET:-workstation-1} $(GENTS_CARGO) test -p gents-client-host --features runtime-e2e --test integration runtime::managed_runtime_replacement_preserves_running_input_enrollment_and_transcript $(CARGO_PROFILE_FLAG) -- --exact --ignored --nocapture --test-threads=1

live-editor:
	@test -d "$$GENTS_VSCODE_ROOT" || { echo "Set GENTS_VSCODE_ROOT to the installed-editor extension checkout" >&2; exit 2; }
	@test -f "$$GENTS_VSCODE_VSIX" || { echo "Set GENTS_VSCODE_VSIX to the built editor extension package" >&2; exit 2; }
	@unzip -Z -1 "$$GENTS_VSCODE_VSIX" '*gents-media-host*' >/dev/null 2>&1 || { echo "The editor VSIX must bundle gents-media-host; rebuild the extension package with its native helpers" >&2; exit 2; }
	GENTS_LIVE_TARGET=$${GENTS_LIVE_TARGET:-workstation-1} $(GENTS_CARGO) test -p gents-client-host --features editor-e2e --test integration $(if $(strip $(LIVE_FILTER)),$(LIVE_FILTER),runtime::editor_preserves_live_session_and_draft_across_window_reload) $(CARGO_PROFILE_FLAG) -- --exact --nocapture --test-threads=1

live-desktop-smoke:
	$(NPM) --prefix $(DESKTOP_DIR) run test:live:chat
	$(NPM) --prefix $(DESKTOP_DIR) run test:live:config
	$(NPM) --prefix $(DESKTOP_DIR) run test:live:operations
	$(NPM) --prefix $(DESKTOP_DIR) run test:live:interrupt

.PHONY: live-eval
live-eval:
	GENTS_LIVE_TARGET=$${GENTS_LIVE_TARGET:-workstation-1} $(GENTS_CARGO) test -p gents-eval --features live-e2e --test integration $(if $(strip $(LIVE_FILTER)),$(LIVE_FILTER),eval_runner_canary::) $(CARGO_PROFILE_FLAG) -- --nocapture --test-threads=1

.PHONY: live-delivery
live-delivery:
	GENTS_LIVE_TARGET=$${GENTS_LIVE_TARGET:-workstation-1} GENTS_DELIVERY_SOURCE_SHA=$${GENTS_DELIVERY_SOURCE_SHA:-$$(git rev-parse HEAD)} $(GENTS_CARGO) test -p gents --features live-e2e --test integration $(if $(strip $(LIVE_FILTER)),$(LIVE_FILTER),trigger_delivery_live::) $(CARGO_PROFILE_FLAG) -- --ignored --skip process::delivery_crash_child --nocapture --test-threads=1

#!/usr/bin/env python3
"""Selection and guard checks for gate.py against the real workspace graph; no builds."""

import contextlib
import hashlib
import importlib.util
import io
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import gate  # noqa: E402

MEMBERS = gate.workspace()
CI = (gate.ROOT / ".github/workflows/ci.yml").read_text()
SCRIPT = re.compile(r"(?<![\w/.-])(?:\./)?((?:\.github/scripts|scripts)/[\w./-]+\.(?:sh|py|mjs|json))")


def workflow_jobs(text):
    """Job id -> its text, for the top-level jobs of a workflow file."""
    body = text.split("\njobs:\n", 1)[1]
    parts = re.split(r"^  ([a-z][\w-]*):[ \t]*$", body, flags=re.M)
    return dict(zip(parts[1::2], parts[2::2]))


def select(*files, **options):
    return gate.plan(list(files), MEMBERS, **options)


def groups(selection):
    return {entry["job"][len("test:"):]: entry["packages"].split() for entry in selection["matrix"]}


class LocalPrerequisitePreflight(unittest.TestCase):
    def fake_tools(self, directory, **overrides):
        tools = {
            "node": "echo v22.0.0",
            "python3": "echo 'Python 3.9.6'",
            "lake": "test -f lean-toolchain && echo 'Lake version 5'",
            "cargo": '[ "$1" = fmt ]',
            "rustup": "echo x86_64-unknown-linux-gnu",
        }
        tools.update(overrides)
        for name, command in tools.items():
            if command is None:
                continue
            path = Path(directory) / name
            path.write_text(f"#!/bin/sh\n{command}\n")
            path.chmod(0o755)

    def test_reports_only_missing_tools_for_selected_jobs(self):
        selection = {
            "jobs": ["fmt", "lint", "lint-variants", "contract", "ts-unit"],
            "contract": {"ts_lean": True},
            "lint_variants": [{"variant": "wasi"}],
        }
        with tempfile.TemporaryDirectory() as directory:
            self.fake_tools(directory)
            with mock.patch.dict(os.environ, {"PATH": directory, "LAKE": "lake"}):
                self.assertEqual(gate.missing_local_prerequisites(selection), {
                    "lint": ["cargo hakari (cargo install cargo-hakari)", "cargo clippy"],
                    "lint-variants": ["cargo", "wasm32-wasip1 (rustup target add wasm32-wasip1)"],
                    "contract": ["Python 3.10+", "npm"],
                    "ts-unit": ["npm"],
                })

    def test_macos_only_requires_nextest_and_tests_skip_python_check(self):
        selection = {"jobs": ["test:macos-only", "test:foundation"]}
        with tempfile.TemporaryDirectory() as directory:
            self.fake_tools(directory)
            with mock.patch.dict(os.environ, {"PATH": directory}):
                self.assertEqual(gate.missing_local_prerequisites(selection), {
                    "test:macos-only": [gate.NEXTEST_PREREQUISITE],
                })

    def test_lean_probe_checks_lake_executable_called_by_loader(self):
        selection = {
            "jobs": ["contract", "build:portable", "test:foundation"],
            "contract": {},
        }
        with tempfile.TemporaryDirectory() as directory, tempfile.TemporaryDirectory() as alt:
            custom_lake = Path(alt) / "custom-lake"
            custom_lake.write_text("#!/bin/sh\ntest -f lean-toolchain && echo 'Lake version 5'\n")
            custom_lake.chmod(0o755)
            self.fake_tools(directory, lake=None, python3="echo 'Python 3.12.0'", cargo='[ "$1" = nextest ]')
            with mock.patch.dict(os.environ, {"PATH": directory, "LAKE": str(custom_lake)}):
                self.assertEqual(gate.missing_local_prerequisites(selection), {
                    "contract": [gate.LEAN_PREREQUISITE],
                    "build:portable": [gate.LEAN_PREREQUISITE],
                    "test:foundation": [gate.LEAN_PREREQUISITE],
                })
        with tempfile.TemporaryDirectory() as directory:
            self.fake_tools(directory, python3="echo 'Python 3.12.0'", cargo='[ "$1" = nextest ]')
            missing_lake = str(Path(directory) / "no-such-lake")
            with mock.patch.dict(os.environ, {"PATH": directory, "LAKE": missing_lake}):
                self.assertEqual(gate.missing_local_prerequisites(selection), {
                    "contract": [f"LAKE ({missing_lake})"],
                })

    def test_skip_missing_skips_portable_shards_when_build_is_skipped(self):
        for shard_job in ("shard:portable", "shard:portable:1"):
            selection = {"jobs": ["build:portable", shard_job]}
            with self.subTest(shard_job=shard_job), tempfile.TemporaryDirectory() as directory:
                self.fake_tools(directory, lake=None, cargo='[ "$1" = nextest ]')
                with contextlib.ExitStack() as stack:
                    for patch in (
                        mock.patch.dict(os.environ, {"PATH": directory}),
                        mock.patch.object(sys, "platform", "linux"),
                        mock.patch.object(sys, "argv", ["gate.py", "all", "--skip-missing"]),
                        mock.patch.object(gate, "resolve_plan", return_value=selection),
                        mock.patch.object(gate, "results", []),
                        mock.patch.object(gate, "report", return_value=True),
                    ):
                        stack.enter_context(patch)
                    run = stack.enter_context(mock.patch.object(gate, "run"))
                    gate.main()
                    run.assert_not_called()
                    expected_verdict = f"skipped: missing {gate.LEAN_PREREQUISITE}"
                    self.assertEqual(gate.results, [
                        ("build:portable", expected_verdict, "", 0),
                        (shard_job, expected_verdict, "", 0),
                    ])

    def test_all_stops_before_dispatch_or_skips_only_jobs_missing_tools(self):
        selection = {"jobs": ["fmt", "ts-unit"]}
        for flags in ([], ["--skip-missing"]):
            with self.subTest(flags=flags), tempfile.TemporaryDirectory() as directory:
                self.fake_tools(directory)
                with contextlib.ExitStack() as stack:
                    for patch in (
                        mock.patch.dict(os.environ, {"PATH": directory}),
                        mock.patch.object(sys, "platform", "linux"),
                        mock.patch.object(sys, "argv", ["gate.py", "all", *flags]),
                        mock.patch.object(gate, "resolve_plan", return_value=selection),
                        mock.patch.object(gate, "results", []),
                        mock.patch.object(gate, "report", return_value=True),
                    ):
                        stack.enter_context(patch)
                    run = stack.enter_context(mock.patch.object(gate, "run"))
                    error = stack.enter_context(contextlib.redirect_stderr(io.StringIO()))
                    if flags:
                        gate.main()
                        run.assert_called_once_with(selection, "fmt")
                        self.assertEqual(gate.results, [("ts-unit", "skipped: missing npm", "", 0)])
                    else:
                        with self.assertRaises(SystemExit) as caught:
                            gate.main()
                        self.assertEqual(caught.exception.code, 2)
                        self.assertIn("ts-unit: npm", error.getvalue())
                        run.assert_not_called()

    def test_lint_subjobs_declare_their_own_prerequisites(self):
        self.assertEqual(set(gate.local_prerequisites({}, "lint:check")), {gate.HAKARI_PREREQUISITE})
        self.assertEqual(set(gate.local_prerequisites({}, "lint:clippy")), {gate.CLIPPY_PREREQUISITE})
        self.assertEqual(set(gate.local_prerequisites(select("clippy.toml"), "lint")), {gate.CLIPPY_PREREQUISITE})
        self.assertEqual(
            set(gate.local_prerequisites(select("crates/gents-loop/src/lib.rs"), "lint")),
            {gate.HAKARI_PREREQUISITE, gate.CLIPPY_PREREQUISITE},
        )


class ScheduledRun(unittest.TestCase):
    def scheduled(self, **environment):
        names = ("GATE_EVENT", "GATE_PLAN", "GATE_PORTABLE_SHARDS")
        saved = {name: os.environ.pop(name, None) for name in names}
        os.environ.update(GATE_EVENT="schedule", **environment)
        try:
            arguments = type("Arguments", (), {"everything": True, "files": None, "base": "HEAD"})()
            return gate.resolve_plan(arguments)
        finally:
            for name in names:
                os.environ.pop(name, None)
            os.environ.update({name: value for name, value in saved.items() if value is not None})

    def test_the_scheduled_run_runs_the_moved_groups_on_macos(self):
        mirrored = {f"test:{group.name}@macos" for group in gate.GROUPS if group.macos}
        self.assertEqual(mirrored, {"test:runtime@macos", "test:cli@macos", "test:desktop@macos"})
        selection = self.scheduled()
        self.assertEqual(set(selection["jobs"]), mirrored)
        for entry in selection["matrix"]:
            group = next(group for group in gate.GROUPS if group.name == entry["group"])
            self.assertEqual(entry["role"], group.macos)
            self.assertEqual(entry["runs_on"], gate.runner(group.macos))
            self.assertEqual(entry["packages"].split(), group.packages)
        self.assertEqual(selection["archives"], [])
        # Pull requests and pushes never run the macOS copies.
        self.assertFalse(any("@" in job for job in select(everything=True)["jobs"]))


class Selection(unittest.TestCase):
    def test_every_member_has_one_group(self):
        gate.check_groups(MEMBERS)

    def test_a_client_change_leaves_the_core_alone(self):
        selection = select("crates/gents-cli/src/lib.rs")
        selected = groups(selection)
        self.assertEqual(selected["cli"], ["gents-cli"])
        self.assertEqual(set(selected), {"cli", gate.MACOS_ONLY})
        self.assertEqual(selected[gate.MACOS_ONLY], [])
        native = next(entry for entry in selection["matrix"] if entry["job"] == f"test:{gate.MACOS_ONLY}")
        self.assertEqual(native["macos_tests"], [])
        self.assertTrue(native["journey"])
        self.assertFalse(native["go"])
        self.assertNotIn("gents", selection["built"])
        self.assertTrue(selection["contract"]["ratchets"])
        self.assertFalse(any(job.startswith("ts-") for job in selection["jobs"]))

        ops = select("crates/gents-client-ops/src/lib.rs")
        ops_selected = groups(ops)
        self.assertEqual(set(ops_selected), {"cli", "desktop", "native", gate.MACOS_ONLY})
        self.assertEqual(ops_selected["cli"], ["gents-cli", "gents-client-ops"])
        self.assertEqual(ops_selected["desktop"], ["gents-client-host"])
        self.assertEqual(ops_selected["native"], ["gents-desktop-bridge", "gents-fixture-host", "gents-desktop-tauri"])
        ops_native = next(entry for entry in ops["matrix"] if entry["job"] == f"test:{gate.MACOS_ONLY}")
        self.assertEqual(ops_native["macos_tests"], ["gents-client-ops", "gents-client-host"])
        self.assertTrue(ops_native["go"])

    def test_a_store_change_tests_everything_above_it(self):
        selection = select("crates/gents-store/src/graphql.rs")
        selected = groups(selection)
        self.assertEqual(set(selected), {"store", "session", "runtime", "cli", "desktop", "native", gate.MACOS_ONLY})
        self.assertEqual(selected["store"], gate.GROUPS[1].packages)
        self.assertNotIn("gents-protocol", selection["affected"])
        self.assertTrue(selection["contract"]["ratchets"])
        self.assertFalse(select("crates/gents-lean-vocab/src/lib.rs")["contract"]["ratchets"])

    def test_proofs_replay_every_consumer_without_relinting(self):
        selection = select("crates/gents/proofs/Proofs/Request/CausalHop.lean")
        self.assertEqual(set(groups(selection)), {group.name for group in gate.GROUPS} | {gate.MACOS_ONLY})
        self.assertEqual(selection["built"], [])
        self.assertIn("lean-contract", selection["jobs"])
        self.assertIn("contract", selection["jobs"])
        self.assertNotIn("lint", selection["jobs"])
        self.assertTrue(selection["contract"]["ts_lean"])

    def test_the_lint_variants_run_only_when_a_crate_they_build_or_check_changed(self):
        # The live suites, the Vera feature, gents-loop's WASI build, or the
        # desktop app's capabilities (its own crate alone selects only those).
        for path in ("crates/gents-store/src/graphql.rs", "crates/gents-cli/src/lib.rs",
                     "crates/gents-loop/src/lib.rs", "apps/gents-desktop/src-tauri/src/lib.rs", "Cargo.lock"):
            with self.subTest(path=path):
                self.assertIn("lint-variants", select(path)["jobs"])
        tauri = select("apps/gents-desktop/src-tauri/src/lib.rs")
        self.assertEqual((tauri["live_e2e_lint"], tauri["lint_vera"]), ([], False))
        self.assertNotIn("gents-loop", tauri["built"])
        self.assertEqual([entry["variant"] for entry in tauri["lint_variants"]], ["desktop-capabilities"])
        self.assertEqual([entry["variant"] for entry in select("crates/gents-desktop-bridge/src/lib.rs")["lint_variants"]],
                         ["desktop-capabilities"])
        self.assertEqual([entry["variant"] for entry in select("crates/gents-loop/src/lib.rs", tier="draft")["lint_variants"]],
                         list(gate.LINT_VARIANTS))

    def test_the_vera_check_runs_where_the_cli_is_built_and_its_vera_tests_are_not(self):
        def variants(*files, **options):
            return [entry["variant"] for entry in select(*files, **options)["lint_variants"]]
        # A draft builds the CLI above a changed crate without testing it.
        draft = select("crates/gents-store/src/graphql.rs", tier="draft")
        self.assertTrue(draft["lint_vera"])
        self.assertNotIn("gents-cli", " ".join(entry["packages"] for entry in draft["matrix"]).split())
        self.assertEqual(variants("crates/gents-store/src/graphql.rs", tier="draft"),
                         ["live-e2e", "vera-cli", "desktop-capabilities"])
        # Wherever the CLI is tested its Vera tests build the feature, in a job per group or in the Vera job.
        for selection in (select("crates/gents-store/src/graphql.rs"), select("crates/gents-cli/src/lib.rs", tier="draft"),
                          select(everything=True), sharded(1, everything=True)):
            self.assertFalse(selection["lint_vera"])
            self.assertNotIn("vera-cli", [entry["variant"] for entry in selection["lint_variants"]])
            vera = [entry["vera"].split() for entry in selection["matrix"]]
            vera += [entry["packages"].split() for entry in selection["vera"]]
            self.assertIn("gents-cli", [package for packages in vera for package in packages])
        # A CLI target its Vera tests do not build is one file that names neither the feature nor a module.
        cli = next(entry for entry in gate.workspace_metadata()["packages"] if entry["name"] == "gents-cli")
        unbuilt = gate.target_arguments("gents-cli") - set(gate.VERA_TESTS["gents-cli"])
        self.assertEqual({flags[0] for flags in unbuilt}, {"--bin", "--test"})
        for flags in sorted(unbuilt):
            with self.subTest(target=flags):
                root = next(target["src_path"] for target in cli["targets"]
                            if target["name"] == flags[1] and flags[0][2:] in target["kind"])
                self.assertNotRegex(Path(root).read_text(), r"(?m)vera|^\s*(?:pub\s+)?mod\s+\w+\s*;|#\[path|include!")
        # A focused rerun still gets the check it names.
        self.assertEqual(variants(everything=True, only={"lint-variants:vera-cli"}), ["vera-cli"])
        # A crate none of them reaches is linted without them.
        self.assertEqual({"lint", "lint-variants"} & set(select("crates/gents-media-host/src/lib.rs")["jobs"]),
                         {"lint"})
        self.assertEqual(select("crates/gents-media-host/src/lib.rs")["lint_variants"], [])
        for path in ("packages/gents-desktop-ui/src/index.ts", "crates/gents/proofs/Proofs/Request/CausalHop.lean",
                     "README.md"):
            with self.subTest(path=path):
                self.assertNotIn("lint-variants", select(path)["jobs"])
                self.assertEqual(select(path)["lint_variants"], [])

    def test_the_lint_jobs_build_on_the_portable_runners_within_their_compile_budget(self):
        selection = select(everything=True)
        self.assertEqual(selection["build_jobs"]["portable"], str(ROLES["portable"]["jobs"]["build"]))
        jobs = workflow_jobs(CI)
        self.assertEqual(gate.workflow_role("lint"), "linux_lint")
        self.assertIn("runs-on: ${{ matrix.runs_on }}", jobs["lint-variants"])
        for entry in selection["lint_variants"]:
            expected_role = "linux" if entry["variant"] in ("desktop-capabilities", "wasi") else "portable"
            self.assertEqual(entry["role"], expected_role, entry["variant"])
            self.assertEqual(entry["runs_on"], ROLES[expected_role]["labels"], entry["variant"])
            self.assertEqual(entry["build_jobs"], str(ROLES[expected_role]["jobs"]["build"]), entry["variant"])
        self.assertLess(ROLES["linux"]["jobs"]["build"], ROLES["portable"]["jobs"]["build"])
        for job, budget, named in (("lint", "fromJSON(needs.plan.outputs.plan).build_jobs.linux_lint", "linux_lint"),
                                   ("lint-variants", "matrix.build_jobs", "${{ matrix.role }}")):
            with self.subTest(job=job):
                self.assertIn(f"CARGO_BUILD_JOBS: ${{{{ {budget} || vars.CARGO_BUILD_JOBS", jobs[job])
                self.assertIn(f"uses: ./.github/actions/rust-runner\n        with:\n          role: {named}\n", jobs[job])
                self.assertIn("PROFILE: ci-native", jobs[job])
        self.assertIn("PROFILE: ci-native", jobs["test"])
        self.assertIn("lean-contract: ${{ matrix.group == 'native' && 'deferred' || 'true' }}", jobs["test"])
        self.assertIn("lean-contract: deferred", jobs["contract"])

    def test_run_lint_uses_cargo_check_for_product_pass_and_clippy_for_all_targets(self):
        calls = []
        selection = select("crates/gents-loop/src/lib.rs")
        with mock.patch.dict(os.environ, {"PROFILE": "ci-native"}), \
                mock.patch.object(gate, "system_preflight", return_value=True), \
                mock.patch.object(gate, "sh", lambda cmd, **_: calls.append(cmd) or True):
            gate.run_lint(selection)
        packages = [flag for pkg in selection["built"] for flag in ("-p", pkg)]
        self.assertEqual(calls, [
            ["cargo", "hakari", "generate", "--diff"],
            ["cargo", "check", *packages, "--profile", "ci-native"],
            ["cargo", "clippy", *packages, "--all-targets", "--profile", "ci-native", "--", "-D", "warnings"],
        ])

    def test_native_desktop_selection_uses_manifest_features_on_macos(self):
        from unittest.mock import patch

        with patch.object(gate.sys, "platform", "darwin"):
            self.assertEqual(gate.feature_flags("gents-desktop-bridge"), [])

    def test_lint_passes_dispatch_check_and_clippy_independently(self):
        selection = select("crates/gents-loop/src/lib.rs")
        packages = [flag for pkg in selection["built"] for flag in ("-p", pkg)]
        self.assertEqual([entry["unit"] for entry in selection["lint_passes"]], ["lint:check", "lint:clippy"])
        for lint_pass, expected in (
            ("check", [
                ["cargo", "hakari", "generate", "--diff"],
                ["cargo", "check", *packages, "--profile", "ci-native"],
            ]),
            ("clippy", [
                ["cargo", "clippy", *packages, "--all-targets", "--profile", "ci-native", "--", "-D", "warnings"],
            ]),
        ):
            with self.subTest(lint_pass=lint_pass):
                calls = []
                with mock.patch.dict(os.environ, {"PROFILE": "ci-native"}), \
                        mock.patch.object(gate, "keep_core_packs_fresh"), \
                        mock.patch.object(gate, "system_preflight", return_value=True), \
                        mock.patch.object(gate, "sh", lambda cmd, calls=calls, **_: calls.append(cmd) or True):
                    gate.run(selection, f"lint:{lint_pass}")
                self.assertEqual(calls, expected)
        # clippy.toml alone selects only the clippy pass, not cargo check.
        clippy_only = select("clippy.toml")
        self.assertEqual([entry["unit"] for entry in clippy_only["lint_passes"]], ["lint:clippy"])
        calls = []
        with mock.patch.object(gate, "keep_core_packs_fresh"), \
                mock.patch.object(gate, "system_preflight", return_value=True), \
                mock.patch.object(gate, "sh", lambda cmd, **_: calls.append(cmd) or True), \
                contextlib.redirect_stdout(io.StringIO()):
            gate.run(clippy_only, "lint:check")
        self.assertEqual(calls, [])
        with mock.patch.object(gate, "keep_core_packs_fresh"), self.assertRaises(SystemExit):
            gate.run(selection, "lint:nonexistent")
        # GATE_ONLY can focus a single lint pass.
        focused = gate.plan([], MEMBERS, everything=True, only={"lint:check"})
        self.assertEqual(focused["jobs"], ["lint"])
        self.assertEqual([entry["unit"] for entry in focused["lint_passes"]], ["lint:check"])
        # Workflow runs lint as a matrix over lint_passes; hakari & graph metrics run only on check.
        lint_block = workflow_jobs(CI)["lint"]
        self.assertIn("matrix: ${{ fromJSON(needs.plan.outputs.lint_passes) }}", lint_block)
        self.assertIn('make gate-run JOB="lint:${{ matrix.pass }}"', lint_block)
        self.assertIn("if: matrix.pass == 'check'", lint_block)
        self.assertIn("unit: ${{ matrix.unit }}", lint_block)

    def test_an_archive_builds_the_helpers_its_tests_run(self):
        self.assertEqual(gate.archive_packages(["gents-tools"]), ["gents-tools", "gents-fs-runner"])
        self.assertEqual(gate.archive_packages(["gents-fs-runner", "gents-tools"]), ["gents-fs-runner", "gents-tools"])
        self.assertEqual(gate.archive_packages(["gents-store"]), ["gents-store"])
        members = set(MEMBERS)
        for package, helpers in gate.TEST_HELPER_PACKAGES.items():
            self.assertIn(package, members)
            self.assertTrue(set(helpers) <= members, helpers)

    def test_the_wasi_build_uses_a_linux_runner_only_on_our_own_hosts(self):
        self.assertEqual(gate.light_build_role(), "linux")
        self.assertEqual(ROLES["linux"]["cache"], ROLES["portable"]["cache"])
        self.assertLessEqual(ROLES["linux"]["target"]["max_gib"], ROLES["portable"]["target"]["max_gib"])
        self.assertEqual(ROLES["linux"]["target"]["floor_gib"], ROLES["portable"]["target"]["floor_gib"])
        for environment in ({"GATE_FALLBACK": "hosted"}, {"GATE_FORK": "true"}):
            with self.subTest(environment=environment), mock.patch.dict(os.environ, environment):
                self.assertEqual(gate.light_build_role(), "portable")
                wasi = next(entry for entry in select("crates/gents-loop/src/lib.rs")["lint_variants"]
                            if entry["variant"] == "wasi")
                self.assertEqual((wasi["role"], wasi["runs_on"]), ("portable", gate.runner("portable")))

    def test_side_lint_builds_are_incremental_in_their_own_kept_trees(self):
        with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "/cache/runner-a", "RUSTC_WRAPPER": "sccache"}):
            self.assertEqual(gate.side_tree_env("live-e2e"), {"CARGO_TARGET_DIR": "/cache/runner-a/live-e2e",
                                                              "CARGO_INCREMENTAL": "1", "RUSTC_WRAPPER": ""})
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("CARGO_TARGET_DIR", None)
            os.environ.pop("RUSTC_WRAPPER", None)
            self.assertEqual(gate.side_tree_env("live-e2e"), {"CARGO_INCREMENTAL": "1", "RUSTC_WRAPPER": ""})
        # Under kache nothing incremental is written, so the variants build in the job's tree.
        for wrapper in ("kache", "/usr/local/bin/kache"):
            for name in gate.SIDE_TREES:
                with self.subTest(wrapper=wrapper, name=name):
                    with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "/cache/runner-a", "RUSTC_WRAPPER": wrapper}):
                        self.assertEqual(gate.side_tree_env(name), {"CARGO_INCREMENTAL": "0"})
                    with mock.patch.dict(os.environ, {"RUSTC_WRAPPER": wrapper}):
                        os.environ.pop("CARGO_TARGET_DIR", None)
                        self.assertEqual(gate.side_tree_env(name), {"CARGO_INCREMENTAL": "0"})
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            gate.side_tree_env("unknown")
        # The runner's reclamation empties exactly the side trees the gate writes.
        spec = importlib.util.spec_from_file_location(
            "build_space", gate.ROOT / ".github/scripts/ensure-rust-build-space.py")
        build_space = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(build_space)
        self.assertEqual(build_space.SIDE_TREES, gate.SIDE_TREES)

    def test_lint_variants_share_the_jobs_tree_under_kache(self):
        calls = []
        with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "/cache/runner-a", "PROFILE": "ci-native",
                                          "RUSTC_WRAPPER": "/usr/local/bin/kache"}), \
                mock.patch.object(gate, "system_preflight", return_value=True), \
                mock.patch.object(gate, "rust_target_installed", return_value=True), \
                mock.patch.object(gate, "sh", lambda cmd, env=None, **_: calls.append((cmd, env)) or True):
            gate.run_lint_variants(select("crates/gents-loop/src/lib.rs", tier="draft"))
        builds = [env for cmd, env in calls if cmd[0] == "cargo"]
        self.assertEqual(len(builds), 3)
        for env in builds:
            self.assertEqual((env["CARGO_TARGET_DIR"], env["CARGO_INCREMENTAL"], env["RUSTC_WRAPPER"]),
                             ("/cache/runner-a", "0", "/usr/local/bin/kache"))

    def test_lint_variants_combines_live_e2e_and_isolates_side_trees(self):
        calls = []
        selection = select("crates/gents-loop/src/lib.rs", tier="draft")
        with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "/cache/runner-a", "PROFILE": "ci-native",
                                          "RUSTC_WRAPPER": "sccache"}), \
                mock.patch.object(gate, "system_preflight", return_value=True), \
                mock.patch.object(gate, "rust_target_installed", return_value=True), \
                mock.patch.object(gate, "sh", lambda cmd, env=None, **_: calls.append((cmd, env)) or True):
            gate.run_lint_variants(selection)
        self.assertFalse(any(item[0][:2] == ["rustup", "target"] for item in calls))
        live = [item for item in calls if item[0][:2] == ["cargo", "clippy"]]
        self.assertEqual(len(live), 1)
        self.assertEqual(live[0][0], [
            "cargo", "clippy", "-p", "gents", "-p", "gents-cli", "--tests",
            "--features", "gents/live-e2e,gents-cli/live-e2e", "--profile", "ci-native", "--", "-D", "warnings",
        ])
        self.assertEqual(live[0][1]["CARGO_TARGET_DIR"], "/cache/runner-a/live-e2e")
        self.assertEqual((live[0][1]["CARGO_INCREMENTAL"], live[0][1]["RUSTC_WRAPPER"]), ("1", ""))
        [vera] = [item for item in calls if item[0][:2] == ["cargo", "check"]]
        self.assertEqual(vera[0], [
            "cargo", "check", "-p", "gents-cli", "--tests", "--features", "vera", "--profile", "ci-native",
        ])
        self.assertEqual(vera[1]["CARGO_TARGET_DIR"], "/cache/runner-a/vera")
        self.assertEqual((vera[1]["CARGO_INCREMENTAL"], vera[1]["RUSTC_WRAPPER"]), ("1", ""))
        [wasm] = [item for item in calls if item[0][:2] == ["cargo", "build"]]
        self.assertEqual(wasm[0], [
            "cargo", "build", "-p", "gents-loop", "--target", "wasm32-wasip1", "--profile", "ci-native",
        ])
        self.assertEqual(wasm[1]["CARGO_TARGET_DIR"], "/cache/runner-a/wasm32-wasip1")
        self.assertEqual((wasm[1]["CARGO_INCREMENTAL"], wasm[1]["RUSTC_WRAPPER"]), ("1", ""))
        # Single-package live-e2e selection checks only that crate.
        calls.clear()
        with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "/cache/runner-a", "PROFILE": ""}), \
                mock.patch.object(gate, "system_preflight", return_value=True), \
                mock.patch.object(gate, "sh", lambda cmd, env=None, **_: calls.append((cmd, env)) or True):
            gate.run_lint_variants(select("crates/gents-cli/src/lib.rs"))
        [cli_live] = [item for item in calls if item[0][:2] == ["cargo", "clippy"]]
        self.assertEqual(cli_live[0], [
            "cargo", "clippy", "-p", "gents-cli", "--tests", "--features", "gents-cli/live-e2e", "--", "-D", "warnings",
        ])
        self.assertIn("PROFILE: ci-native", workflow_jobs(CI)["lint-variants"])
        # When wasm32-wasip1 is missing locally, run_lint_variants installs it before building.
        calls.clear()
        with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "/cache/runner-a", "PROFILE": "ci-native",
                                          "RUSTC_WRAPPER": "sccache"}), \
                mock.patch.object(gate, "system_preflight", return_value=True), \
                mock.patch.object(gate, "rust_target_installed", return_value=False), \
                mock.patch.object(gate, "sh", lambda cmd, env=None, **_: calls.append((cmd, env)) or True):
            gate.run_lint_variants(select("crates/gents-loop/src/lib.rs"))
        self.assertIn(["rustup", "target", "add", "wasm32-wasip1"], [item[0] for item in calls])

    def test_lint_variants_dispatches_each_variant_independently(self):
        selection = select("crates/gents-loop/src/lib.rs", tier="draft")
        expected = {
            "live-e2e": ["cargo", "clippy"],
            "vera-cli": ["cargo", "check", "-p", "gents-cli"],
            "wasi": ["cargo", "build", "-p", "gents-loop"],
            "desktop-capabilities": ["./scripts/check-desktop-capabilities.sh"],
        }
        for variant, prefix in expected.items():
            with self.subTest(variant=variant):
                calls = []
                preflight = mock.Mock(return_value=True)
                with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "/cache/runner-a", "PROFILE": "ci-native",
                                          "RUSTC_WRAPPER": "sccache"}), \
                        mock.patch.object(gate, "keep_core_packs_fresh"), \
                        mock.patch.object(gate, "system_preflight", preflight), \
                        mock.patch.object(gate, "rust_target_installed", return_value=True), \
                        mock.patch.object(gate, "sh", lambda cmd, env=None, calls=calls, **_: calls.append((cmd, env)) or True):
                    gate.run(selection, f"lint-variants:{variant}")
                self.assertEqual(len(calls), 1, calls)
                self.assertEqual(calls[0][0][:len(prefix)], prefix)
                self.assertEqual(preflight.called, variant != "desktop-capabilities")
        # Requesting an unselected variant is a clean no-op; an unknown variant fails.
        calls = []
        with mock.patch.object(gate, "keep_core_packs_fresh"), \
                mock.patch.object(gate, "sh", lambda cmd, env=None, **_: calls.append(cmd) or True), \
                contextlib.redirect_stdout(io.StringIO()):
            gate.run(select("apps/gents-desktop/src-tauri/src/lib.rs"), "lint-variants:wasi")
        self.assertEqual(calls, [])
        with mock.patch.object(gate, "keep_core_packs_fresh"), self.assertRaises(SystemExit):
            gate.run(selection, "lint-variants:nonexistent")
        # GATE_ONLY can focus a single variant or exclude lint-variants entirely.
        focused = gate.plan([], MEMBERS, everything=True, only={"lint-variants:vera-cli"})
        self.assertEqual(focused["jobs"], ["lint-variants"])
        self.assertEqual([entry["variant"] for entry in focused["lint_variants"]], ["vera-cli"])
        excluded = gate.plan([], MEMBERS, everything=True, only={"lint"})
        self.assertEqual(excluded["jobs"], ["lint"])
        self.assertEqual(excluded["lint_variants"], [])
        # Workflow runs each matrix entry through gate-run and skips rust-runner for desktop-capabilities.
        block = workflow_jobs(CI)["lint-variants"]
        self.assertIn('make gate-run JOB="lint-variants:${{ matrix.variant }}"', block)
        self.assertIn("if: matrix.variant != 'desktop-capabilities'", block)
        self.assertIn("unit: ${{ matrix.unit }}", block)

    def test_makefile_check_variants_mirrors_ci_lint_variants(self):
        makefile = (gate.ROOT / "Makefile").read_text()
        self.assertIn("make check-variants", makefile)
        self.assertRegex(makefile, r"(?m)^\.PHONY:.*\bcheck-variants\b")
        match = re.search(r"(?ms)^check-variants:\n((?:\t.*\n)+)", makefile)
        self.assertIsNotNone(match, "Makefile must define a check-variants target")
        recipe = match.group(1)
        for expected in (
            "clippy -p gents -p gents-cli --tests --features gents/live-e2e,gents-cli/live-e2e",
            "check -p gents-cli --tests --features vera",
            "build -p gents-loop --target wasm32-wasip1",
            "./scripts/check-desktop-capabilities.sh",
        ):
            self.assertIn(expected, recipe)

    def test_the_live_suites_are_linted_only_when_they_or_their_crates_changed(self):
        self.assertEqual(select("crates/gents-store/src/graphql.rs")["live_e2e_lint"], ["gents", "gents-cli"])
        self.assertEqual(select("crates/gents-cli/src/lib.rs")["live_e2e_lint"], ["gents-cli"])
        self.assertEqual(select("crates/gents-media-host/src/lib.rs")["live_e2e_lint"], [])
        self.assertEqual(select("packages/gents-desktop-ui/src/index.ts")["live_e2e_lint"], [])

    def test_a_draft_tests_what_it_changes_and_lints_what_depends_on_it(self):
        selection = select("crates/gents-store/src/graphql.rs", tier="draft")
        self.assertEqual(groups(selection), {"store": ["gents-store"], gate.MACOS_ONLY: []})
        self.assertEqual(
            gate.macos_only_tests("gents-store"),
            {("--lib",): ["macos_system_keychain_tests::"]},
        )
        self.assertIn("gents-cli", selection["built"])
        self.assertIn("lint", selection["jobs"])
        self.assertTrue(selection["contract"]["ratchets"])
        proofs = select("crates/gents/proofs/Proofs.lean", tier="draft")
        self.assertEqual(set(groups(proofs)), {group.name for group in gate.GROUPS} | {gate.MACOS_ONLY})

    def test_prose_selects_nothing(self):
        selection = select("README.md", "CHANGELOG.md", "AGENTS.md")
        self.assertEqual(selection["jobs"], [])
        self.assertEqual(selection["matrix"], [])

    def test_frontend_changes_run_the_frontend_and_the_consumer_scan(self):
        selection = select("packages/gents-desktop-ui/src/index.ts")
        self.assertEqual(selection["jobs"],
                         ["contract", "ts-browser", "ts-fuzz", "ts-mobile-perf", "ts-packages", "ts-unit"])
        self.assertEqual([entry["suite"] for entry in selection["desktop_ui"]],
                         ["unit", "mobile-perf", *(["browser"] * gate.BROWSER_SHARDS)])
        self.assertFalse(any("perf:mobile" in command for command in gate.TS_JOBS["ts-unit"]))
        self.assertTrue(any("perf:mobile" in command for command in gate.TS_JOBS["ts-mobile-perf"]))
        # One unit proves the production build; the browser units don't use it.
        built = [job for job, commands in gate.TS_JOBS.items()
                 if "npm --prefix apps/gents-desktop run build" in commands]
        self.assertEqual(built, ["ts-unit"])
        desktop_ui = workflow_jobs(CI)["desktop-ui"]
        self.assertIn("contains(fromJSON(needs.plan.outputs.jobs), 'ts-mobile-perf')", desktop_ui)
        self.assertIn("if: matrix.suite != 'unit'", desktop_ui)

    def test_reporting_changes_run_only_the_always_on_checks(self):
        guard = workflow_jobs(CI)["repository-guard"]
        self.assertIn("repository-guard", gate.ALWAYS)
        for report in ("ci_latency", "coverage_overlap"):
            self.assertIn(f"python3 scripts/ci/test_{report}.py", guard)
        for path in gate.REPORTING_FILES:
            with self.subTest(path=path):
                self.assertEqual(select(path)["jobs"], [])
                self.assertEqual(select(path, "crates/gents-store/src/lib.rs"),
                                 select("crates/gents-store/src/lib.rs"))

    def test_build_inputs_and_unknown_paths_select_everything(self):
        for path in ("Makefile", "scripts/ci/gate.py", "scripts/ci/new-script.py",
                     "third_party/noq/src/lib.rs", "new-top-level/file"):
            selection = select(path)
            self.assertTrue(selection["everything"], path)
            self.assertEqual(len(selection["affected"]), len(MEMBERS))

    def test_clippy_toml_selects_only_lint_and_lint_variants(self):
        selection = select("clippy.toml")
        self.assertFalse(selection["everything"])
        self.assertEqual(selection["jobs"], ["lint", "lint-variants"])
        self.assertEqual(selection["matrix"], [])
        self.assertEqual(selection["archives"], [])
        self.assertEqual(selection["live_e2e_lint"], ["gents", "gents-cli"])
        self.assertEqual([entry["variant"] for entry in selection["lint_variants"]], ["live-e2e"])
        self.assertFalse(selection["lint_vera"])
        self.assertEqual(selection["contract"]["tla"], [])
        self.assertEqual(gate.package_flags(selection), ["--workspace"])

    def test_rustfmt_toml_selects_only_fmt(self):
        selection = select("rustfmt.toml")
        self.assertFalse(selection["everything"])
        self.assertEqual(selection["jobs"], ["fmt"])
        self.assertEqual(selection["matrix"], [])
        self.assertEqual(selection["archives"], [])

    def test_rust_global_paths_skip_frontend_notary_and_tla(self):
        for path in (".cargo/config.toml", "rust-toolchain.toml"):
            with self.subTest(path=path):
                selection = select(path)
                self.assertFalse(selection["everything"])
                self.assertEqual(len(selection["affected"]), len(MEMBERS))
                self.assertLessEqual({"fmt", "lint", "lint-variants", "contract"}, set(selection["jobs"]))
                self.assertFalse(any(job.startswith("ts-") for job in selection["jobs"]), selection["jobs"])
                self.assertNotIn("notary-control", selection["jobs"])
                self.assertEqual(selection["contract"]["tla"], [])
                self.assertFalse(selection["contract"]["ts_lean"])
                self.assertEqual(gate.package_flags(selection), ["--workspace"])

    def test_cargo_toml_and_cargo_lock_select_rust_and_ts_packages_only(self):
        for path in ("Cargo.toml", "Cargo.lock"):
            with self.subTest(path=path):
                selection = select(path)
                self.assertFalse(selection["everything"])
                self.assertEqual(len(selection["affected"]), len(MEMBERS))
                self.assertLessEqual({"fmt", "lint", "lint-variants", "contract", "ts-packages"},
                                     set(selection["jobs"]))
                self.assertFalse({"ts-unit", "ts-mobile-perf", "ts-browser", "ts-fuzz", "notary-control"}
                                 & set(selection["jobs"]))
                self.assertEqual(selection["desktop_ui"], [])
                self.assertEqual(selection["contract"]["tla"], [])
                self.assertFalse(selection["contract"]["ts_lean"])

    def test_core_pack_inputs_are_flagged(self):
        self.assertTrue(select("crates/gents-core-packs/engineer/pack_config.json")["core_packs"])
        self.assertIn("gents-core-packs", select("crates/gents-core-packs/engineer/prompts/engineer.md")["affected"])
        self.assertTrue(select("crates/gents-pack/src/lib.rs")["core_packs"])
        self.assertFalse(select("crates/gents-cli/src/lib.rs")["core_packs"])

    def test_the_starter_bundle_manifest_selects_core_packs_its_crate_and_the_lockstep_check(self):
        selection = select(gate.STARTER_BUNDLE)
        self.assertTrue(selection["core_packs"])
        self.assertFalse(selection["everything"])
        self.assertEqual(selection["affected"], select("crates/gents-core-packs/build.rs")["affected"])
        self.assertIn("gents-pack", selection["affected"])
        self.assertEqual(
            gate.classify(gate.STARTER_BUNDLE, MEMBERS), {"core-packs", "crate:gents-core-packs", "ts"}
        )
        self.assertIn("ts-packages", gate.plan([gate.STARTER_BUNDLE], MEMBERS)["jobs"])
        self.assertTrue((gate.ROOT / gate.STARTER_BUNDLE).is_file())
        workflow = (gate.ROOT / ".github/workflows/core-packs.yml").read_text()
        self.assertIn(f'- "{gate.STARTER_BUNDLE}"', workflow)

    def test_a_workflow_only_change_runs_only_the_jobs_every_event_runs(self):
        selection = select(".github/workflows/core-packs.yml")
        self.assertEqual(selection["jobs"], [])
        self.assertFalse(selection["everything"])
        notary = select(".github/scripts/test-release-signing-mode.py")
        self.assertEqual(notary["jobs"], ["notary-control"])
        self.assertFalse(notary["everything"])

    def test_scripts_the_selected_jobs_run_are_never_inert(self):
        # A path that classifies as inert runs only the always-on jobs, so every
        # script a plan-selected job or the runner setup calls must select work.
        jobs = workflow_jobs(CI)
        sources = [jobs[name] for name in set(gate.WORKFLOW_JOBS.values()) | set(gate.MATRIX_JOBS)]
        sources += [(gate.ROOT / ".github/actions/rust-runner/action.yml").read_text(),
                    Path(gate.__file__).read_text()]
        referenced = {path for text in sources for path in SCRIPT.findall(text)}
        self.assertIn(".github/scripts/host-runtime-service.sh", referenced)
        for path in sorted(referenced):
            self.assertTrue((gate.ROOT / path).exists(), path)
            self.assertNotEqual(gate.classify(path, MEMBERS), {"inert"}, path)

    def test_version_lockstep_inputs_select_the_frontend_gate(self):
        # Cargo.toml and Cargo.lock select ts-packages (which runs
        # test:version-lockstep) without triggering Playwright or Bombadil.
        paths = [
            "Cargo.toml", "Cargo.lock", "package-lock.json", "apps/review-demo/package.json",
            "scripts/bump-version.sh", "scripts/version-lockstep/carriers.mjs", gate.STARTER_BUNDLE,
        ]
        for path in paths:
            self.assertTrue({"ts", "ts-packages", "all"} & gate.classify(path, MEMBERS), path)
            self.assertIn("ts-packages", select(path)["jobs"], path)

    def test_a_tauri_conf_only_change_selects_ts_packages_and_its_crate(self):
        for path in gate.VERSION_CARRIER_FILES:
            self.assertTrue((gate.ROOT / path).exists(), path)
            tags = gate.classify(path, MEMBERS)
            self.assertIn("ts", tags, path)
            self.assertTrue(any(tag.startswith("crate:") for tag in tags), path)
            self.assertNotIn("all", tags, path)
            self.assertIn("ts-packages", gate.plan([path], MEMBERS)["jobs"], path)

    def test_other_files_under_the_tauri_crate_do_not_select_ts_packages(self):
        crate_dir = "apps/gents-desktop/src-tauri/"
        siblings = [
            crate_dir + "src/main.rs",
            crate_dir + "Cargo.toml",
            crate_dir + "capabilities/default.json",
            "apps/fixture-host/src-tauri/tauri.conf.json.bak",
        ]
        for path in siblings:
            tags = gate.classify(path, MEMBERS)
            self.assertNotIn("ts", tags, path)
            self.assertNotIn("all", tags, path)

    def test_overrides_must_be_label_lists(self):
        os.environ["GATE_RUNNER_OVERRIDES"] = '{"portable": ["self-hosted", "Linux", "X64", "ci-other"]}'
        try:
            self.assertEqual(gate.runner("portable", fork=False, fallback=False),
                             ["self-hosted", "Linux", "X64", "ci-other"])
            self.assertEqual(gate.runner("cli", fork=False, fallback=False), ROLES["cli"]["labels"])
        finally:
            del os.environ["GATE_RUNNER_OVERRIDES"]
        for value in ("ci-portable", '{"portable": "ci-portable"}', '{"portable": []}', '{"portable": [""]}',
                      '{"portable": [1]}', "[]"):
            os.environ["GATE_RUNNER_OVERRIDES"] = value
            try:
                with self.assertRaises(SystemExit, msg=value):
                    gate.runner("portable", fork=False, fallback=False)
            finally:
                del os.environ["GATE_RUNNER_OVERRIDES"]

    def test_every_named_test_target_exists(self):
        # Integration tests are folded into one `integration` binary per crate;
        # a stale `--test <name>` would fail to build only on the runner.
        metadata = json.loads(subprocess.run(
            ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
            cwd=gate.ROOT, check=True, stdout=subprocess.PIPE).stdout)
        targets = {target["name"] for package in metadata["packages"] for target in package["targets"]
                   if "test" in target["kind"]}
        named = set(re.findall(r'"--test", "([\w-]+)"', Path(gate.__file__).read_text()))
        self.assertEqual(named, {"integration", "protocol", "write_owner_structure", "e2e_triggers"})
        self.assertLessEqual(named, targets)

    def test_only_narrows_a_plan(self):
        selection = select(everything=True, only={"lint", "test:cli"})
        self.assertEqual(selection["jobs"], ["lint", "test:cli"])
        self.assertEqual(list(groups(selection)), ["cli"])
        self.assertEqual(selection["archives"], [])


def sharded(count, *files, **options):
    os.environ["GATE_PORTABLE_SHARDS"] = str(count)
    try:
        return select(*files, **options)
    finally:
        del os.environ["GATE_PORTABLE_SHARDS"]


def archived(selection):
    return [package for entry in selection["archives"] for package in entry["packages"].split()]


def vera_jobs(selection):
    return [entry["packages"].split() for entry in selection["vera"]]


VERA_ALONE = ["gents-shared-home"]
VERA_REST = ["gents-store", "gents-tools", "gents-toolcalls", "gents", "gents-cli"]


class Shards(unittest.TestCase):
    PORTABLE = [package for group in gate.GROUPS if group.runner == "portable" for package in group.packages]

    def test_the_portable_groups_build_once_and_run_as_slices(self):
        selection = sharded(4, everything=True)
        self.assertEqual(set(groups(selection)), {"native", gate.MACOS_ONLY})
        self.assertEqual(archived(selection), self.PORTABLE)
        self.assertTrue(selection["archives"][0]["go"])
        self.assertEqual([(entry["index"], entry["count"]) for entry in selection["shards"]],
                         [(1, 4), (2, 4), (3, 4), (4, 4)])
        self.assertIn("build:portable", selection["jobs"])
        self.assertIn("shard:portable", selection["jobs"])
        self.assertFalse(any(job in selection["jobs"] for job in ("test:foundation", "test:store", "test:session")))

    def test_one_slice_runs_in_the_build_job(self):
        selection = sharded(1, everything=True)
        self.assertEqual(selection["shards"], [])
        self.assertTrue(all(entry["run"] for entry in selection["archives"]))
        self.assertIn("build:portable", selection["jobs"])
        self.assertNotIn("shard:portable", selection["jobs"])
        [sharded_build] = sharded(3, everything=True)["archives"]
        self.assertFalse(sharded_build["run"])
        self.assertNotIn("partition", sharded_build)

    def test_the_build_jobs_slice_splits_into_the_roles_partitions_on_any_runner(self):
        count = ROLES["portable"]["partitions"]
        archives = slices = sharded(1, everything=True)["archives"]
        self.assertEqual([(entry["partition"], entry["partitions"]) for entry in slices],
                         [(index, count) for index in range(1, count + 1)])
        self.assertEqual([entry["runs_on"] for entry in archives], [ROLES["portable"]["labels"]] * len(archives))
        seen = []
        for entry in slices:
            pkgs = entry["packages"].split()
            self.assertTrue(any(pkg not in gate.NO_TESTS for pkg in pkgs), entry)
            self.assertNotIn("vera", entry)
            self.assertEqual(entry["go"], bool(gate.AFTERBURNER & set(pkgs)))
            seen.extend(pkgs)
        # Disjoint partitions cover 100% of portable crates with zero overlap or omission.
        self.assertEqual(len(seen), len(set(seen)))
        self.assertEqual(set(seen), set(self.PORTABLE))
        # Every owner slice builds its helper packages (via archive_packages).
        for owner, helpers in gate.TEST_HELPER_PACKAGES.items():
            owner_slice = next(entry for entry in slices if owner in entry["packages"].split())
            built_pkgs = gate.archive_packages(owner_slice["packages"].split())
            for helper in helpers:
                self.assertIn(helper, built_pkgs)
        self.assertGreaterEqual(sum(1 for entry in slices if entry["go"]), 1)
        self.assertLessEqual(sum(1 for entry in slices if entry["go"]), len(gate.AFTERBURNER))

    def test_six_portable_partitions_isolate_heavy_crates_and_deep_compile_chains(self):
        self.assertEqual(ROLES["portable"]["partitions"], 6)
        self.assertEqual(gate.BROWSER_SHARDS, 6)
        selection = sharded(1, everything=True)
        slices = selection["archives"]
        heavy = ("gents", "gents-eval", "gents-cli", "gents-session", "gents-toolcalls", "gents-lean-vocab")
        bucket_of = {
            pkg: entry["partition"]
            for entry in slices
            for pkg in entry["packages"].split()
        }
        # Each of the 6 compile+test-heaviest crates seeds its own disjoint partition.
        self.assertEqual(len({bucket_of[crate] for crate in heavy}), len(heavy))
        # Heavy gents-eval and gents stay isolated from gents-lean-vocab and gents-tools.
        self.assertEqual(
            next(entry["packages"].split() for entry in slices if entry["partition"] == bucket_of["gents-eval"]),
            ["gents-eval"],
        )
        self.assertNotEqual(bucket_of["gents"], bucket_of["gents-tools"])
        # Depth-aware packing keeps upper-layer lightweight crates out of shallower buckets.
        depths = gate.workspace_depths()
        max_depth = max(
            depths.get(pkg, 0) for entry in slices for pkg in entry["packages"].split()
        )
        deep_buckets = [
            entry["partition"]
            for entry in slices
            if max(depths.get(pkg, 0) for pkg in entry["packages"].split()) == max_depth
        ]
        self.assertEqual(len(deep_buckets), 1)
        self.assertEqual(bucket_of["gents-client-host"], bucket_of["gents-cli"])
        self.assertIn(bucket_of["gents-host"], {bucket_of["gents-cli"], bucket_of["gents-eval"]})
        # Browser journeys shard across 6 hosted runners.
        browser_shards = [entry["shard"] for entry in selection["desktop_ui"] if entry["suite"] == "browser"]
        self.assertEqual(browser_shards, [f"{index}/6" for index in range(1, 7)])

    def test_parse_depths_ignores_dev_dependency_cycles(self):
        metadata = {
            "packages": [
                {"name": "base", "dependencies": [{"name": "top", "path": "../top", "kind": "dev"}]},
                {"name": "mid", "dependencies": [{"name": "base", "path": "../base", "kind": None}]},
                {"name": "top", "dependencies": [{"name": "mid", "path": "../mid", "kind": None}]},
            ],
        }
        self.assertEqual(gate.parse_depths(metadata), {"base": 0, "mid": 1, "top": 2})

    def test_forks_and_fallbacks_build_one_partition(self):
        self.assertEqual(gate.partitions("portable", fork=True, fallback=False), 1)
        self.assertEqual(gate.partitions("portable", fork=False, fallback=True), 1)

    def test_a_partitioned_build_runs_and_lists_only_its_partition(self):
        selection = sharded(1, everything=True)
        part2 = next(entry for entry in selection["archives"] if entry.get("partition") == 2)
        part2_pkgs = part2["packages"].split()
        captured = []

        def fake_nextest(arguments, stdout_file=None, **options):
            captured.append(arguments)
            if stdout_file is not None:
                suites = {
                    pkg: {"package-name": pkg, "binary-path": f"/tmp/{pkg}",
                          "testcases": {} if pkg in gate.NO_TESTS else {"t1": {"ignored": False}}}
                    for pkg in part2_pkgs
                }
                Path(stdout_file).write_text(json.dumps({"rust-suites": suites}))
            return True

        with tempfile.TemporaryDirectory() as directory, \
                mock.patch.dict(os.environ, {"GATE_ARCHIVE_DIR": directory, "RUST_TEST_THREADS": "8"}), \
                mock.patch.object(gate, "nextest", fake_nextest), \
                mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls: None)), \
                mock.patch.object(gate, "listed_tests", side_effect=AssertionError("must not invoke nextest list twice")):
            os.environ.pop("GITHUB_ACTIONS", None)  # build in this checkout, not a worktree
            gate.run(selection, "build:portable:2")
        build, run = captured
        selected = gate.build_arguments(part2_pkgs)
        self.assertEqual(build[:len(selected) + 1], ["list", *selected])
        self.assertNotIn("--partition", build)
        self.assertNotIn("--partition", run)
        self.assertEqual(run[run.index("--test-threads") + 1], "8")
        # Running without a partition index (`make gate-run JOB=build:portable`) unions all partitions.
        union_captured = []
        with tempfile.TemporaryDirectory() as directory, \
                mock.patch.dict(os.environ, {"GATE_ARCHIVE_DIR": directory}), \
                mock.patch.object(gate, "build_and_run", lambda entry, name, lean: union_captured.append(entry)), \
                mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls: None)):
            gate.run_build(selection, "portable")
        self.assertEqual(set(union_captured[0]["packages"].split()), set(self.PORTABLE))
        self.assertTrue(union_captured[0]["go"])
        self.assertNotIn("vera", union_captured[0])
        with self.assertRaises(SystemExit):
            gate.run_build(selection, "portable", ROLES["portable"]["partitions"] + 1)

    def test_the_build_jobs_slice_runs_from_its_build_without_an_archive(self):
        selection = sharded(1, everything=True)
        part2 = next(entry for entry in selection["archives"] if entry.get("partition") == 2)
        part2_pkgs = part2["packages"].split()
        captured, prebuilt = [], []

        def run(arguments, stdout_file=None, **options):
            captured.append((arguments, options))
            prebuilt.append(os.environ.get("GENTS_TEST_BINARIES_PREBUILT"))
            if stdout_file is not None:
                suites = {
                    pkg: {"package-name": pkg, "binary-path": f"/tmp/{pkg}",
                          "testcases": {} if pkg in gate.NO_TESTS else {"t1": {"ignored": False}}}
                    for pkg in part2_pkgs
                }
                Path(stdout_file).write_text(json.dumps({"rust-suites": suites}))
            return True

        with tempfile.TemporaryDirectory() as directory, \
                mock.patch.dict(os.environ, {"GATE_ARCHIVE_DIR": directory, "GITHUB_ACTIONS": "true",
                                             "RUNNER_TEMP": directory}), \
                mock.patch.object(gate, "nextest", run), \
                mock.patch.object(gate, "sh", lambda *_: self.fail("the in-job build adds no worktree")), \
                mock.patch.object(gate, "system_preflight", lambda: True), \
                mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls: None)), \
                mock.patch.object(gate, "listed_tests", side_effect=AssertionError("duplicate nextest list")), \
                mock.patch.object(gate, "results", []), contextlib.redirect_stdout(io.StringIO()):
            os.environ.pop("GENTS_TEST_BINARIES_PREBUILT", None)
            try:
                gate.run(selection, "build:portable:2")
            finally:
                os.environ.pop("GENTS_TEST_BINARIES_PREBUILT", None)
            self.assertEqual(list(Path(directory).iterdir()), [])
        (build, build_options), (test, test_options) = captured
        selected = gate.build_arguments(part2_pkgs)
        self.assertEqual(selected[selected.index("--cargo-profile") + 1], gate.ARCHIVE_PROFILE)
        self.assertEqual(build, ["list", *selected, "--timings", "--message-format", "json", "--run-ignored", "all"])
        self.assertEqual(test[:len(selected) + 1], ["run", *selected])
        self.assertEqual(test[len(selected) + 1:len(selected) + 3], ["--profile", "ci"])
        self.assertNotIn("cwd", build_options)
        self.assertNotIn("cwd", test_options)
        self.assertEqual(prebuilt, [None, "1"])
        for arguments in (build, test):
            self.assertFalse({"--archive-file", "--workspace-remap"} & set(arguments))

    def test_a_package_breaking_no_tests_stops_the_build_jobs_run(self):
        selection = sharded(1, everything=True)
        no_test_entry = next(entry for entry in selection["archives"]
                             if set(entry["packages"].split()) & set(gate.NO_TESTS))
        no_test_pkgs = no_test_entry["packages"].split()
        captured = []

        def fake_nextest(arguments, stdout_file=None, **_):
            captured.append(arguments[0])
            if stdout_file is not None:
                suites = {
                    pkg: {"package-name": pkg, "binary-path": f"/tmp/{pkg}", "testcases": {"t1": {"ignored": False}}}
                    for pkg in no_test_pkgs
                }
                Path(stdout_file).write_text(json.dumps({"rust-suites": suites}))
            return True

        with mock.patch.object(gate, "nextest", fake_nextest), \
                mock.patch.object(gate, "system_preflight", lambda: True), \
                mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls: None)), \
                mock.patch.object(gate, "results", []) as results, contextlib.redirect_stdout(io.StringIO()):
            os.environ.pop("GITHUB_ACTIONS", None)
            gate.run(selection, f"build:portable:{no_test_entry['partition']}")
            [check] = [result for result in results if result[0] == "check portable build"]
        self.assertEqual(captured, ["list"])
        self.assertIn("listed in NO_TESTS", check[1])

    def test_the_build_waits_for_the_lean_contract_before_its_tests(self):
        events = []

        class Contract:
            def wait(self):
                events.append("wait")
                return self.built

            def stop(self):
                events.append("stop")

        selection = with_event("pull_request", lambda: sharded(1, everything=True))
        for built in (True, False):
            events.clear()
            contract = Contract()
            contract.built = built
            with tempfile.TemporaryDirectory() as directory, \
                    mock.patch.dict(os.environ, {"GATE_ARCHIVE_DIR": directory}), \
                    mock.patch.object(gate, "nextest", lambda arguments, **options: events.append(arguments[0]) or True), \
                    mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls, contract=contract: contract)), \
                    mock.patch.object(gate, "listed_tests", lambda archive, source: (
                        {package: (0 if package in gate.NO_TESTS else 1, 0) for package in self.PORTABLE}, [])):
                os.environ.pop("GITHUB_ACTIONS", None)
                gate.run(selection, "build:portable:1")
            if built:
                # Partition 1 runs only its own crates; the Vera tests run in the Vera job.
                self.assertEqual(events, ["list", "wait", "run", "stop"])
            else:
                self.assertEqual(events, ["list", "wait", "stop"])
            events.clear()
            with tempfile.TemporaryDirectory() as directory, \
                    mock.patch.dict(os.environ, {"GATE_ARCHIVE_DIR": directory}), \
                    mock.patch.object(gate, "nextest", lambda arguments, **options: events.append(arguments[0]) or True), \
                    mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls, contract=contract: contract)):
                os.environ.pop("GITHUB_ACTIONS", None)
                gate.run(selection, "vera:portable:1")
            if built:
                self.assertEqual((events[0], events[-1]), ("wait", "stop"))
                self.assertEqual(set(events[1:-1]), {"run"})
                self.assertTrue(len(events) >= 3)
            else:
                self.assertEqual(events, ["wait", "stop"])
        jobs = workflow_jobs(CI)
        self.assertIn("      - &portable-rust-runner\n", jobs["build"])
        self.assertIn("lean-contract: deferred", jobs["build"])
        self.assertIn("      - *portable-rust-runner\n", jobs["vera"])

    def test_zero_or_unset_keeps_one_job_per_group(self):
        for selection in (select(everything=True), sharded(0, everything=True)):
            self.assertEqual(set(groups(selection)), {group.name for group in gate.GROUPS} | {gate.MACOS_ONLY})
            self.assertEqual((selection["archives"], selection["shards"]), ([], []))

    def test_never_more_slices_than_crates_with_tests(self):
        selection = sharded(6, "crates/gents-store/src/graphql.rs", tier="draft")
        self.assertEqual(archived(selection), ["gents-store"])
        self.assertEqual(selection["shards"], [])
        self.assertTrue(selection["archives"][0]["run"])
        self.assertNotIn("partition", selection["archives"][0])
        compile_only = sharded(6, "crates/gents-core-packs/src/lib.rs", tier="draft")
        self.assertEqual(archived(compile_only), ["gents-core-packs"])
        self.assertEqual(compile_only["shards"], [])
        self.assertIn("build:portable", compile_only["jobs"])
        self.assertNotIn("shard:portable", compile_only["jobs"])

    def test_only_selects_portable_groups_or_the_whole_archive(self):
        session = sharded(4, everything=True, only={"test:session"})
        self.assertEqual(archived(session), gate.GROUPS[2].packages)
        self.assertEqual(session["jobs"], ["build:portable", "shard:portable", "vera:portable"])
        self.assertEqual(vera_jobs(session), [["gents-tools", "gents-toolcalls"]])
        whole = sharded(4, everything=True, only={"shard:portable", "test:native"})
        self.assertEqual(archived(whole), self.PORTABLE)
        self.assertEqual(list(groups(whole)), ["native"])
        self.assertEqual(whole["vera"], [])
        self.assertNotIn("vera:portable", whole["jobs"])
        for count in (1, 4):
            vera = sharded(count, everything=True, only={"vera:portable"})
            self.assertEqual(vera["jobs"], ["vera:portable"])
            self.assertEqual((vera["archives"], vera["shards"], vera["matrix"]), ([], [], []))
            self.assertEqual(vera_jobs(vera), [VERA_ALONE, VERA_REST])
            neither = sharded(count, everything=True, only={"lint"})
            self.assertEqual((neither["archives"], neither["vera"]), ([], []))

    def test_the_slice_count_must_be_a_small_whole_number(self):
        for value in ("-1", "four", "1.5", "33"):
            with self.assertRaises(SystemExit, msg=value):
                sharded(value, everything=True)

    def test_an_archive_is_found_in_the_runner_temp_artifact_directory(self):
        saved = {name: os.environ.get(name) for name in ("GITHUB_ACTIONS", "RUNNER_TEMP")}
        os.environ.update(GITHUB_ACTIONS="true", RUNNER_TEMP="/runner/_temp")
        try:
            self.assertEqual(gate.archive_dir(), Path("/runner/_temp/gents-tests"))
        finally:
            for name, value in saved.items():
                if value is None:
                    os.environ.pop(name, None)
                else:
                    os.environ[name] = value

    def test_slices_cap_their_test_threads(self):
        captured = []
        original = gate.nextest
        gate.nextest = lambda arguments, **options: captured.append(arguments) or True
        saved = os.environ.get("RUST_TEST_THREADS")
        try:
            for threads in ("12", "4"):
                os.environ["RUST_TEST_THREADS"] = threads
                gate.run_shard(sharded(3, everything=True), "portable", 1)
        finally:
            gate.nextest = original
            os.environ.pop("GENTS_TEST_BINARIES_PREBUILT", None)
            if saved is None:
                os.environ.pop("RUST_TEST_THREADS", None)
            else:
                os.environ["RUST_TEST_THREADS"] = saved
        threads = [arguments[arguments.index("--test-threads") + 1] for arguments in captured]
        self.assertEqual(threads, [str(gate.SLICE_THREADS), "4"])

    def test_a_shard_job_names_its_slice(self):
        selection = sharded(3, everything=True)
        with self.assertRaises(SystemExit):
            gate.run_shard(selection, "portable", 4)

    def test_no_portable_crate_has_a_doctest(self):
        self.assertEqual(gate.doctests(self.PORTABLE), [])
        for line in ("/// ```", "    //! ```rust", '#[doc = "```"]', "/// ```no_run"):
            self.assertTrue(gate.DOC_FENCE.match(line), line)
        for line in ("/// ```text", "//! ```ignore", "// ```", "let fence = \"```\";"):
            self.assertFalse(gate.DOC_FENCE.match(line), line)

    def test_a_binary_holding_the_build_checkout_path_is_unrelocatable(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "src"
            portable = Path(directory) / "portable"
            portable.write_bytes(b"\0" + str(source / "target/debug/build/x/out").encode() + b"\0")
            pinned = Path(directory) / "pinned"
            pinned.write_bytes(b"\0" + str(source / "crates/gents-pack").encode() + b"\0")
            self.assertEqual(gate.unrelocatable([portable, pinned], source), ["pinned"])


def with_event(event, run):
    saved = os.environ.pop("GATE_EVENT", None)
    if event:
        os.environ["GATE_EVENT"] = event
    try:
        return run()
    finally:
        os.environ.pop("GATE_EVENT", None)
        if saved is not None:
            os.environ["GATE_EVENT"] = saved


class VeraTests(unittest.TestCase):
    def test_each_named_crate_has_the_feature_and_the_tests_its_filter_names(self):
        metadata = gate.workspace_metadata()
        for package, targets in gate.VERA_TESTS.items():
            info = next(entry for entry in metadata["packages"] if entry["name"] == package)
            self.assertIn("vera", info["features"], package)
            for flags, filters in targets.items():
                if flags == ("--lib",):
                    lib_dir = Path(next(target for target in info["targets"] if "lib" in target["kind"])["src_path"]).parent
                    for item in filters:
                        parts = item.strip(":").split("::")
                        module = lib_dir.joinpath(*parts)
                        if module.with_suffix(".rs").is_file() or module.is_dir():
                            continue
                        parent = lib_dir.joinpath(*parts[:-1]) if len(parts) > 1 else lib_dir
                        hosts = [lib_dir / "lib.rs"] if len(parts) == 1 else [parent.with_suffix(".rs"), parent / "mod.rs"]
                        self.assertTrue(
                            any(host.is_file() and re.search(rf"\bmod {re.escape(parts[-1])}\s*\{{", host.read_text())
                                for host in hosts),
                            item,
                        )
                    continue
                self.assertEqual(flags[0], "--test", package)
                test = next(target for target in info["targets"]
                            if "test" in target["kind"] and target["name"] == flags[1])
                sources = "\n".join(path.read_text() for path in Path(test["src_path"]).parent.rglob("*.rs"))
                for item in filters:
                    for module in item.strip(":").split("::"):
                        self.assertRegex(sources, rf"\bmod {module};", item)

    # Crates whose filters name modules that also hold tests the feature does
    # not gate, which the Vera build therefore runs a second time: 54 of
    # gents-store's 94 (35 of 126 test CPU-seconds) and 23 of gents-shared-home's
    # 129 (20 of 2,584) in run 53032168579, over code the feature changes. Only shrinks.
    MIXED_FILTERS = {"gents-store", "gents-shared-home"}

    # Ungated modules intentionally run under `--features vera` because they
    # build or walk the whole CLI command tree, including Vera-only subcommands.
    UNGATED_VERA_FILTERS = {
        "gents-cli": {
            (("--lib",), "cli::args::tests"),
            (("--lib",), "cli::tests"),
            (("--lib",), "commands::docs_bundle::tests"),
        },
    }

    @staticmethod
    def _has_vera_cfg(attrs):
        """Whether an item of a test build is compiled with the feature and not without it."""
        for condition in filter(None, map(gate.cfg_of, attrs)):
            others = set(re.findall(r'feature\s*=\s*"([^"]+)"', condition)) - {"vera"}
            if any(
                gate.cfg_holds(condition, "linux", base | {"vera"}) and not gate.cfg_holds(condition, "linux", base)
                for base in (set(), others)
            ):
                return True
        return False

    @staticmethod
    def _has_test_attr(attrs):
        return any(re.match(r"#\[\s*(?:(?:\w+::)*test|(?:\w+::)*rstest)\b", attr) for attr in attrs)

    @staticmethod
    def _path_attr(attrs):
        for attr in attrs:
            found = re.match(r'#\[\s*path\s*=\s*"([^"]+)"\s*\]$', attr)
            if found:
                return found.group(1)
        return None

    _CHAR_LIT = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])'")
    _RAW_STR = re.compile(r'b?r(#*)"')
    _MOD_DECL = re.compile(r"(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+(\w+)\s*([;{])")
    _FN_DECL = re.compile(
        r'(?:pub(?:\s*\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?'
        r'(?:extern\s+(?:"[^"]*"\s+)?)?fn\s+\w+'
    )
    _IDENT = re.compile(r"\w+")

    @classmethod
    def _skip_rust_literal_or_comment(cls, text, index):
        length = len(text)
        if text.startswith("//", index):
            end = text.find("\n", index)
            return length if end == -1 else end + 1
        if text.startswith("/*", index):
            depth, index = 1, index + 2
            while index < length and depth:
                if text.startswith("/*", index):
                    depth += 1
                    index += 2
                elif text.startswith("*/", index):
                    depth -= 1
                    index += 2
                else:
                    index += 1
            return index
        if text[index] == "'":
            char_lit = cls._CHAR_LIT.match(text, index)
            return char_lit.end() if char_lit else index
        if text[index] == '"':
            index += 1
            while index < length:
                if text[index] == "\\":
                    index += 2
                elif text[index] == '"':
                    return index + 1
                else:
                    index += 1
            return length
        raw = cls._RAW_STR.match(text, index)
        if raw:
            closing = '"' + raw.group(1)
            end = text.find(closing, raw.end())
            return length if end == -1 else end + len(closing)
        return index

    @classmethod
    def _read_balanced(cls, text, start, open_char, close_char):
        depth, index, length = 0, start, len(text)
        while index < length:
            next_index = cls._skip_rust_literal_or_comment(text, index)
            if next_index != index:
                index = next_index
                continue
            ch = text[index]
            if ch == open_char:
                depth += 1
            elif ch == close_char:
                depth -= 1
                if depth == 0:
                    return index + 1
            index += 1
        return length

    @staticmethod
    def _resolve_module_file(parent_file, module_name, placed, is_root):
        if placed:
            candidates = [parent_file.parent / placed, parent_file.with_suffix("") / placed]
        elif is_root or parent_file.name == "mod.rs":
            candidates = [parent_file.parent / f"{module_name}.rs", parent_file.parent / module_name / "mod.rs"]
        else:
            stem = parent_file.with_suffix("")
            candidates = [
                stem / f"{module_name}.rs",
                stem / module_name / "mod.rs",
                parent_file.parent / f"{module_name}.rs",
                parent_file.parent / module_name / "mod.rs",
            ]
        return next((candidate for candidate in candidates if candidate.is_file()), None)

    @classmethod
    def _walk_rust_module(cls, text, file_path, flags, prefix, under_vera, is_root, gated, tested, stray):
        index, length, attrs, has_tests = 0, len(text), [], False
        while index < length:
            if text[index].isspace():
                index += 1
                continue
            if text.startswith("//", index) or text.startswith("/*", index):
                index = cls._skip_rust_literal_or_comment(text, index)
                continue
            if text.startswith("#[", index):
                end = cls._read_balanced(text, index + 1, "[", "]")
                attrs.append(text[index:end])
                index = end
                continue
            if text.startswith("#![", index):
                index = cls._read_balanced(text, index + 2, "[", "]")
                attrs = []
                continue
            mod_match = cls._MOD_DECL.match(text, index)
            if mod_match:
                name, delim = mod_match.group(1), mod_match.group(2)
                mod_vera = cls._has_vera_cfg(attrs)
                child_prefix = f"{prefix}::{name}" if prefix else name
                child_under_vera = under_vera or mod_vera
                placed = cls._path_attr(attrs)
                attrs = []
                if delim == "{":
                    brace_start = mod_match.end() - 1
                    brace_end = cls._read_balanced(text, brace_start, "{", "}")
                    body = text[brace_start + 1:brace_end - 1]
                    child_has_tests = cls._walk_rust_module(
                        body, file_path, flags, child_prefix, child_under_vera, False, gated, tested, stray
                    )
                    index = brace_end
                else:
                    index = mod_match.end()
                    child_file = cls._resolve_module_file(file_path, name, placed, is_root)
                    child_has_tests = False
                    if child_file is not None:
                        child_has_tests = cls._walk_rust_module(
                            child_file.read_text(), child_file, flags, child_prefix, child_under_vera, False,
                            gated, tested, stray,
                        )
                if mod_vera and not under_vera:
                    gated.add((flags, child_prefix))
                    if child_has_tests:
                        tested.add((flags, child_prefix))
                has_tests = has_tests or child_has_tests
                continue
            fn_match = cls._FN_DECL.match(text, index)
            if fn_match:
                if cls._has_test_attr(attrs):
                    if cls._has_vera_cfg(attrs) and not under_vera:
                        stray.append(f"{file_path}: {fn_match.group(0)}")
                        tested.add((flags, prefix))
                    has_tests = True
                attrs = []
                index = fn_match.end()
                continue
            attrs = []
            if text[index] == "{":
                index = cls._read_balanced(text, index, "{", "}")
            elif text[index] in ('"', "'") or cls._RAW_STR.match(text, index):
                next_index = cls._skip_rust_literal_or_comment(text, index)
                index = next_index if next_index != index else index + 1
            elif text[index].isalpha() or text[index] == "_":
                index = cls._IDENT.match(text, index).end()
            else:
                index += 1
        return has_tests

    def test_the_feature_gates_whole_test_modules_and_the_filters_name_each(self):
        metadata = gate.workspace_metadata()
        self.assertLessEqual(self.MIXED_FILTERS, set(gate.VERA_TESTS))
        for package in sorted(gate.VERA_TESTS):
            mixed = package in self.MIXED_FILTERS
            info = next(entry for entry in metadata["packages"] if entry["name"] == package)
            named = {
                (flags, item.strip(":"))
                for flags, filters in gate.VERA_TESTS[package].items()
                for item in filters
            }
            self.assertTrue(named, package)
            allowed_ungated = self.UNGATED_VERA_FILTERS.get(package, set())
            self.assertEqual(allowed_ungated - named, set(), f"{package}: stale UNGATED_VERA_FILTERS entry")
            gated, tested, stray = set(), set(), []
            for target in info["targets"]:
                if "lib" in target["kind"]:
                    flags = ("--lib",)
                elif "test" in target["kind"]:
                    flags = ("--test", target["name"])
                else:
                    continue
                src_path = Path(target["src_path"])
                self._walk_rust_module(
                    src_path.read_text(), src_path, flags, "", False, True, gated, tested, stray
                )
            ungated_named = set() if mixed else {
                (flags, path)
                for flags, path in (named - allowed_ungated)
                if not any(
                    g_flags == flags and (path == g_path or path.startswith(g_path + "::"))
                    for g_flags, g_path in gated
                )
            }
            if mixed:
                self.assertTrue(stray or any(
                    not any(g_flags == flags and (path == g_path or path.startswith(g_path + "::"))
                            for g_flags, g_path in gated)
                    for flags, path in named), f"{package}: no longer mixed; remove it from MIXED_FILTERS")
            else:
                self.assertEqual(stray, [], f"{package}: Vera test outside a module the feature gates")
            self.assertEqual(ungated_named, set(), f"{package}: a filter names a module the feature does not gate")
            # Every crate, mixed or not: a test only the feature compiles runs under some filter.
            uncovered = {
                (flags, path)
                for flags, path in tested
                if not any(
                    n_flags == flags and (path == n_path or path.startswith(n_path + "::"))
                    for n_flags, n_path in named
                )
            }
            self.assertEqual(uncovered, set(), f"{package}: a gated module's tests are in no filter")

    def test_the_groups_holding_the_crates_run_their_vera_tests(self):
        selection = with_event("push", lambda: select(everything=True))
        vera = {entry["job"]: entry["vera"] for entry in selection["matrix"]}
        self.assertEqual(vera.pop("test:store"), "gents-store gents-shared-home")
        self.assertEqual(vera.pop("test:session"), "gents-tools gents-toolcalls")
        self.assertEqual(vera.pop("test:runtime"), "gents")
        self.assertEqual(vera.pop("test:cli"), "gents-cli")
        self.assertEqual(set(vera.values()), {""})

    def test_the_vera_job_runs_the_vera_tests_of_the_archived_crates_and_the_build_runs_none(self):
        for count in (1, 3, 6):
            with self.subTest(count=count):
                selection = with_event("merge_group", lambda count=count: sharded(count, everything=True))
                self.assertEqual(vera_jobs(selection), [VERA_ALONE, VERA_REST])
                self.assertEqual(sorted(VERA_ALONE + VERA_REST), sorted(gate.VERA_TESTS))
                self.assertEqual([(entry["unit"], entry["partition"], entry["partitions"], entry["run"])
                                  for entry in selection["vera"]],
                                 [("vera:portable:1", 1, 2, True), ("vera:portable:2", 2, 2, True)])
                self.assertEqual([entry["runs_on"] for entry in selection["vera"]], [ROLES["portable"]["labels"]] * 2)
                self.assertIn("vera:portable", selection["jobs"])
                self.assertTrue(all("vera" not in entry for entry in selection["archives"]))
                self.assertFalse({entry["unit"] for entry in selection["archives"]}
                                 & {entry["unit"] for entry in selection["vera"]})
                # With slices the build is the one archive entry whose outputs the slices read.
                if count > 1:
                    self.assertEqual([entry["unit"] for entry in selection["archives"]], ["build:portable"])

    def test_a_change_runs_the_vera_jobs_of_the_crates_it_tests(self):
        def jobs(*files, **options):
            return [vera_jobs(sharded(count, *files, **options)) for count in (1, 6)]
        # A draft tests the crate it changes: one job, whichever side the crate is on.
        self.assertEqual(jobs("crates/gents-store/src/graphql.rs", tier="draft"), [[["gents-store"]]] * 2)
        self.assertEqual(jobs("crates/gents-shared-home/src/lib.rs", tier="draft"), [[VERA_ALONE]] * 2)
        self.assertEqual(jobs("crates/gents-cli/src/lib.rs"), [[["gents-cli"]]] * 2)
        self.assertEqual(jobs("crates/gents-tools/src/lib.rs", "crates/gents-cli/src/lib.rs", tier="draft"),
                         [[["gents-tools", "gents-cli"]]] * 2)
        # Ready for review, a store change reaches every crate above it.
        self.assertEqual(jobs("crates/gents-store/src/graphql.rs"), [[VERA_ALONE, VERA_REST]] * 2)
        for files in (("crates/gents-protocol/src/lib.rs",), ("README.md",)):
            draft = sharded(6, *files, tier="draft")
            self.assertEqual(draft["vera"], [])
            self.assertNotIn("vera:portable", draft["jobs"])
        # Without slices the groups' own jobs run them.
        for selection in (select(everything=True), sharded(0, everything=True)):
            self.assertEqual(selection["vera"], [])
            self.assertNotIn("vera:portable", selection["jobs"])
        # The scheduled macOS runs of the portable groups keep theirs, with slices set or not.
        scheduled = sharded(6, everything=True, mirrors=True,
                            only={f"test:{group.name}@macos" for group in gate.GROUPS if group.macos})
        self.assertEqual((scheduled["vera"], scheduled["archives"]), ([], []))
        self.assertIn("gents", [package for entry in scheduled["matrix"] for package in entry["vera"].split()])

    def test_the_partitions_put_shared_home_alone_and_keep_package_order(self):
        self.assertEqual(gate.vera_partitions(list(gate.VERA_TESTS)), [VERA_ALONE, VERA_REST])
        self.assertEqual(gate.vera_partitions(["gents-cli"]), [["gents-cli"]])
        self.assertEqual(gate.vera_partitions(["gents-store", "gents-shared-home"]), [VERA_ALONE, ["gents-store"]])
        self.assertEqual(gate.vera_partitions(["gents-protocol", "gents-store", "gents-cli", "gents-host"]),
                         [["gents-store", "gents-cli"]])
        self.assertEqual(gate.vera_partitions(["gents-protocol"]), [])

    def test_a_pull_request_runs_them_too(self):
        for count in (1, 6):
            pull_request = with_event("pull_request", lambda count=count: sharded(count, everything=True))
            self.assertEqual(vera_jobs(pull_request), vera_jobs(sharded(count, everything=True)))
            self.assertEqual(vera_jobs(pull_request), [VERA_ALONE, VERA_REST])
        selection = with_event("pull_request", lambda: select(everything=True))
        vera = {entry["job"]: entry["vera"] for entry in selection["matrix"]}
        self.assertEqual(vera.pop("test:store"), "gents-store gents-shared-home")
        self.assertEqual(vera.pop("test:session"), "gents-tools gents-toolcalls")
        self.assertEqual(vera.pop("test:runtime"), "gents")
        self.assertEqual(vera.pop("test:cli"), "gents-cli")
        self.assertEqual(set(vera.values()), {""})

    def test_vera_partition_runs_only_vera_tests_against_shared_tree_and_sccache(self):
        selection = sharded(6, everything=True)
        for part, expected_pkgs in ((1, VERA_ALONE), (2, VERA_REST)):
            with self.subTest(partition=part):
                calls = []
                with tempfile.TemporaryDirectory() as directory, \
                        mock.patch.dict(os.environ, {
                            "CARGO_TARGET_DIR": "/cache/runner-a",
                            "RUSTC_WRAPPER": "/usr/local/bin/sccache",
                            "CARGO_INCREMENTAL": "0",
                        }), \
                        mock.patch.object(gate, "ROOT", Path(directory)), \
                        mock.patch.object(gate, "nextest", lambda arguments, calls=calls, **options: calls.append((arguments, options)) or True), \
                        mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls: None)), \
                        mock.patch.object(gate, "results", []), contextlib.redirect_stdout(io.StringIO()):
                    gate.run(selection, f"vera:portable:{part}")
                self.assertEqual(len(calls), 1)
                [(arguments, options)] = calls
                self.assertEqual(arguments[0], "run")
                self.assertEqual(arguments[arguments.index("--target-dir") + 1], "/cache/runner-a")
                self.assertIsNone(options.get("extra_env"))
                self.assertEqual(options["drop_env"], ("CARGO_TARGET_DIR",))
                self.assertEqual(
                    arguments[arguments.index("--features") + 1],
                    ",".join(f"{pkg}/vera" for pkg in expected_pkgs),
                )
                filterset = arguments[arguments.index("-E") + 1]
                for package in expected_pkgs:
                    self.assertIn(gate.vera_package_filterset(package), filterset)
        # Cold Lean contract in a Vera partition overlaps `nextest run --no-run` with lake build.
        events = []

        class ColdLean:
            cached = False

            def wait(self):
                events.append("lean.wait")
                return True

            def stop(self):
                events.append("lean.stop")

        with tempfile.TemporaryDirectory() as directory, \
                mock.patch.object(gate, "ROOT", Path(directory)), \
                mock.patch.object(gate, "nextest", lambda args, **_: events.append(("nextest", args[:2])) or True), \
                mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls: ColdLean())), \
                mock.patch.object(gate, "results", []), contextlib.redirect_stdout(io.StringIO()):
            gate.run(selection, "vera:portable:2")
        self.assertEqual(events, [
            ("nextest", ["run", "--no-run"]),
            "lean.wait",
            ("nextest", ["run", "-p"]),
            "lean.stop",
        ])
        # Single-package selections pass only that package's target flag and feature.
        calls = []
        for package, expected_tail in (
            ("gents-store", ["run", "-p", "gents-store", "--lib", "--features", "gents-store/vera"]),
            ("gents-cli", ["run", "-p", "gents-cli", "--lib", "--test", "integration", "--features", "gents-cli/vera"]),
        ):
            calls.clear()
            with tempfile.TemporaryDirectory() as directory, \
                    mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "/cache/runner-a"}), \
                    mock.patch.object(gate, "ROOT", Path(directory)), \
                    mock.patch.object(gate, "nextest", lambda arguments, calls=calls, **options: calls.append((arguments, options)) or True), \
                    mock.patch.object(gate, "results", []):
                gate.run_vera_tests([package])
            self.assertEqual(len(calls), 1)
            self.assertEqual(calls[0][0][:len(expected_tail)], expected_tail)
            self.assertIsNone(calls[0][1].get("extra_env"))

    def test_a_vera_cli_integration_result_does_not_count_as_a_library_result(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)

            def run(arguments, **_):
                report = root / "target/nextest/ci/junit.xml"
                report.parent.mkdir(parents=True, exist_ok=True)
                report.write_text('<testsuites><testsuite name="gents-cli::integration">'
                                  '<testcase classname="gents-cli::integration" name="a"/>'
                                  '</testsuite></testsuites>')
                return True

            with mock.patch.object(gate, "ROOT", root), mock.patch.object(gate, "nextest", run), \
                    mock.patch.object(gate, "results", []), contextlib.redirect_stdout(io.StringIO()):
                gate.run_vera_tests(["gents-cli"])
                self.assertEqual(gate.results[-1][1], "gents-cli selected zero tests")

    def test_the_archive_build_runs_no_vera_test_and_loads_no_lean_contract(self):
        selection = with_event("push", lambda: sharded(3, everything=True))
        tests = {package: (1, 0) for package in selection["archives"][0]["packages"].split()
                 if package not in gate.NO_TESTS}
        calls = []
        with tempfile.TemporaryDirectory() as directory, \
                mock.patch.dict(os.environ, {"GATE_ARCHIVE_DIR": directory}), \
                mock.patch.object(gate, "ROOT", Path(directory)), \
                mock.patch.object(gate, "nextest", lambda arguments, **_: calls.append(arguments) or True), \
                mock.patch.object(gate, "listed_tests", lambda *_: (tests, [])), \
                mock.patch.object(gate, "doctests", lambda _: []), \
                mock.patch.object(gate.LeanContract, "start", side_effect=AssertionError("loaded the contract")), \
                mock.patch.object(gate, "results", []), contextlib.redirect_stdout(io.StringIO()):
            os.environ.pop("GITHUB_ACTIONS", None)
            gate.run(selection, "build:portable")
        [archive] = calls
        self.assertEqual(archive[0], "archive")
        self.assertNotIn("vera", " ".join(archive))

    def test_the_whole_vera_job_is_one_nextest_build_of_every_partition(self):
        selection = with_event("push", lambda: sharded(3, everything=True))
        calls = []
        with tempfile.TemporaryDirectory() as directory, \
                mock.patch.object(gate, "ROOT", Path(directory)), \
                mock.patch.object(gate, "nextest", lambda arguments, **_: calls.append(arguments) or True), \
                mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls: None)), \
                mock.patch.object(gate, "results", []), contextlib.redirect_stdout(io.StringIO()):
            gate.run(selection, "vera:portable")
            with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
                gate.run(selection, "vera:portable:3")
            gate.run(sharded(3, "README.md"), "vera:portable:1")
        [vera] = calls
        self.assertEqual(vera[:20], [
            "run", "-p", "gents-shared-home", "-p", "gents-store", "-p", "gents-tools", "-p", "gents-toolcalls", "-p", "gents", "-p", "gents-cli",
            "--lib", "--test", "e2e_triggers", "--test", "integration", "--features",
            "gents-shared-home/vera,gents-store/vera,gents-tools/vera,gents-toolcalls/vera,gents/vera,gents-cli/vera",
        ])
        filterset = vera[vera.index("-E") + 1]
        for package in gate.VERA_TESTS:
            self.assertIn(gate.vera_package_filterset(package), filterset)

    def test_they_wait_for_the_lean_contract(self):
        selection = with_event("push", lambda: sharded(3, everything=True))
        for built in (True, False):
            contract = mock.Mock(**{"wait.return_value": built, "cached": True})
            calls = []
            with tempfile.TemporaryDirectory() as directory, \
                    mock.patch.object(gate, "ROOT", Path(directory)), \
                    mock.patch.object(gate, "nextest", lambda arguments, calls=calls, **_: calls.append(arguments[0]) or True), \
                    mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls, contract=contract: contract)), \
                    mock.patch.object(gate, "results", []), contextlib.redirect_stdout(io.StringIO()):
                gate.run(selection, "vera:portable:1")
            self.assertEqual(bool(calls), built)
            self.assertEqual(set(calls), {"run"} if built else set())
            contract.wait.assert_called_once()
            contract.stop.assert_called_once()

    def test_the_per_package_path_runs_them_after_the_package(self):
        selection = with_event("push", lambda: select(everything=True))
        calls = []
        with mock.patch.object(gate, "cargo_test", lambda label, arguments, **options: calls.append(
                (label, arguments, options.get("harness")))):
            gate.run_test(selection, "store")
        self.assertEqual(calls[-1], ("gents-shared-home (vera)", ["-p", "gents-shared-home", "--lib", "--features", "vera"],
                                     list(gate.VERA_TESTS["gents-shared-home"][("--lib",)])))
        self.assertEqual([label for label, _, _ in calls if label.endswith("(vera)")], ["gents-store (vera)", "gents-shared-home (vera)"])
        calls.clear()
        with mock.patch.object(gate, "cargo_test", lambda label, arguments, **options: calls.append(
                (label, arguments, options.get("harness")))):
            gate.run_test(selection, "cli")
        self.assertEqual(calls[-2:], [
            ("gents-cli (vera)", ["-p", "gents-cli", "--lib", "--features", "vera"],
             [*gate.VERA_TESTS["gents-cli"][("--lib",)], "--nocapture"]),
            ("gents-cli (vera)", ["-p", "gents-cli", "--test", "integration", "--features", "vera"],
             ["cli_runtime::cli_home_document_access::vera_tests::", "--nocapture"]),
        ])


ROLES = gate.inventory()["roles"]
HOSTED = re.compile(r"(ubuntu|macos|windows)-[\w.-]+")


def runs_on_values(text):
    """(job, runs-on as written) for every job of a workflow file."""
    for job, body in workflow_jobs(text).items():
        match = re.search(r"^    runs-on:[ \t]*(.*)\n((?:      .*\n)*)", body, flags=re.M)
        if match:
            yield job, " ".join([match.group(1).strip()] + [line.strip() for line in match.group(2).splitlines()])


def labels_of(value):
    """The literal labels a runs-on value can name: list items, `- item` lines
    and the quoted strings inside expressions."""
    value = value.strip()
    # In an expression, a runner is a result of `&&`/`||` or a fromJSON list;
    # other quoted strings are operands of comparisons.
    literals = re.findall(r"(?:&&|\|\|)\s*'([^'\[]*)'", value)
    for literal in re.findall(r"fromJSON\('(\[[^']*\])'\)", value):
        literals += json.loads(literal)
    plain = re.sub(r"\$\{\{.*?\}\}", "", value).strip()
    if plain.startswith(">-"):
        plain = ""
    plain = plain.strip("[]")
    items = [item.strip().strip('"') for item in re.split(r"[,\s-]+\s", " " + plain + " ") if item.strip()]
    return {label for label in literals + items if label}


class RepositoryVariables(unittest.TestCase):
    """The plan a push to main and a pull request make with GENTS_CI_PORTABLE_SHARDS
    set, through the plan step's environment and outputs.

    GitHub reads `vars` when it creates a run: a run created before a variable
    changed plans with the old value, however late its plan job starts."""

    NAMES = ("GATE_EVENT", "GATE_PLAN", "GATE_PORTABLE_SHARDS", "GATE_EVERYTHING", "GATE_ONLY", "GATE_TIER",
             "GITHUB_OUTPUT", "GITHUB_STEP_SUMMARY")

    def planned(self, files=None, **environment):
        saved = {name: os.environ.pop(name, None) for name in self.NAMES}
        os.environ.update({"GATE_PORTABLE_SHARDS": "1", **environment})
        try:
            with tempfile.TemporaryDirectory() as directory:
                listed = None
                if files is not None:
                    listed = Path(directory) / "changed-files.txt"
                    listed.write_text("\n".join(files) + "\n")
                os.environ["GITHUB_OUTPUT"] = str(Path(directory) / "output")
                arguments = type("Arguments", (), {"everything": False, "files": listed and str(listed),
                                                   "base": "HEAD"})()
                with contextlib.redirect_stdout(io.StringIO()):
                    gate.emit(gate.resolve_plan(arguments))
                lines = Path(os.environ["GITHUB_OUTPUT"]).read_text().splitlines()
                return {key: value if key in ("tests", "lean_sources_hash") else json.loads(value)
                        for key, value in (line.split("=", 1) for line in lines)}
        finally:
            for name in self.NAMES:
                os.environ.pop(name, None)
            os.environ.update({name: value for name, value in saved.items() if value is not None})

    def assert_single_build(self, outputs):
        portable = {f"test:{group.name}" for group in gate.GROUPS if group.runner == "portable"}
        self.assertIn("build:portable", outputs["jobs"])
        self.assertNotIn("shard:portable", outputs["jobs"])
        self.assertFalse(portable & set(outputs["jobs"]))
        self.assertFalse(portable & {entry["job"] for entry in outputs["matrix"]["include"]})
        archives = outputs["archives"]["include"]
        self.assertEqual([archive.get("partition") for archive in archives],
                         list(range(1, ROLES["portable"]["partitions"] + 1)))
        for archive in archives:
            self.assertTrue(archive["run"])
        self.assertEqual(outputs["shards"]["include"], [])
        self.assertIn("vera:portable", outputs["jobs"])
        self.assertEqual([entry["packages"].split() for entry in outputs["vera"]["include"]], [VERA_ALONE, VERA_REST])

    def test_the_plan_step_reads_the_repository_variables(self):
        step = CI.split("- name: Select gate jobs", 1)[1].split("\n      - ", 1)[0]
        for line in ("GATE_EVENT: ${{ github.event_name }}",
                     "GATE_PORTABLE_SHARDS: ${{ inputs.portable_shards || vars.GENTS_CI_PORTABLE_SHARDS }}"):
            self.assertIn(line, step)

    def test_build_and_shard_read_the_plan_outputs_gate_writes(self):
        jobs = workflow_jobs(CI)
        for name in ("jobs", "archives", "shards", "vera", "matrix", "plan", "tests", "lint_passes",
                     "lean_sources_hash"):
            self.assertIn(f"{name}: ${{{{ steps.plan.outputs.{name} }}}}", jobs["plan"])
        self.assertIn("contains(fromJSON(needs.plan.outputs.jobs), 'build:portable')", jobs["build"])
        self.assertIn("matrix: ${{ fromJSON(needs.plan.outputs.archives) }}", jobs["build"])
        self.assertIn("contains(fromJSON(needs.plan.outputs.jobs), 'shard:portable')", jobs["shard"])
        self.assertIn("matrix: ${{ fromJSON(needs.plan.outputs.shards) }}", jobs["shard"])
        partition = "${{ matrix.partition && format(':{0}', matrix.partition) || '' }}"
        self.assertIn(f'make gate-run JOB="build:${{{{ matrix.archive }}}}{partition}"', jobs["build"])
        self.assertIn("contains(fromJSON(needs.plan.outputs.jobs), 'vera:portable')", jobs["vera"])
        self.assertIn("matrix: ${{ fromJSON(needs.plan.outputs.vera) }}", jobs["vera"])
        self.assertIn('make gate-run JOB="vera:${{ matrix.archive }}:${{ matrix.partition }}"', jobs["vera"])

    def test_a_push_to_main_builds_once_and_runs_the_slice_there(self):
        outputs = self.planned(GATE_EVENT="push", GATE_EVERYTHING="true", GATE_TIER="full")
        self.assert_single_build(outputs)
        all_pkgs = [pkg for entry in outputs["archives"]["include"] for pkg in entry["packages"].split()]
        self.assertEqual(len(all_pkgs), len(set(all_pkgs)))
        self.assertEqual(set(all_pkgs), set(Shards.PORTABLE))
        self.assertIn(f"test:{gate.NATIVE}", outputs["jobs"])
        self.assertIn(f"test:{gate.MACOS_ONLY}", outputs["jobs"])

    def test_a_pull_request_builds_once_and_runs_the_slice_there(self):
        outputs = self.planned(["crates/gents-store/src/graphql.rs"], GATE_EVENT="pull_request", GATE_TIER="full")
        self.assert_single_build(outputs)
        holders = [entry for entry in outputs["archives"]["include"] if "gents-store" in entry["packages"].split()]
        self.assertEqual(len(holders), 1)

    def test_more_slices_build_once_and_shard(self):
        outputs = self.planned(GATE_EVENT="push", GATE_EVERYTHING="true", GATE_PORTABLE_SHARDS="3")
        self.assertIn("build:portable", outputs["jobs"])
        self.assertIn("shard:portable", outputs["jobs"])
        self.assertEqual(len(outputs["shards"]["include"]), 3)
        self.assertFalse(outputs["archives"]["include"][0]["run"])

    def test_with_the_variables_unset_each_portable_group_is_its_own_job(self):
        outputs = self.planned(GATE_EVENT="push", GATE_EVERYTHING="true", GATE_PORTABLE_SHARDS="0")
        self.assertNotIn("build:portable", outputs["jobs"])
        self.assertIn("test:foundation", outputs["jobs"])


class NativeNextest(unittest.TestCase):
    def test_macos_only_targets_build_in_invocations_that_select_no_other_target(self):
        packages = [package for group in gate.GROUPS if group.runner == "portable" for package in group.packages
                    if gate.macos_only_tests(package)]
        invocations = gate.macos_invocations(packages)
        self.assertEqual(sorted(package for members, _ in invocations for package in members), sorted(packages))
        for members, flags in invocations:
            for package in members:
                self.assertEqual(gate.target_arguments(package) & set(flags), set(gate.macos_only_tests(package)))
        self.assertLess(len(invocations), len(packages))

    def test_the_filterset_names_each_binary_and_filter(self):
        filterset = gate.macos_filterset(["gents", "gents-client-ops"])
        self.assertIn("binary_id(=gents-client-ops)", filterset)
        self.assertIn("test(~committed_job_fixture_artifact_matches_its_source)", filterset)
        self.assertIn("test(~a_skipped_gate_releases_the_bound_workspace)", filterset)
        with mock.patch.object(gate, "macos_only_tests", return_value={("--test", "whole_target"): []}):
            self.assertEqual(gate.macos_filterset(["gents-cli"]), "(binary_id(=gents-cli::whole_target))")
        self.assertEqual(gate.binary_id("gents-client-host", ("--bin", "gents-client-host")),
                         "gents-client-host::bin/gents-client-host")
        self.assertEqual(gate.binary_id("gents", ("--lib",)), "gents")


    def test_the_core_packs_directory_exists_so_its_build_script_stays_fresh(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            unset = {key: value for key, value in os.environ.items()
                     if key not in ("GENTS_CORE_PACKS_DIR", "GITHUB_ACTIONS", "CARGO_TARGET_DIR")}
            with mock.patch.object(gate, "ROOT", root), \
                    mock.patch.dict(os.environ, {**unset, "GENTS_CORE_PACKS_DIR": "/elsewhere"}, clear=True):
                gate.keep_core_packs_fresh()
                self.assertFalse((root / "target/core-packs").exists())
            with mock.patch.object(gate, "ROOT", root), mock.patch.dict(os.environ, unset, clear=True):
                gate.keep_core_packs_fresh()
                gate.keep_core_packs_fresh()
                self.assertNotIn("GENTS_CORE_PACKS_DIR", os.environ)
            self.assertTrue((root / "target/core-packs").is_dir())
            target = root / "kept-target"
            ci = {**unset, "GITHUB_ACTIONS": "true", "CARGO_TARGET_DIR": str(target)}
            with mock.patch.object(gate, "ROOT", root), mock.patch.dict(os.environ, ci, clear=True):
                gate.keep_core_packs_fresh()
                self.assertEqual(os.environ["GENTS_CORE_PACKS_DIR"], str(target / "core-packs-none"))
            self.assertTrue((target / "core-packs-none").is_dir())

    def test_a_crate_or_macos_target_that_ran_no_test_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)

            def run(arguments, **_):
                report = root / "target/nextest/ci/junit.xml"
                report.parent.mkdir(parents=True, exist_ok=True)
                report.write_text('<testsuites><testsuite name="gents-service">'
                                  '<testcase classname="gents-service::native_service" name="a"/>'
                                  '</testsuite></testsuites>')
                return True

            with mock.patch.object(gate, "ROOT", root), mock.patch.object(gate, "nextest", run), \
                    mock.patch.object(gate, "results", []), contextlib.redirect_stdout(io.StringIO()):
                gate.native_tests("native", ["gents-service", "gents-fixture-host"], [], None,
                                  {"gents-service", "gents-fixture-host"})
                self.assertEqual(gate.results[-1][1], "gents-fixture-host selected zero tests")

    def test_run_native_unifies_macos_only_build_and_overlaps_cold_lean_contract(self):
        events = []

        class FakeLean:
            def __init__(self, cached):
                self.cached = cached

            def wait(self):
                events.append("lean.wait")
                return True

            def stop(self):
                events.append("lean.stop")

        def record_nextest(args, label=None, **_):
            events.append(("nextest", label, list(args)))
            return True

        sh_calls = []
        entry = next(e for e in select(everything=True)["matrix"] if e["job"] == f"test:{gate.MACOS_ONLY}")
        # Cold Lean contract: nextest --no-run runs beside lake build, then lean.wait, then nextest run;
        # no separate `cargo build` pass is invoked, and `--test protocol` builds gents-media-host.
        with mock.patch.object(gate.sys, "platform", "darwin"), \
                mock.patch.dict(os.environ, {"PROFILE": "ci-native", "GITHUB_ACTIONS": "", "CARGO_TARGET_DIR": ""}), \
                mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls: FakeLean(cached=False))), \
                mock.patch.object(gate, "nextest", record_nextest), \
                mock.patch.object(gate, "sh", lambda cmd, **_: sh_calls.append(cmd) or True):
            gate.run_native(entry, [])
        self.assertEqual(sh_calls, [])
        self.assertEqual(len(events), 4, events)
        self.assertEqual(events[0][0], "nextest")
        self.assertEqual(events[0][2][:2], ["run", "--no-run"])
        self.assertIn("--test", events[0][2])
        self.assertIn("integration", events[0][2])
        self.assertIn("protocol", events[0][2])
        self.assertEqual(events[1], "lean.wait")
        self.assertEqual(events[2][0], "nextest")
        self.assertEqual(events[2][2][0], "run")
        self.assertNotIn("--no-run", events[2][2])
        self.assertEqual(events[3], "lean.stop")
        # Warm cached Lean contract: skips the extra `--no-run` Cargo invocation.
        events.clear()
        with mock.patch.object(gate.sys, "platform", "darwin"), \
                mock.patch.dict(os.environ, {"PROFILE": "ci-native", "GITHUB_ACTIONS": "", "CARGO_TARGET_DIR": ""}), \
                mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls: FakeLean(cached=True))), \
                mock.patch.object(gate, "nextest", record_nextest), \
                mock.patch.object(gate, "sh", lambda cmd, **_: sh_calls.append(cmd) or True):
            gate.run_native(entry, [])
        self.assertEqual(events[0], "lean.wait")
        self.assertEqual(events[1][0], "nextest")
        self.assertNotIn("--no-run", events[1][2])
        self.assertEqual(events[2], "lean.stop")
        # Build failure in `test:native` stops the background Lean build without running tests.
        events.clear()
        native_entry = next(e for e in select(everything=True)["matrix"] if e["job"] == "test:native")
        with mock.patch.object(gate.sys, "platform", "darwin"), \
                mock.patch.dict(os.environ, {"PROFILE": "ci-native", "CARGO_TARGET_DIR": ""}), \
                mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls: FakeLean(cached=False))), \
                mock.patch.object(gate, "nextest", lambda args, label=None, **_: events.append(("nextest", args[:2])) or False):
            gate.run_native(native_entry, native_entry["packages"].split())
        self.assertEqual(events, [("nextest", ["run", "--no-run"]), "lean.stop"])


class Runners(unittest.TestCase):
    """Jobs choose runners by role labels from .github/ci-runners.json, never by host."""

    def test_a_fork_never_resolves_to_a_self_hosted_runner(self):
        for role in ROLES:
            value = gate.runner(role, fork=True, fallback=False)
            self.assertIsInstance(value, str, role)
            self.assertRegex(value, HOSTED, role)

    def test_linux_lint_stays_on_linux_when_portable_runners_are_unavailable(self):
        with mock.patch.dict(os.environ, {"GATE_FALLBACK": "hosted"}):
            selection = select("crates/gents-loop/src/lib.rs")
        self.assertIn("lint", selection["jobs"])
        for key in ("labels", "jobs", "target", "cache"):
            self.assertEqual(ROLES["linux_lint"][key], ROLES["portable"][key])
        self.assertEqual(selection["runs_on"]["linux_lint"], ROLES["portable"]["labels"])
        self.assertEqual(selection["runs_on"]["portable"], ROLES["macos"]["labels"])
        self.assertIn('test "${RUNNER_OS}" = Linux', workflow_jobs(CI)["lint"])

    def test_fallback_moves_the_shared_roles_off_our_linux_pool(self):
        self.assertEqual(gate.runner("linux", fork=False, fallback=True), "ubuntu-latest")
        self.assertEqual(gate.runner("browser", fork=False, fallback=True), "ubuntu-latest")

    def test_a_role_whose_pool_is_hosted_runs_hosted(self):
        for role, entry in ROLES.items():
            if entry.get("pool") == "hosted":
                self.assertEqual(gate.runner(role, fork=False, fallback=False), entry["hosted"], role)
            else:
                self.assertNotIn("pool", entry, role)
                self.assertEqual(gate.runner(role, fork=False, fallback=False), entry["labels"], role)
        self.assertEqual(gate.runner("portable", fork=False, fallback=True), ROLES["macos"]["labels"])
        self.assertEqual(gate.runner("cli", fork=False, fallback=True), ROLES["cli"]["labels"])

    def test_every_role_is_self_hosted_capability_labels(self):
        for role, entry in ROLES.items():
            labels = entry["labels"]
            self.assertEqual(labels[0], "self-hosted", role)
            self.assertIn(labels[1], ("Linux", "macOS"), role)
            self.assertIn(labels[2], ("X64", "ARM64"), role)
            self.assertTrue(all(label.startswith("ci-") for label in labels[3:]), role)
            fallback = entry.get("fallback")
            if fallback:
                self.assertTrue(fallback in ROLES or HOSTED.fullmatch(fallback), role)

    def test_every_building_role_names_its_host_cache(self):
        # A role whose jobs build Rust shares one host sccache server per
        # host; the setup step reaches it through the supervisor named here.
        for role, entry in ROLES.items():
            if "target" not in entry:
                continue
            with self.subTest(role=role):
                key = "systemd_unit" if entry["labels"][1] == "Linux" else "launchd_label"
                self.assertEqual(set(entry.get("cache", {})), {key})
                self.assertTrue(entry["cache"][key])

    def test_the_plan_routes_every_job_and_group(self):
        selection = select(everything=True)
        self.assertEqual(set(selection["runs_on"]), set(gate.WORKFLOW_ROLES))
        for entry in selection["matrix"]:
            self.assertEqual(entry["runs_on"][:len(gate.runner(entry["role"]))], gate.runner(entry["role"]),
                             entry["job"])
        jobs = workflow_jobs(CI)
        for job, value in runs_on_values(CI):
            with self.subTest(job=job):
                routed = re.findall(r"fromJSON\(needs\.plan\.outputs\.plan\)\.runs_on\.([\w-]+)", value)
                self.assertTrue(routed or "matrix.runs_on" in value or job == "plan", value)
                self.assertLessEqual(set(routed), set(gate.WORKFLOW_ROLES))
                if job not in ("plan", "gate"):
                    self.assertRegex(jobs[job], r"needs: (plan|\[plan)")

    def test_literal_linux_labels_are_the_linux_role(self):
        for path in sorted((gate.ROOT / ".github/workflows").glob("*.yml")):
            for job, value in runs_on_values(path.read_text()):
                for literal in re.findall(r"fromJSON\('(\[[^']*\])'\)", value):
                    self.assertIn(json.loads(literal), [ROLES["linux"]["labels"], gate.shared(ROLES["linux"]["labels"])],
                                  f"{path.name} {job}")

    def test_no_workflow_selects_a_runner_by_host(self):
        vocabulary = {"self-hosted", gate.reserve_label()} | {label for entry in ROLES.values()
                                                               for label in entry["labels"]}
        role_sets = [labels for entry in ROLES.values() for labels in (entry["labels"], gate.shared(entry["labels"]))]
        for path in sorted((gate.ROOT / ".github/workflows").glob("*.yml")):
            text = path.read_text()
            self.assertNotRegex(text, r"runner\.name\s*(==|!=)", path.name)
            for job, value in runs_on_values(text):
                with self.subTest(workflow=path.name, job=job):
                    labels = labels_of(value)
                    named = {label for label in labels if not HOSTED.fullmatch(label)}
                    self.assertLessEqual(named, vocabulary | {"plan", "runs_on"}, value)
                    if "${{" not in value and "self-hosted" in labels:
                        self.assertIn(sorted(labels), [sorted(labels) for labels in role_sets], value)

    def test_a_literal_runner_is_the_role_its_rust_runner_names(self):
        # The role sets the kept tree's cap and the host compiler cache, so it
        # must be the role whose runners the job lands on.
        for path in sorted((gate.ROOT / ".github/workflows").glob("*.yml")):
            text = path.read_text()
            jobs = workflow_jobs(text) if "\njobs:\n" in text else {}
            for job, value in runs_on_values(text):
                roles = set(re.findall(r"uses: \./\.github/actions/rust-runner\n\s+with:\n(?:\s+[\w-]+: .*\n)*?"
                                       r"\s+role: ([\w-]+)\n", jobs[job]))
                if "${{" in value or not roles:
                    continue
                with self.subTest(workflow=path.name, job=job):
                    self.assertEqual(len(roles), 1, roles)
                    role = ROLES[roles.pop()]["labels"]
                    self.assertIn(sorted(labels_of(value)), [sorted(role), sorted(gate.shared(role))], value)

    def test_actionlint_knows_exactly_the_inventory_labels(self):
        config = (gate.ROOT / ".github/actionlint.yaml").read_text()
        listed = set(re.findall(r"^    - (\S+)$", config.split("paths:")[0], flags=re.M))
        self.assertEqual(listed, ({label for entry in ROLES.values() for label in entry["labels"]} - {"self-hosted"})
                         | {gate.reserve_label()})

    def test_a_pull_request_stays_off_the_merge_queues_reserved_runners(self):
        label = gate.reserve_label()
        group = ROLES["portable"]["host_groups"][0]
        pull = gate.placement("portable", fork=False, fallback=False, host_group=group, event="pull_request")
        self.assertEqual(pull["runs_on"], [*ROLES["portable"]["labels"], label, group])
        for event in ("merge_group", "schedule", "workflow_dispatch"):
            self.assertEqual(gate.runner("macos", fork=False, fallback=False, event=event), ROLES["macos"]["labels"])
        self.assertEqual(gate.runner("macos", fork=True, fallback=False, event="pull_request"), ROLES["macos"]["hosted"])
        self.assertEqual(gate.runner("linux", fork=False, fallback=True, event="pull_request"), "ubuntu-latest")
        self.assertEqual(gate.runner("portable", fork=False, fallback=True, event="pull_request"),
                         [*ROLES["macos"]["labels"], label])
        with mock.patch.dict(os.environ, {"GATE_EVENT": "pull_request"}):
            selection = select(everything=True)
        self.assertTrue(all(label in entry["runs_on"]
                            for entry in selection["matrix"] + selection["archives"] + selection["lint_variants"]))
        self.assertTrue(all(label in labels for labels in selection["runs_on"].values() if isinstance(labels, list)))

    def test_the_plan_job_routes_a_pull_request_as_the_plan_does(self):
        plan = workflow_jobs(CI)["plan"]
        literals = [json.loads(literal) for literal in re.findall(r"fromJSON\('(\[[^']*\])'\)", plan)]
        self.assertEqual(literals, [gate.shared(ROLES["linux"]["labels"]), ROLES["linux"]["labels"]])
        self.assertIn("github.event_name == 'pull_request' && fromJSON", plan)


class Reservation(unittest.TestCase):
    """The merge queue's reserve: which runners keep only the roles' labels."""

    @staticmethod
    def fleet(*runners):
        return [{"name": name, "labels": [{"name": label} for label in labels]} for name, labels in runners]

    PORTABLE = ["self-hosted", "Linux", "X64", "ci-portable"]
    MACOS = ["self-hosted", "macOS", "ARM64", "ci-macos", "ci-desktop"]

    def test_the_reserve_spreads_over_host_groups_and_spares_multi_role_runners(self):
        runners = self.fleet(
            ("p-a1", [*self.PORTABLE, "ci-portable-a"]), ("p-a2", [*self.PORTABLE, "ci-portable-a"]),
            ("p-a3", [*self.PORTABLE, "ci-portable-a"]), ("p-b1", [*self.PORTABLE, "ci-portable-b"]),
            ("p-b2", [*self.PORTABLE, "ci-portable-b"]), ("p-b3", [*self.PORTABLE, "ci-portable-b"]),
            ("p-c1", [*self.PORTABLE, "ci-portable-c"]), ("p-c2", [*self.PORTABLE, "ci-portable-c"]),
            ("m1", [*self.MACOS, "ci-runtime", "ci-cli"]), ("m2", [*self.MACOS, "ci-cli"]), ("m3", self.MACOS),
            ("l1", ["self-hosted", "Linux", "X64", "ci-linux"]))
        reserved, unreserved = gate.reservation(runners, {"portable": 2, "desktop": 1})
        self.assertEqual(reserved, ["m3", "p-a3", "p-b3"])
        self.assertEqual(set(reserved) | set(unreserved), {runner["name"] for runner in runners})
        self.assertFalse(set(reserved) & set(unreserved))

    def test_a_role_keeps_a_runner_for_pull_requests(self):
        runners = self.fleet(("m1", self.MACOS), ("m2", self.MACOS))
        reserved, unreserved = gate.reservation(runners, {"desktop": 1})
        self.assertEqual((len(reserved), len(unreserved)), (1, 1))
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            gate.reservation(runners, {"desktop": 2})

    def test_the_inventory_reserves_only_known_roles(self):
        reserve = gate.inventory()["reserve"]
        self.assertTrue(reserve["label"].startswith("ci-"))
        self.assertLessEqual(set(reserve["roles"]), set(ROLES))
        self.assertFalse(any(reserve["label"] in entry["labels"] for entry in ROLES.values()))


class HostGroups(unittest.TestCase):
    GROUPS = ROLES["portable"]["host_groups"]

    def test_portable_jobs_split_across_the_host_groups(self):
        selection = select(everything=True)
        portable = [entry for entry in selection["matrix"] if entry["role"] == "portable"]
        placed = {entry["runs_on"][-1] for entry in portable}
        self.assertEqual(placed, set(self.GROUPS))
        load = {group: sum(entry["timeout"] for entry in portable if entry["runs_on"][-1] == group)
                for group in self.GROUPS}
        self.assertLessEqual(max(load.values()) - min(load.values()), max(entry["timeout"] for entry in portable))
        for entry in portable:
            self.assertEqual(entry["runs_on"], [*ROLES["portable"]["labels"], entry["runs_on"][-1]])

    def test_slices_take_any_portable_runner(self):
        shards = sharded(4, everything=True)["shards"]
        self.assertEqual([shard["runs_on"] for shard in shards], [ROLES["portable"]["labels"]] * 4)
        pull = with_event("pull_request", lambda: sharded(4, everything=True))["shards"]
        self.assertEqual([shard["runs_on"] for shard in pull],
                         [[*ROLES["portable"]["labels"], gate.reserve_label()]] * 4)

    def test_partitions_take_any_portable_runner(self):
        archives = sharded(1, everything=True)["archives"]
        self.assertTrue(all(archive["runs_on"] == ROLES["portable"]["labels"] for archive in archives))
        # On the hosted fallback one build takes the fallback's labels.
        with mock.patch.dict(os.environ, {"GATE_FALLBACK": "hosted"}):
            [archive] = sharded(1, everything=True)["archives"]
            self.assertNotIn("partition", archive)

    def test_a_runner_takes_its_roles_compile_and_test_parallelism(self):
        jobs = ROLES["portable"]["jobs"]
        here = gate.placement("portable", fork=False, fallback=False, host_group=self.GROUPS[1])
        self.assertEqual((here["build_jobs"], here["test_threads"]), (str(jobs["build"]), str(jobs["test"])))
        self.assertEqual(gate.placement("macos", fork=False, fallback=False)["build_jobs"], "")
        with self.assertRaises(SystemExit):
            gate.placement("macos", fork=False, fallback=False, host_group=self.GROUPS[0])

    def test_forks_and_fallbacks_never_take_a_host_group(self):
        fork = gate.placement("portable", fork=True, fallback=False, host_group=self.GROUPS[0])
        self.assertEqual(fork["runs_on"], ROLES["portable"].get("hosted", gate.HOSTED_LINUX))
        self.assertEqual(fork["build_jobs"], "")
        self.assertEqual(gate.host_groups("portable", fork=True, fallback=False), [])
        fallback = gate.placement("portable", fork=False, fallback=True, host_group=self.GROUPS[0])
        self.assertNotIn(self.GROUPS[0], fallback["runs_on"])

    def test_host_groups_are_labels_only_their_role_uses(self):
        for role, entry in ROLES.items():
            for group in entry.get("host_groups", []):
                self.assertTrue(group.startswith(entry["labels"][-1] + "-"), (role, group))
                self.assertFalse(any(group in other["labels"] for other in ROLES.values()), group)


class SystemPreflight(unittest.TestCase):
    def test_a_linux_host_missing_a_library_names_its_package(self):
        saved = list(gate.results)
        try:
            with contextlib.redirect_stdout(io.StringIO()) as output:
                self.assertFalse(gate.system_preflight("linux", lambda name: name != "alsa"))
            self.assertIn("libasound2-dev", output.getvalue())
            self.assertNotIn("libgtk-3-dev", output.getvalue())
            self.assertTrue(gate.system_preflight("linux", lambda name: True))
            self.assertTrue(gate.system_preflight("darwin", lambda name: False))
        finally:
            gate.results[:] = saved

    def test_the_build_and_the_test_jobs_check_first(self):
        source = Path(gate.__file__).read_text()
        for function in ("run_test", "build_and_run", "run_lint", "run_lint_variants"):
            body = source.split(f"def {function}(", 1)[1].split("\ndef ", 1)[0]
            self.assertIn("system_preflight()", body, function)


class MacosOnlyTests(unittest.TestCase):
    def test_cfg_predicates_evaluate_per_platform(self):
        cases = {
            'target_os = "macos"': (True, False),
            'any(target_os = "linux", target_os = "macos")': (True, True),
            'all(unix, not(target_os = "macos"))': (False, True),
            'all(target_os = "macos", feature = "editor-e2e")': (False, False),
            'target_vendor = "apple"': (True, False),
            "test": (True, True),
            "windows": (False, False),
        }
        for expression, expected in cases.items():
            with self.subTest(expression=expression):
                self.assertEqual((gate.cfg_holds(expression, "macos", set()), gate.cfg_holds(expression, "linux", set())),
                                 expected)
        self.assertTrue(gate.cfg_holds('feature = "x"', "linux", {"x"}))

    def test_the_walk_finds_gated_tests_modules_and_files(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "src/nested").mkdir(parents=True)
            (root / "src/lib.rs").write_text(
                '#[cfg(target_os = "macos")]\nmod sandbox;\nmod nested;\n'
                '#[cfg(all(target_os = "macos", feature = "off"))]\nmod featured;\n'
                '#[cfg(test)]\nmod tests {\n    #[test]\n    #[cfg(target_os = "macos")]\n'
                '    fn only_here() {}\n    #[cfg(any(target_os = "linux", target_os = "macos"))]\n'
                '    #[test]\n    fn both() {}\n}\n')
            (root / "src/nested/mod.rs").write_text('#[cfg(\n    target_os = "macos"\n)]\n#[tokio::test]\n'
                                                     'async fn multi_line() {}\nmod deeper;\n')
            (root / "src/nested/deeper.rs").write_text('#![cfg(target_os = "macos")]\n#[test]\nfn inside() {}\n')
            filters = set()
            gate.walk_module(root / "src/lib.rs", True, set(), filters, set())
            self.assertEqual(filters, {"sandbox::", "only_here", "multi_line", "deeper::"})
            (root / "tests").mkdir()
            (root / "tests/sandbox.rs").write_text('#![cfg(target_os = "macos")]\n#[test]\nfn a() {}\n')
            whole = set()
            gate.walk_module(root / "tests/sandbox.rs", True, set(), whole, set())
            self.assertEqual(whole, {""})

    def test_the_repository_gated_tests_are_found(self):
        # `plugin_build_sandbox` runs under macOS Seatbelt and Linux Landlock: not macOS-only.
        self.assertNotIn(("--test", "plugin_build_sandbox"), gate.macos_only_tests("gents-cli"))
        self.assertIn("committed_job_fixture_artifact_matches_its_source",
                      gate.macos_only_tests("gents-client-ops")[("--lib",)])
        self.assertIn("a_skipped_gate_releases_the_bound_workspace", gate.macos_only_tests("gents")[("--lib",)])
        # Compiled on both platforms, or on neither with the gate's features: not macOS-only.
        self.assertEqual(gate.macos_only_tests("gents-host"), {})
        self.assertNotIn("editor_store_installed::",
                         gate.macos_only_tests("gents-client-host")[("--test", "integration")])
        native = next(entry for entry in select(everything=True)["matrix"] if entry["job"] == f"test:{gate.MACOS_ONLY}")
        portable = {package for group in gate.GROUPS if group.runner == "portable" for package in group.packages}
        self.assertEqual(set(native["macos_tests"]), {package for package in portable if gate.macos_only_tests(package)})


class Verdict(unittest.TestCase):
    """The `gate` job: `needs` as GitHub passes it, for the plans each event makes."""

    def needs(self, selection, **results):
        names = set(gate.ALWAYS) | set(gate.WORKFLOW_JOBS.values()) | set(gate.MATRIX_JOBS)
        selected = {gate.workflow_job(job) for job in selection["jobs"]}
        needs = {name: {"result": "success" if name in selected or name in gate.ALWAYS else "skipped",
                        "outputs": {}} for name in names}
        needs["plan"]["outputs"] = {"plan": json.dumps(selection)}
        for name, result in results.items():
            needs[name.replace("_", "-")]["result"] = result
        return needs

    def test_the_gate_needs_every_job_it_judges(self):
        listed = re.search(r"^  gate:\n(?:    .*\n)*?    needs:\n((?:      - \S+\n)+)", CI, flags=re.M)
        self.assertIsNotNone(listed)
        needs = set(re.findall(r"- (\S+)", listed.group(1)))
        self.assertEqual(needs, set(gate.ALWAYS) | set(gate.WORKFLOW_JOBS.values()) | set(gate.MATRIX_JOBS))
        self.assertEqual(set(workflow_jobs(CI)) - {"gate"}, needs)
        self.assertEqual(gate.verdict({name: {"result": "success"} for name in needs - {"lint"}}),
                         ["lint: missing from the gate job's needs", "plan: produced no plan"])

    def test_verdict_runs_from_a_checkout_of_scripts_ci_alone(self):
        # The gate job's sparse checkout; it also holds the TLA+ runner, which
        # verdict must not need.
        with tempfile.TemporaryDirectory() as directory:
            sparse = Path(directory) / "scripts/ci"
            sparse.parent.mkdir()
            shutil.copytree(gate.ROOT / "scripts/ci", sparse, ignore=shutil.ignore_patterns("__pycache__"))
            needs = self.needs(select("crates/gents-cli/src/lib.rs"))
            result = subprocess.run([sys.executable, str(sparse / "gate.py"), "verdict"], capture_output=True,
                                    text=True, env={**os.environ, "NEEDS": json.dumps(needs), "GATE_FORK": "false"},
                                    timeout=60)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_every_event_passes_when_its_jobs_pass(self):
        plans = {
            "docs only": select("README.md", "AGENTS.md"),
            "workflow only": select(".github/workflows/core-packs.yml"),
            "one crate": select("crates/gents-cli/src/lib.rs"),
            "draft": select("crates/gents-store/src/graphql.rs", tier="draft"),
            "frontend": select("packages/gents-desktop-ui/src/index.ts"),
            "everything (push, merge queue, dispatch)": select(everything=True),
            "everything, sharded": sharded(4, everything=True),
            "everything, partitioned": sharded(1, everything=True),
            "draft, sharded": sharded(4, "crates/gents-store/src/graphql.rs", tier="draft"),
            "compile only, sharded": sharded(4, "crates/gents-core-packs/src/lib.rs", tier="draft"),
        }
        for event, selection in plans.items():
            self.assertEqual(gate.verdict(self.needs(selection)), [], event)

    def test_a_selected_job_that_was_skipped_fails(self):
        selection = select("crates/gents-cli/src/lib.rs")
        for job in ("lint", "lint-variants", "test", "fmt", "contract"):
            problems = gate.verdict(self.needs(selection, **{job.replace("-", "_"): "skipped"}))
            self.assertEqual(len(problems), 1, job)
            self.assertIn(f"{job}: the plan selected", problems[0])

    def test_a_selected_build_or_shard_that_was_skipped_fails(self):
        selection = sharded(4, everything=True)
        self.assertEqual(gate.verdict(self.needs(selection)), [])
        for job in ("build", "shard", "vera"):
            problems = gate.verdict(self.needs(selection, **{job: "skipped"}))
            self.assertEqual(problems, [f"{job}: the plan selected {job}:portable but it was skipped"], job)
        self.assertEqual(gate.verdict(self.needs(selection, shard="failure")), ["shard: failure"])
        self.assertEqual(gate.verdict(self.needs(selection, vera="failure")), ["vera: failure"])
        self.assertEqual(gate.verdict(self.needs(sharded(4, "crates/gents-protocol/src/lib.rs", tier="draft"),
                                                 vera="skipped")), [])

    def test_a_job_the_plan_left_out_may_be_skipped_but_not_fail(self):
        selection = select("README.md")
        self.assertEqual(gate.verdict(self.needs(selection, lint="skipped")), [])
        self.assertEqual(gate.verdict(self.needs(selection, desktop_ui="failure")), ["desktop-ui: failure"])

    def test_failed_or_cancelled_jobs_fail(self):
        selection = select(everything=True)
        for result in ("failure", "cancelled"):
            self.assertEqual(gate.verdict(self.needs(selection, test=result)), [f"test: {result}"])
            self.assertEqual(gate.verdict(self.needs(selection, repository_guard=result)),
                             [f"repository-guard: {result}"])

    def test_jobs_every_event_runs_must_succeed(self):
        selection = select("README.md")
        for name in gate.ALWAYS[1:]:
            problems = gate.verdict(self.needs(selection, **{name.replace("-", "_"): "skipped"}))
            self.assertEqual(problems, [f"{name}: runs on every event but was skipped"])

    def test_a_fork_is_told_why_its_selected_jobs_were_skipped(self):
        selection = select("crates/gents-cli/src/lib.rs")
        needs = self.needs(selection, lint="skipped", contract="skipped", test="skipped")
        problems = gate.verdict(needs, fork=True)
        self.assertEqual(len(problems), 3)
        self.assertTrue(all("comes from a fork" in problem for problem in problems))
        self.assertEqual(gate.verdict(self.needs(select("README.md")), fork=True), [])

    def test_no_plan_fails(self):
        needs = self.needs(select("README.md"), plan="failure")
        needs["plan"]["outputs"] = {}
        self.assertEqual(gate.verdict(needs), ["plan: failure"])


class Guards(unittest.TestCase):
    def run_fake(self, script, **options):
        with tempfile.TemporaryDirectory() as directory:
            fake = Path(directory) / "cargo"
            fake.write_text("#!/bin/sh\n" + script)
            fake.chmod(fake.stat().st_mode | stat.S_IXUSR)
            path = os.environ["PATH"]
            os.environ["PATH"] = directory + os.pathsep + path
            gate.results.clear()
            try:
                return gate.cargo_test("fake", ["-p", "fake"], **options), gate.results[-1][1]
            finally:
                os.environ["PATH"] = path

    def test_passing_tests_pass(self):
        ok, verdict = self.run_fake(
            "echo '     Running unittests src/lib.rs'\necho 'test a ... ok'\n"
            "echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'\n")
        self.assertTrue(ok, verdict)

    def test_a_run_that_selects_zero_tests_fails(self):
        ok, verdict = self.run_fake(
            "echo 'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 12 filtered out'\n")
        self.assertFalse(ok)
        self.assertEqual(verdict, "selected zero tests")

    def test_a_stale_no_tests_entry_fails(self):
        ok, verdict = self.run_fake(
            "echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'\n",
            expect_tests=False)
        self.assertFalse(ok)
        self.assertIn("NO_TESTS", verdict)

    def test_a_failing_run_fails(self):
        ok, verdict = self.run_fake(
            "echo 'test result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out'\nexit 101\n")
        self.assertFalse(ok)
        self.assertEqual(verdict, "exit 101")

    def test_a_hung_test_is_killed_and_named(self):
        timeout, gate.TEST_TIMEOUT = gate.TEST_TIMEOUT, 2
        try:
            ok, verdict = self.run_fake(
                "echo '     Running unittests src/lib.rs'\necho 'test fine ... ok'\n"
                "echo 'test stuck has been running for over 60 seconds'\nsleep 600\n")
        finally:
            gate.TEST_TIMEOUT = timeout
        self.assertFalse(ok)
        self.assertIn("stuck", verdict)
        self.assertNotIn("fine", verdict)


def tlc_message(code, kind, body):
    return f"@!@!@STARTMSG {code}:{kind} @!@!@\n{body}\n@!@!@ENDMSG {code} @!@!@\n"


class TlaSelection(unittest.TestCase):
    """The planner picks TLA+ specs by the crates and Lean owners their headers name."""

    def test_a_crate_change_selects_the_specs_that_name_it(self):
        tla = select("crates/gents-desktop-core/src/lib.rs")["contract"]["tla"]
        self.assertIn("RuntimeConnectionTransport", tla)
        self.assertNotIn("ClientSubmissionContention", tla)
        for name in tla:
            self.assertIn("gents-desktop-core", gate.tla_check.spec_header(gate.tla_check.specs()[name])[1])

    def test_a_lean_change_selects_the_specs_that_name_its_owner(self):
        selection = select("crates/gents/proofs/Proofs/Store/TransactionReplay.lean")
        self.assertIn("ClientSubmissionContention", selection["contract"]["tla"])
        self.assertNotIn("PackUxWatch", selection["contract"]["tla"])

    def test_a_generated_decision_selects_the_specs_that_import_it(self):
        importers = {name for name, node in gate.tla_check.graph().items()
                     if "LeanDecision_TransactionReplay" in node["generated"]}
        self.assertTrue(importers)
        tla = select("crates/gents/proofs/tla/generated/LeanDecision_TransactionReplay.tla")["contract"]["tla"]
        self.assertEqual(set(tla), importers)

    def test_a_generated_trace_selects_its_spec_and_desktop_conformance(self):
        contract = select("crates/gents/proofs/tla/generated/traces/MCClientSubmissionContentionNoPayload.json")["contract"]
        self.assertEqual(contract["tla"], ["ClientSubmissionContention"])
        self.assertTrue(contract["ts_lean"])

    def test_a_config_selects_its_spec_and_the_runner_selects_every_spec(self):
        # A header-bound config (no `MC*.tla` of its name) and one whose module
        # exists both select the spec they check.
        self.assertEqual(select("crates/gents/proofs/tla/MCPackUxWatchTransient.cfg")["contract"]["tla"],
                         ["PackUxWatch"])
        self.assertEqual(select("crates/gents/proofs/tla/MCMemoryAliasMerge.cfg")["contract"]["tla"],
                         ["MemoryAliasMerge"])
        everything = sorted(gate.tla_check.specs())
        self.assertEqual(select("crates/gents/proofs/tla/scripts/tla_check.py")["contract"]["tla"], everything)
        self.assertEqual(select("Makefile")["contract"]["tla"], everything)
        self.assertEqual(select("Cargo.lock")["contract"]["tla"], [])

    def test_selection_follows_the_header_not_the_file_name(self):
        nodes = {"A": {"path": Path("A.tla"), "lean": ["X.decide"], "crates": ["gents-p2p"], "configs": [],
                       "generated": []},
                 "B": {"path": Path("B.tla"), "lean": [], "crates": ["gents-store"], "configs": [],
                       "generated": ["LeanDecision_X"]}}
        owner = lambda path: gate.crate_of(path, MEMBERS)  # noqa: E731
        check = gate.tla_check
        self.assertEqual(check.select(["crates/gents-p2p/src/lib.rs"], nodes, owner), ["A"])
        self.assertEqual(check.select(["crates/gents-store/src/lib.rs"], nodes, owner), ["B"])
        self.assertEqual(check.select(["crates/gents/proofs/tla/generated/LeanDecision_X.tla"], nodes, owner),
                         ["B"])
        self.assertEqual(check.select(["crates/gents-cli/src/lib.rs", "docs/a.md"], nodes, owner), [])

    def test_a_conformance_export_selects_the_spec_that_names_its_owner(self):
        """Lean exports live in `namespace Conformance.<Owner>` or name the owner in full."""
        check = gate.tla_check
        cases = "crates/gents/proofs/Proofs/Conformance/ClientDataPublicationCases.lean"
        self.assertIn("ObserverResync", select(cases)["contract"]["tla"])
        resources = "crates/gents/proofs/Proofs/Conformance/PluginResources.lean"
        nodes = {"A": {"path": Path("A.tla"), "lean": ["PluginResources.computeAllowances"], "crates": [],
                       "configs": [], "generated": []}}
        self.assertEqual(check.select([resources], nodes, lambda path: None), ["A"])
        self.assertFalse(check.lean_declares("namespace Conformance.Other\ndef computeAllowances := 1\n",
                                             "PluginResources.computeAllowances"))
        self.assertTrue(check.lean_declares("attribute [conformance_function] A.B.decide\n", "A.B.decide"))

    def test_code_outside_a_crate_selects_the_spec_whose_paths_name_it(self):
        observation = "apps/gents-desktop/src/hooks/clientObservation.ts"
        self.assertIn("DesktopUpdateListener", select(observation)["contract"]["tla"])
        self.assertNotIn("DesktopUpdateListener", select("apps/gents-desktop/src/hooks/chatStore.ts")["contract"]["tla"])
        check = gate.tla_check
        nodes = {"A": {"path": Path("A.tla"), "lean": [], "crates": [], "paths": ["packages/ui/src"],
                       "configs": [], "generated": []}}
        self.assertEqual(check.select(["packages/ui/src/view.ts"], nodes, lambda path: None), ["A"])
        self.assertEqual(check.select(["packages/ui/srcx/view.ts"], nodes, lambda path: None), [])
        with tempfile.TemporaryDirectory() as scratch:
            spec = Path(scratch) / "A.tla"
            spec.write_text("---- MODULE A ----\n\\* lean: none\n\\* crates: none\n"
                            "\\* paths: apps/x.ts, packages/y\n====\n")
            self.assertEqual(check.spec_header(spec).paths, ["apps/x.ts", "packages/y"])
            spec.write_text("---- MODULE A ----\n\\* lean: none\n\\* crates: none\n"
                            "\\* paths: apps/x.ts\n\\* models: A.b\n====\n")
            with self.assertRaises(check.HeaderError):
                check.spec_header(spec)
            spec.write_text("---- MODULE A ----\n\\* lean: none\n\\* crates: none\n"
                            "\\* models: A.b\n\\* paths: apps/x.ts\n\\* traces: violates\n====\n")
            self.assertEqual(check.spec_header(spec).traces, ["violates"])
            spec.write_text("---- MODULE A ----\n\\* lean: none\n\\* crates: none\n"
                            "\\* traces: violates\n\\* models: A.b\n====\n")
            with self.assertRaises(check.HeaderError):
                check.spec_header(spec)

    def test_lean_a_spec_restates_selects_it(self):
        """Specs that copied Lean by hand name it, as a generated table or on `models:`."""
        proofs = "crates/gents/proofs/Proofs/"
        for source, spec in [("Session/AgentSession.lean", "SessionHeadObservation"),
                             ("Clients/ClientShell/PackWatch.lean", "PackUxWatch"),
                             ("Store/NativeCompletion.lean", "NativeCompletionHandshake"),
                             ("Tools/ToolPolicy/PluginCalls.lean", "GuestAllowance")]:
            self.assertIn(spec, select(proofs + source)["contract"]["tla"], source)
        node = gate.tla_check.graph()["SessionHeadObservation"]
        self.assertEqual(node["lean"], ["AgentSession.newerByKeys"])
        self.assertEqual(node["generated"], ["LeanDecision_AgentSession"])

    def test_prose_selects_no_spec(self):
        self.assertEqual(select("docs/guide.md")["contract"]["tla"], [])


class TlaRecordedOutcomes(unittest.TestCase):
    """A TLC outcome is reused only for the same bytes TLC would read."""

    def layout(self, root):
        tla = Path(root)
        (tla / "generated").mkdir()
        (tla / "generated/LeanDecision_X.tla").write_text("---- MODULE LeanDecision_X ----\nd == 1\n====\n")
        (tla / "Base.tla").write_text("---- MODULE Base ----\nEXTENDS Naturals\n====\n")
        (tla / "A.tla").write_text("---- MODULE A ----\n\\* lean: X.d\n\\* crates: none\n"
                                   "EXTENDS Base,\n  LeanDecision_X\n====\n")
        (tla / "MCA.tla").write_text("---- MODULE MCA ----\nLOCAL INSTANCE A\n====\n")
        (tla / "MCA.cfg").write_text("\\* expect: holds\nSPECIFICATION Spec\n")
        (tla / "B.tla").write_text("---- MODULE B ----\n\\* lean: none\n\\* crates: none\n====\n")
        return tla

    def test_the_key_covers_every_module_tlc_reads_and_nothing_else(self):
        check = gate.tla_check
        with tempfile.TemporaryDirectory() as scratch:
            tla = self.layout(scratch)
            cfg = tla / "MCA.cfg"
            self.assertEqual([path.relative_to(tla).as_posix() for path in check.module_files(cfg, tla)],
                             ["A.tla", "Base.tla", "MCA.tla", "generated/LeanDecision_X.tla"])
            before = check.result_key(cfg, tla)
            (tla / "B.tla").write_text("---- MODULE B ----\n\\* lean: none\n\\* crates: none\nx == 2\n====\n")
            self.assertEqual(check.result_key(cfg, tla), before)
            for changed in ("generated/LeanDecision_X.tla", "Base.tla", "MCA.cfg"):
                path = tla / changed
                original = path.read_text()
                path.write_text(original + "\\* changed\n")
                self.assertNotEqual(check.result_key(cfg, tla), before, changed)
                path.write_text(original)
            self.assertEqual(check.result_key(cfg, tla), before)

    def test_a_header_bound_config_reads_the_spec_its_header_names(self):
        """With no `MC*.tla` beside it, the config's `\\* spec:` line is the module
        TLC checks, and the key covers exactly the modules that reading pulls in."""
        check = gate.tla_check
        with tempfile.TemporaryDirectory() as scratch:
            tla = self.layout(scratch)
            (tla / "MCA.tla").unlink()
            cfg = tla / "MCA.cfg"
            cfg.write_text("\\* spec: A\n\\* expect: holds\nSPECIFICATION Spec\n")
            self.assertEqual(check.checked_module(cfg), "A")
            self.assertEqual([path.relative_to(tla).as_posix() for path in check.module_files(cfg, tla)],
                             ["A.tla", "Base.tla", "generated/LeanDecision_X.tla"])
            before = check.result_key(cfg, tla)
            spec = tla / "A.tla"
            spec.write_text("---- MODULE A ----\n\\* lean: X.d\n\\* crates: none\n"
                            "EXTENDS Base,\n  LeanDecision_X\nx == 2\n====\n")
            self.assertNotEqual(check.result_key(cfg, tla), before)

    def test_only_whole_verdicts_are_recorded_and_unreadable_records_are_absent(self):
        check = gate.tla_check
        with tempfile.TemporaryDirectory() as scratch:
            directory = Path(scratch) / "results"
            self.assertIsNone(check.recall("k", directory))
            check.record("k", check.Outcome("violates Safe", 12), directory)
            self.assertEqual(check.recall("k", directory), check.Outcome("violates Safe", 12))
            for verdict in ("error: TLC crashed", "timeout after 5s"):
                check.record(verdict[0], check.Outcome(verdict, None), directory)
                self.assertIsNone(check.recall(verdict[0], directory))
            (directory / "torn.json").write_text('{"verdict": "hol')
            self.assertIsNone(check.recall("torn", directory))
            self.assertEqual(sorted(path.name for path in directory.iterdir()), ["k.json", "torn.json"])

    def test_the_nightly_checks_every_configuration_with_tlc(self):
        nightly = (gate.ROOT / ".github/workflows/tla-nightly.yml").read_text()
        self.assertRegex(nightly, r"tla_check\.py run --all --fresh\b")


class ContractBuilds(unittest.TestCase):
    def test_the_policy_example_reuses_the_vocab_test_build(self):
        """Under `dev`, or in gents-lean-contract (whose dev-dependencies hold the
        native DefraDB node), it compiled the defradb tree (38 and 46 minutes)."""
        selection = {"contract": {"ratchets": False, "ts_lean": False, "tla": []}}
        for profile, expected in (("", ["--profile", "test"]), ("fast-dev", ["--profile", "fast-dev"])):
            with mock.patch.object(gate, "sh", return_value=True) as sh, \
                    mock.patch.object(gate, "cargo_test", return_value=True) as cargo_test, \
                    mock.patch.object(gate, "emit_contract_snapshot", return_value=True) as emit, \
                    mock.patch.dict(os.environ, {"PROFILE": profile}):
                gate.run_contract(selection)
            emit.assert_called_once()
            example = next(call.args[0] for call in sh.call_args_list
                           if isinstance(call.args[0], list) and "regenerate_household_policy" in call.args[0])
            self.assertEqual(example[2:6], [*expected, "-p", "gents-lean-vocab"], profile)
            tested = [call.args for call in cargo_test.call_args_list if call.args[0] == "gents-lean-vocab"]
            self.assertEqual(tested, [("gents-lean-vocab", ["-p", "gents-lean-vocab", "--lib", "--examples"])])

    def test_run_contract_shares_one_snapshot_across_checks_and_ts_lean(self):
        selection = {"contract": {"ratchets": False, "ts_lean": True, "tla": []}}
        seen_env = []
        commands = []

        def fake_sh(command, cwd=gate.ROOT, env=None):
            commands.append(command)
            seen_env.append(os.environ.get("GENTS_LEAN_CONTRACT_FILE"))
            return True

        def fake_cargo_test(label, arguments, **kwargs):
            seen_env.append(os.environ.get("GENTS_LEAN_CONTRACT_FILE"))
            return True

        with mock.patch.object(gate, "sh", side_effect=fake_sh), \
                mock.patch.object(gate, "cargo_test", side_effect=fake_cargo_test), \
                mock.patch.object(gate, "emit_contract_snapshot", return_value=True) as emit, \
                mock.patch.dict(os.environ, {"PROFILE": "fast-dev"}):
            os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
            gate.run_contract(selection)
            self.assertIsNone(os.environ.get("GENTS_LEAN_CONTRACT_FILE"))

        snapshot_arg = str(emit.call_args.args[2])
        self.assertIn(["lake", "build"], commands)
        map_cmd = next(c for c in commands if isinstance(c, str) and "check-canonical-output-map.py" in c)
        dec_cmd = next(c for c in commands if isinstance(c, str) and "check-lean-rust-decoders.py" in c)
        self.assertIn(f"--contract {snapshot_arg}", map_cmd)
        self.assertIn(f"--contract {snapshot_arg}", dec_cmd)
        self.assertIn(["cargo", "build", "--profile", "fast-dev", "-p", "gents-lean-contract", "--bin",
                       "gents-lean-generator"], commands)
        # All commands after emit_contract_snapshot receive GENTS_LEAN_CONTRACT_FILE.
        self.assertTrue(any(val == snapshot_arg for val in seen_env))

    def test_the_plan_says_whether_a_change_reaches_what_lake_builds(self):
        for path in ("crates/gents/proofs/Proofs/Request/CausalHop.lean", "crates/gents/proofs/lakefile.lean",
                     "crates/gents/proofs/tla/AccessWake.tla", "contracts/canonical-output-map-native.json",
                     ".github/scripts/check-lean-import-layers.py", ".github/scripts/lean-import-layers.json",
                     ".github/scripts/check-canonical-output-map.py", "scripts/ci/gate.py"):
            with self.subTest(path=path):
                self.assertTrue(select(path)["contract"]["lean"])
        self.assertTrue(select(everything=True)["contract"]["lean"])
        for path in ("crates/gents-store/src/graphql.rs", "crates/gents-lean-vocab/src/lib.rs",
                     "crates/gents-lean-contract/src/lib.rs", "packages/gents-desktop-ui/src/index.ts",
                     "Cargo.lock", "rust-toolchain.toml", "clippy.toml"):
            with self.subTest(path=path):
                self.assertFalse(select(path)["contract"]["lean"])
        # Every file a default target of `lake build` reads besides the proofs is a contract path.
        lakefile = (gate.ROOT / gate.PROOFS / "lakefile.lean").read_text()
        scripts = set(re.findall(r'"\.\./\.\./\.\./(\.github/scripts/[\w-]+\.py)"', lakefile))
        self.assertEqual(len(scripts), lakefile.count("@[default_target]\ntarget "))
        for script in scripts:
            self.assertTrue(gate.under(script, gate.CONTRACT_PATHS), script)
        mapping = (gate.ROOT / ".github/scripts/check-canonical-output-map.py").read_text()
        for read in re.findall(r'"(contracts/[^"]+)"', mapping):
            self.assertTrue(gate.under(read, gate.CONTRACT_PATHS), read)

    SNAPSHOT = gate.CONTRACT_JSON_BEGIN + b"\n{}\n" + gate.CONTRACT_JSON_END + b"\n"

    def run_contract_with(self, selection, directory, failing=None):
        """The commands `run_contract` runs on a runner whose validated
        snapshot directory is `directory`, with the command matching `failing` failing."""
        commands, seen = [], []

        def fake_sh(command, cwd=gate.ROOT, env=None):
            commands.append(command)
            seen.append(os.environ.get("GENTS_LEAN_CONTRACT_FILE"))
            passed = failing is None or failing not in str(command)
            gate.results.append((str(command), "ok" if passed else "exit 1", "", 0))
            return passed

        def fake_emit(proofs, lake, snapshot_path):
            snapshot_path.write_bytes(self.SNAPSHOT)
            return True

        before = len(gate.results)
        try:
            with mock.patch.object(gate, "sh", side_effect=fake_sh), \
                    mock.patch.object(gate, "cargo_test", return_value=True), \
                    mock.patch.object(gate, "emit_contract_snapshot", side_effect=fake_emit) as emit, \
                    mock.patch.dict(os.environ, {"GATE_LEAN_PROOFS_DIR": str(directory), "PROFILE": "ci-native",
                                                 "GATE_LEAN_CONTRACT_DIR": str(directory.with_name("lean-contract"))}), \
                    contextlib.redirect_stdout(io.StringIO()):
                os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
                gate.run_contract(selection)
                self.assertIsNone(os.environ.get("GENTS_LEAN_CONTRACT_FILE"))
        finally:
            del gate.results[before:]
        return commands, seen, emit

    @staticmethod
    def checks_after_the_build(commands):
        return [re.sub(r"--contract \S+", "--contract <snapshot>", str(command)) for command in commands
                if command != ["lake", "build"] and "canonical-output-map" not in str(command)]

    def assert_built(self, commands, emit):
        emit.assert_called_once()
        self.assertIn(["lake", "build"], commands)
        self.assertTrue(any(isinstance(c, str) and "--check-export --contract" in c for c in commands))

    def test_run_contract_reuses_only_the_snapshot_a_whole_pass_validated(self):
        proofs = gate.ROOT / gate.PROOFS
        current = gate.lean_sources_hash(proofs)
        unchanged = {"contract": {"ratchets": True, "ts_lean": True, "tla": ["*"], "lean": False}}
        changed = {"contract": {**unchanged["contract"], "lean": True}}
        with tempfile.TemporaryDirectory() as scratch:
            directory = Path(scratch) / "lean-proofs"
            snapshot = directory / gate.LEAN_CONTRACT_SNAPSHOT_NAME
            mark = directory / gate.LEAN_PROOFS_MARK_NAME

            # The lean-contract job's snapshot, verified against the same sources, validates nothing.
            contract_job = directory.with_name("lean-contract")
            contract_job.mkdir()
            (contract_job / gate.LEAN_CONTRACT_SNAPSHOT_NAME).write_bytes(self.SNAPSHOT)
            (contract_job / gate.LEAN_CONTRACT_HASH_NAME).write_text(current + "\n")
            with mock.patch.dict(os.environ, {"GATE_LEAN_CONTRACT_DIR": str(contract_job)}):
                os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
                self.assertIsNotNone(gate.try_load_prebuilt_contract_snapshot(proofs))
                os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
            self.assert_built(*self.run_contract_with(unchanged, directory, failing="check-lean-rust-decoders.py")[::2])
            self.assertFalse(mark.exists())

            built, _, emit = self.run_contract_with(unchanged, directory)
            self.assert_built(built, emit)
            self.assertEqual(json.loads(mark.read_text()), {
                "sources_hash": current, "snapshot_sha256": hashlib.sha256(self.SNAPSHOT).hexdigest()})
            self.assertEqual(snapshot.read_bytes(), self.SNAPSHOT)

            commands, seen, emit = self.run_contract_with(unchanged, directory)
            emit.assert_not_called()
            self.assertNotIn(["lake", "build"], commands)
            self.assertEqual(set(seen[3:]), {str(snapshot)})
            [mapped] = [c for c in commands if isinstance(c, str) and "check-canonical-output-map.py" in c]
            self.assertTrue(mapped.endswith("python3 .github/scripts/check-canonical-output-map.py"), mapped)
            [decoders] = [c for c in commands if isinstance(c, str) and "check-lean-rust-decoders.py" in c]
            self.assertIn(f"--contract {snapshot}", decoders)
            # Whether or not the proofs are built, every later check runs.
            self.assertEqual(self.checks_after_the_build(built), self.checks_after_the_build(commands))

            self.assert_built(*self.run_contract_with(changed, directory)[::2])
            self.assert_built(*self.run_contract_with(
                {"contract": {key: value for key, value in unchanged["contract"].items() if key != "lean"}},
                directory)[::2])
            validated = mark.read_text()
            for damage in (lambda: mark.write_text(validated.replace(current, "0" * 64)),
                           lambda: snapshot.write_bytes(self.SNAPSHOT + b"\n"),
                           lambda: mark.write_text("{"),
                           mark.unlink):
                damage()
                with self.subTest(mark=mark.read_text() if mark.exists() else None):
                    self.assert_built(*self.run_contract_with(unchanged, directory)[::2])
                    self.assertEqual(json.loads(mark.read_text())["sources_hash"], current)

    def test_the_contract_job_keeps_its_own_validated_snapshot_and_no_npm_cache(self):
        job = workflow_jobs(CI)["contract"]
        self.assertIn("GATE_LEAN_PROOFS_DIR: .gate/lean-proofs", job)
        self.assertNotIn("lean-contract-v1", job)
        key = "key: lean-proofs-v1-${{ needs.plan.outputs.lean_sources_hash }}"
        self.assertEqual(CI.count(key), 2)
        restore = job.split("- name: Restore the Lean snapshot this job validated", 1)[1].split("\n      - ", 1)[0]
        self.assertIn("path: .gate/lean-proofs", restore)
        self.assertIn(key, restore)
        self.assertLess(job.index("Restore the Lean snapshot"), job.index("make gate-run JOB=contract"))
        save = job.split("- name: Save the Lean snapshot this job validated", 1)[1].split("\n      - ", 1)[0]
        self.assertLess(job.index("make gate-run JOB=contract"), job.index("Save the Lean snapshot"))
        self.assertIn("success() &&", save)
        self.assertIn("steps.lean-proofs-cache.outputs.cache-hit != 'true'", save)
        self.assertIn(f"hashFiles('.gate/lean-proofs/{gate.LEAN_PROOFS_MARK_NAME}') != ''", save)
        self.assertIn("path: .gate/lean-proofs", save)
        self.assertIn(key, save)
        self.assertIn("package-manager-cache: false", job)
        self.assertNotIn("cache: npm", job)
        self.assertIn("run: npm ci", job)

    def test_the_lean_contract_job_loads_a_verified_cached_snapshot_without_the_toolchains(self):
        job = workflow_jobs(CI)["lean-contract"]
        verify = job.split("- name: Verify the cached Lean contract snapshot", 1)[1].split("\n      - ", 1)[0]
        self.assertIn("if: steps.lean-contract-cache.outputs.cache-hit == 'true'", verify)
        self.assertIn("gate.py contract-fresh --prebuilt", verify)
        self.assertIn("steps.lean-contract-prebuilt.outputs.verified != 'true'\n",
                      job.split("- uses: ./.github/actions/rust-runner", 1)[1].split("\n      - ", 1)[0])
        # The gate always runs: it writes the latency sample the pass record stages.
        for always in ("- name: Build and verify the Lean contract snapshot", "- name: Upload the Lean contract snapshot"):
            step = job.split(always, 1)[1].split("\n      - ", 1)[0]
            self.assertNotIn("if:", step.replace("if-no-files-found", ""), always)
        self.assertIn('cp "${RUNNER_TEMP}/latency.json"',
                      (gate.ROOT / ".github/actions/gate-record/action.yml").read_text())
        current = gate.lean_sources_hash(gate.ROOT / gate.PROOFS)
        with tempfile.TemporaryDirectory() as scratch:
            directory = Path(scratch)
            (directory / gate.LEAN_CONTRACT_SNAPSHOT_NAME).write_bytes(self.SNAPSHOT)
            for recorded, fresh, status in ((current, False, 0), ("0" * 64, True, 1)):
                (directory / gate.LEAN_CONTRACT_HASH_NAME).write_text(recorded + "\n")
                with self.subTest(recorded=recorded), \
                        mock.patch.dict(os.environ, {"GATE_LEAN_CONTRACT_DIR": str(directory)}), \
                        mock.patch.object(gate, "contract_cache_fresh", return_value=fresh), \
                        mock.patch.object(sys, "argv", ["gate.py", "contract-fresh", "--prebuilt"]), \
                        self.assertRaises(SystemExit) as stop:
                    os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
                    gate.main()
                self.assertEqual(stop.exception.code, status)
            # A snapshot the lean-contract job built is not one a whole contract pass validated.
            marks = ((None, 1),
                     ({"sources_hash": current, "snapshot_sha256": hashlib.sha256(self.SNAPSHOT).hexdigest()}, 0),
                     ({"sources_hash": "0" * 64, "snapshot_sha256": hashlib.sha256(self.SNAPSHOT).hexdigest()}, 1),
                     ({"sources_hash": current, "snapshot_sha256": "0" * 64}, 1))
            for mark, status in marks:
                if mark is not None:
                    (directory / gate.LEAN_PROOFS_MARK_NAME).write_text(json.dumps(mark))
                with self.subTest(mark=mark), \
                        mock.patch.dict(os.environ, {"GATE_LEAN_PROOFS_DIR": str(directory)}), \
                        mock.patch.object(sys, "argv", ["gate.py", "contract-fresh", "--validated"]), \
                        self.assertRaises(SystemExit) as stop:
                    gate.main()
                self.assertEqual(stop.exception.code, status)
            (directory / gate.LEAN_PROOFS_MARK_NAME).unlink()
            (directory / gate.LEAN_CONTRACT_HASH_NAME).write_text(current + "\n")
            runner_temp = directory / "runner-temp"
            plan = json.dumps({"jobs": ["lean-contract"]})
            before = len(gate.results)
            try:
                with mock.patch.dict(os.environ, {"GATE_LEAN_CONTRACT_DIR": str(directory), "GATE_PLAN": plan,
                                                  "RUNNER_TEMP": str(runner_temp), "PATH": ""}), \
                        mock.patch.object(gate, "keep_core_packs_fresh"), \
                        mock.patch.object(sys, "argv", ["gate.py", "run", "lean-contract"]), \
                        contextlib.redirect_stdout(io.StringIO()):
                    for name in ("GENTS_LEAN_CONTRACT_FILE", "GATE_LATENCY_JSON", "GITHUB_STEP_SUMMARY"):
                        os.environ.pop(name, None)
                    gate.main()
                    os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
                steps = json.loads((runner_temp / "latency.json").read_text())["steps"]
            finally:
                del gate.results[before:]
            self.assertEqual([step["step"] for step in steps], ["lean contract (cached)"])

    def test_emit_contract_snapshot_falls_back_to_interpreter_when_exe_fails(self):
        with tempfile.TemporaryDirectory() as scratch:
            proofs = Path(scratch)
            snapshot = proofs / "out.snapshot"
            calls = []

            def fake_run(cmd, cwd=None, env=None, stdout=None, check=False, **kwargs):
                calls.append(cmd)
                if cmd[:2] == ["lake", "build"]:
                    return subprocess.CompletedProcess(cmd, 1)
                if stdout is not None:
                    stdout.write(gate.CONTRACT_JSON_BEGIN + b"\n{}\n" + gate.CONTRACT_JSON_END + b"\n")
                return subprocess.CompletedProcess(cmd, 0)

            before = len(gate.results)
            try:
                with mock.patch.object(gate, "lean_exe_env", return_value={}), \
                        mock.patch.object(gate.subprocess, "run", side_effect=fake_run):
                    self.assertTrue(gate.emit_contract_snapshot(proofs, "lake", snapshot))
            finally:
                del gate.results[before:]
            self.assertEqual(calls[0], ["lake", "build", "contracts"])
            self.assertEqual(calls[1], ["lake", "env", "lean", "--run", "Proofs/Conformance/Contracts.lean"])

    def test_lean_contract_skips_lake_build_when_persistent_cache_is_fresh(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            proofs = root / gate.PROOFS
            olean_dir = proofs / ".lake/build/lib/lean/Proofs/Conformance"
            olean_dir.mkdir(parents=True)
            (proofs / "lean-toolchain").write_text("leanprover/lean4:v4.18.0\n")
            (proofs / "lakefile.lean").write_text("package proofs\n")
            (proofs / "Proofs").mkdir()
            (proofs / "Proofs/Sample.lean").write_text("def x : Nat := 1\n")
            (olean_dir / "Contracts.olean").write_bytes(b"olean")
            (olean_dir / "Contracts.trace").write_text('{"depHash":"abc123"}')
            snap = root / "snap.txt"
            snap.write_bytes(gate.CONTRACT_JSON_BEGIN + b"\n{\"ok\":true}\n" + gate.CONTRACT_JSON_END + b"\n")
            self.assertFalse(gate.contract_cache_fresh(proofs))
            self.assertTrue(gate.write_contract_cache(proofs, snap))
            self.assertTrue(gate.contract_cache_fresh(proofs))

            before = len(gate.results)
            try:
                times = iter([1000.0, 1000.05, 1600.0])
                with mock.patch.object(gate, "ROOT", root), \
                        mock.patch.object(gate.time, "time", side_effect=lambda: next(times, 1600.0)), \
                        mock.patch.object(gate.shutil, "which", return_value="/usr/bin/lake"), \
                        mock.patch.object(gate.subprocess, "Popen", side_effect=AssertionError("lake must not run")):
                    contract = gate.LeanContract.start()
                    self.assertIsNotNone(contract)
                    self.assertTrue(contract.cached)
                    self.assertFalse(hasattr(contract, "started"))
                    # Even if 600s of Rust compile elapses between start() and wait(), cached
                    # timing records only the ~0s check cost.
                    self.assertTrue(contract.wait())
                    contract.stop()
                self.assertEqual(gate.results[-1][0], "lean contract (cached)")
                self.assertLess(gate.results[-1][3], 1.0)
            finally:
                del gate.results[before:]

            # Mutating any Lean file invalidates the cache immediately.
            (proofs / "Proofs/Sample.lean").write_text("def x : Nat := 2\n")
            self.assertFalse(gate.contract_cache_fresh(proofs))

    def test_lean_contract_uses_verified_prebuilt_snapshot_and_rejects_stale_hash(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            proofs = root / gate.PROOFS
            (proofs / "Proofs").mkdir(parents=True)
            (proofs / "lean-toolchain").write_text("leanprover/lean4:v4.18.0\n")
            (proofs / "lakefile.lean").write_text("package proofs\n")
            (proofs / "Proofs/Sample.lean").write_text("def x : Nat := 1\n")
            artifact_dir = root / ".gate" / "lean-contract"
            artifact_dir.mkdir(parents=True)
            snap = artifact_dir / gate.LEAN_CONTRACT_SNAPSHOT_NAME
            snap.write_bytes(gate.CONTRACT_JSON_BEGIN + b"\n{\"ok\":true}\n" + gate.CONTRACT_JSON_END + b"\n")
            sources_hash = gate.lean_sources_hash(proofs)
            (artifact_dir / gate.LEAN_CONTRACT_HASH_NAME).write_text(sources_hash + "\n")

            # Relative GATE_LEAN_CONTRACT_DIR and GITHUB_ACTIONS default both resolve against ROOT.
            with mock.patch.object(gate, "ROOT", root), \
                    mock.patch.dict(os.environ, {"GATE_LEAN_CONTRACT_DIR": ".gate/lean-contract"}, clear=False):
                self.assertEqual(gate.lean_contract_artifact_dir(), artifact_dir)
            with mock.patch.object(gate, "ROOT", root), \
                    mock.patch.dict(os.environ, {"GITHUB_ACTIONS": "true"}, clear=False):
                os.environ.pop("GATE_LEAN_CONTRACT_DIR", None)
                self.assertEqual(gate.lean_contract_artifact_dir(), artifact_dir)

            before = len(gate.results)
            try:
                times = iter([2000.0, 2000.05, 2600.0])
                with mock.patch.object(gate, "ROOT", root), \
                        mock.patch.object(gate.time, "time", side_effect=lambda: next(times, 2600.0)), \
                        mock.patch.dict(os.environ, {"GATE_LEAN_CONTRACT_DIR": ".gate/lean-contract"}, clear=False), \
                        mock.patch.object(gate.shutil, "which", return_value=None), \
                        mock.patch.object(gate.subprocess, "Popen", side_effect=AssertionError("lake must not run")):
                    os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
                    contract = gate.LeanContract.start()
                    self.assertIsNotNone(contract)
                    self.assertTrue(contract.cached)
                    self.assertFalse(hasattr(contract, "started"))
                    self.assertEqual(os.environ.get("GENTS_LEAN_CONTRACT_FILE"), str(snap))
                    self.assertTrue(contract.wait())
                    contract.stop()
                self.assertEqual(gate.results[-1][0], "lean contract (cached)")
                self.assertLess(gate.results[-1][3], 1.0)
            finally:
                os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
                del gate.results[before:]

            # Explicit GENTS_LEAN_CONTRACT_FILE requires a matching sources_hash.txt sidecar;
            # missing or mismatched sidecars are rejected and unset from os.environ so stale
            # overrides cannot leak into downstream test processes.
            external_dir = root / "external"
            external_dir.mkdir()
            external_snap = external_dir / "custom.snapshot"
            external_snap.write_bytes(gate.CONTRACT_JSON_BEGIN + b"\n{\"external\":true}\n" + gate.CONTRACT_JSON_END + b"\n")
            external_hash = external_dir / gate.LEAN_CONTRACT_HASH_NAME
            empty_artifact_dir = root / "empty-artifact"
            empty_artifact_dir.mkdir()

            with mock.patch.object(gate, "ROOT", root), \
                    mock.patch.dict(os.environ, {
                        "GATE_LEAN_CONTRACT_DIR": str(empty_artifact_dir),
                        "GENTS_LEAN_CONTRACT_FILE": str(external_snap),
                    }, clear=False):
                # Missing sidecar -> rejected and unset.
                self.assertIsNone(gate.try_load_prebuilt_contract_snapshot(proofs))
                self.assertNotIn("GENTS_LEAN_CONTRACT_FILE", os.environ)

                # Mismatched sidecar -> rejected and unset.
                external_hash.write_text("0" * 64 + "\n")
                os.environ["GENTS_LEAN_CONTRACT_FILE"] = str(external_snap)
                self.assertIsNone(gate.try_load_prebuilt_contract_snapshot(proofs))
                self.assertNotIn("GENTS_LEAN_CONTRACT_FILE", os.environ)

                # Matching sidecar -> accepted and preserved.
                external_hash.write_text(sources_hash + "\n")
                os.environ["GENTS_LEAN_CONTRACT_FILE"] = str(external_snap)
                self.assertEqual(gate.try_load_prebuilt_contract_snapshot(proofs), external_snap)
                self.assertEqual(os.environ.get("GENTS_LEAN_CONTRACT_FILE"), str(external_snap))

            # Mutating Lean sources invalidates the prebuilt snapshot immediately.
            (proofs / "Proofs/Sample.lean").write_text("def x : Nat := 2\n")
            with mock.patch.object(gate, "ROOT", root), \
                    mock.patch.dict(os.environ, {"GATE_LEAN_CONTRACT_DIR": str(artifact_dir)}, clear=False):
                os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
                self.assertIsNone(gate.try_load_prebuilt_contract_snapshot(proofs))
                self.assertIsNone(os.environ.get("GENTS_LEAN_CONTRACT_FILE"))

    def test_lean_contract_cold_wait_label_and_single_export_owner(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            proofs = root / gate.PROOFS
            (proofs / "Proofs").mkdir(parents=True)
            (proofs / "lean-toolchain").write_text("leanprover/lean4:v4.18.0\n")
            (proofs / "lakefile.lean").write_text("package proofs\n")
            (proofs / "Proofs/Sample.lean").write_text("def x : Nat := 1\n")
            artifact_dir = root / ".gate" / "lean-contract"

            class FakeProc:
                def poll(self):
                    return 0

                def wait(self):
                    return 0

            def fake_run(cmd, cwd=None, stdout=None, **kwargs):
                if stdout is not None:
                    stdout.write(gate.CONTRACT_JSON_BEGIN + b"\n{}\n" + gate.CONTRACT_JSON_END + b"\n")
                return subprocess.CompletedProcess(cmd, 0)

            before = len(gate.results)
            try:
                with mock.patch.object(gate, "ROOT", root), \
                        mock.patch.dict(os.environ, {"GATE_LEAN_CONTRACT_DIR": str(artifact_dir)}, clear=False), \
                        mock.patch.object(gate.shutil, "which", return_value="/usr/bin/lake"), \
                        mock.patch.object(gate, "lean_exe_env", return_value={}), \
                        mock.patch.object(gate.subprocess, "Popen", return_value=FakeProc()), \
                        mock.patch.object(gate.subprocess, "run", side_effect=fake_run), \
                        mock.patch.object(gate, "export_prebuilt_contract_snapshot",
                                          wraps=gate.export_prebuilt_contract_snapshot) as export_spy, \
                        contextlib.redirect_stdout(io.StringIO()):
                    os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
                    gate.run_lean_contract({})
                self.assertEqual(export_spy.call_count, 1)
                self.assertEqual(gate.results[-1][0], f"lake build {gate.LeanContract.TARGET} (wait)")
                self.assertTrue((artifact_dir / gate.LEAN_CONTRACT_SNAPSHOT_NAME).is_file())
                self.assertEqual(
                    (artifact_dir / gate.LEAN_CONTRACT_HASH_NAME).read_text().strip(),
                    gate.lean_sources_hash(proofs),
                )
            finally:
                os.environ.pop("GENTS_LEAN_CONTRACT_FILE", None)
                del gate.results[before:]

    def test_mathlib_cache_hash_and_rust_runner_fast_path(self):
        with tempfile.TemporaryDirectory() as scratch:
            proofs = Path(scratch)
            (proofs / "lean-toolchain").write_text("leanprover/lean4:v4.18.0\n")
            (proofs / "lake-manifest.json").write_text('{"version":"1.1.0"}\n')
            first = gate.mathlib_cache_hash(proofs)
            self.assertEqual(first, gate.mathlib_cache_hash(proofs))
            (proofs / "lake-manifest.json").write_text('{"version":"1.2.0"}\n')
            self.assertNotEqual(first, gate.mathlib_cache_hash(proofs))
            (proofs / "lake-manifest.json").write_text('{"version":"1.1.0"}\n')
            (proofs / "lean-toolchain").write_text("leanprover/lean4:v4.19.0\n")
            self.assertNotEqual(first, gate.mathlib_cache_hash(proofs))
        action = (gate.ROOT / ".github/actions/rust-runner/action.yml").read_text()
        self.assertIn("gate.py mathlib-cache-hash", action)
        self.assertIn(".lake/.gents-mathlib-cache.stamp", action)
        self.assertIn("gate.py contract-fresh", action)

    def test_lean_contract_pregate_selection_and_workflow_wiring(self):
        self.assertIn("lean-contract", select("crates/gents/proofs/Proofs/Request/CausalHop.lean")["jobs"])
        self.assertIn("lean-contract", select(everything=True)["jobs"])
        for path in ("crates/gents-cli/src/lib.rs", "packages/gents-desktop-ui/src/index.ts", "README.md"):
            with self.subTest(path=path):
                self.assertNotIn("lean-contract", select(path)["jobs"])

        jobs = workflow_jobs(CI)
        self.assertIn("needs: plan", jobs["lean-contract"])
        self.assertIn('lean: "true"', jobs["lean-contract"])
        self.assertIn("lean-contract: deferred", jobs["lean-contract"])
        self.assertIn("make gate-run JOB=lean-contract", jobs["lean-contract"])
        self.assertIn("name: lean-contract-snapshot", jobs["lean-contract"])
        self.assertIn("include-hidden-files: true", jobs["lean-contract"])
        self.assertIn("retention-days: 7", jobs["lean-contract"])
        self.assertIn("key: lean-contract-v1-${{ needs.plan.outputs.lean_sources_hash }}", jobs["lean-contract"])
        self.assertIn("unit: lean-contract", jobs["lean-contract"])

        # Uniform workspace-relative path across all Lean contract artifact/cache steps and env vars;
        # no actions/cache step in ci.yml may use runner.temp (which diverges across runner slots/OSes).
        self.assertNotIn("runner.temp }}/lean-contract", CI)
        for cache_step in re.findall(r"uses: actions/cache/(?:restore|save)@[^\n]+\n(?:\s+.*\n)*?(?=\n\s+- |\Z)", CI):
            self.assertNotIn("runner.temp", cache_step)

        for job_name in ("lean-contract", "test", "build", "shard"):
            with self.subTest(job=job_name):
                self.assertIn("GATE_LEAN_CONTRACT_DIR: .gate/lean-contract", jobs[job_name])
                self.assertIn("path: .gate/lean-contract", jobs[job_name])

        # Every Lean cache/save step guards on both snapshot and sources_hash.txt existing.
        for job_name in ("lean-contract", "test", "build"):
            with self.subTest(save_guard=job_name):
                save_step = jobs[job_name].split("name: Save cached Lean contract snapshot", 1)[1].split("\n      - ", 1)[0]
                self.assertIn("hashFiles('.gate/lean-contract/contracts.snapshot') != ''", save_step)
                self.assertIn("hashFiles('.gate/lean-contract/sources_hash.txt') != ''", save_step)

        for downstream in ("test", "build"):
            with self.subTest(downstream=downstream):
                job_header = jobs[downstream].split("runs-on:", 1)[0]
                self.assertIn("needs: [plan, lean-contract]", job_header)
                self.assertIn("!cancelled()", job_header)
                self.assertNotIn("always()", job_header)
                self.assertIn("needs.plan.result == 'success'", job_header)
                self.assertIn(
                    "(needs.lean-contract.result == 'success' || needs.lean-contract.result == 'skipped')",
                    job_header,
                )
                self.assertIn("name: lean-contract-snapshot", jobs[downstream])
                self.assertIn("key: lean-contract-v1-${{ needs.plan.outputs.lean_sources_hash }}", jobs[downstream])
        # `vera` starts with `build` and runs the steps `build` anchors, in its order.
        self.assertEqual(jobs["vera"].split("runs-on:", 1)[0].split("    needs:", 1)[1].replace("vera:", "build:"),
                         jobs["build"].split("runs-on:", 1)[0].split("    needs:", 1)[1])
        self.assertIn("GATE_LEAN_CONTRACT_DIR: .gate/lean-contract", jobs["vera"])
        anchors = re.findall(r"^      - &(\S+)$", jobs["build"], flags=re.M)
        aliases = re.findall(r"^      - \*(\S+)$", jobs["vera"], flags=re.M)
        self.assertEqual([alias for alias in aliases if alias in anchors], anchors)
        self.assertEqual(anchors[-1], "record-the-matrix-unit")
        self.assertEqual(aliases[-1], "record-the-matrix-unit")
        self.assertIn("!cancelled()", jobs["shard"].split("runs-on:", 1)[0])
        self.assertIn("needs.build.result == 'success'", jobs["shard"].split("runs-on:", 1)[0])
        self.assertIn("name: lean-contract-snapshot", jobs["shard"])

        # Resilient download: continue-on-error + fallback cache restore when download fails/expires.
        for downstream in ("test", "build", "shard"):
            with self.subTest(fallback=downstream):
                download_step = jobs[downstream].split("name: Download the Lean contract snapshot", 1)[1].split("\n      - ", 1)[0]
                restore_step = jobs[downstream].split("name: Restore cached Lean contract snapshot", 1)[1].split("\n      - ", 1)[0]
                self.assertIn("id: download-lean-contract", download_step)
                self.assertIn("continue-on-error: true", download_step)
                self.assertIn("steps.download-lean-contract.outcome != 'success'", restore_step)

    def test_run_lean_contract_builds_contract_and_fails_without_lake(self):
        self.assertIn(gate.LEAN_PREREQUISITE, gate.local_prerequisites({}, "lean-contract"))
        events = []

        class FakeContract:
            def __init__(self, built):
                self.built = built

            def wait(self):
                events.append("wait")
                return self.built

            def stop(self):
                events.append("stop")

        for built in (True, False):
            events.clear()
            with mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls, b=built: FakeContract(b))):
                gate.run_lean_contract({})
            self.assertEqual(events, ["wait", "stop"])

        before = len(gate.results)
        try:
            with mock.patch.object(gate.LeanContract, "start", classmethod(lambda cls: None)), \
                    contextlib.redirect_stdout(io.StringIO()):
                gate.run_lean_contract({})
            self.assertEqual(gate.results[-1][0], "lean-contract")
            self.assertIn("lake not found on PATH", gate.results[-1][1])
        finally:
            del gate.results[before:]


class TlaStructure(unittest.TestCase):
    """Every spec names its Lean owners and crates, every config its TLC result."""

    def test_headers_owners_crates_and_generated_imports(self):
        schema = json.loads((gate.ROOT / "crates/gents-lean-vocab/families.schema.json").read_text())
        problems = gate.tla_check.structure_problems(set(schema["functions"]), set(MEMBERS))
        self.assertEqual(problems, [])

    def test_a_missing_or_unnamed_generated_module_is_a_problem_and_still_selects(self):
        """Imports come from the EXTENDS text, so a deleted module neither hides
        its importers from selection nor passes the structure check."""
        check = gate.tla_check
        with tempfile.TemporaryDirectory() as scratch:
            tla = Path(scratch)
            (tla / "generated").mkdir()
            (tla / "generated/LeanDecision_Here.tla").write_text(
                "---- MODULE LeanDecision_Here ----\nEXTENDS TLC\nkeep(a) == a\n====\n")
            (tla / "A.tla").write_text("---- MODULE A ----\n\\* lean: Gone.decide\n\\* crates: none\n"
                                       "EXTENDS Naturals, LeanDecision_Gone\n====\n")
            (tla / "B.tla").write_text("---- MODULE B ----\n\\* lean: none\n\\* crates: none\n"
                                       "\\* models: Nowhere.decide\nEXTENDS LeanDecision_Here\n====\n")
            (tla / "C.tla").write_text("---- MODULE C ----\n\\* lean: Here.keep\n\\* crates: none\n"
                                       "EXTENDS Naturals\n====\n")
            for spec in "ABC":
                (tla / f"{spec}.cfg").write_text("\\* expect: holds\nSPECIFICATION Spec\n")
            nodes = check.graph(tla)
            self.assertEqual(nodes["A"]["generated"], ["LeanDecision_Gone"])
            self.assertEqual(nodes["B"]["models"], ["Nowhere.decide"])
            self.assertEqual(check.select(["crates/gents/proofs/tla/generated/LeanDecision_Gone.tla"], nodes,
                                          lambda path: None), ["A"])
            problems = check.structure_problems({"gone_decide", "here_keep"}, set(), tla, sources={})
        self.assertEqual(problems, [
            "A.tla: extends LeanDecision_Gone, which is not generated",
            "B.tla: models Nowhere.decide, which no Lean source declares",
            "B.tla: extends LeanDecision_Here but names none of its owners on its lean line",
            "C.tla: names Here.keep but does not extend LeanDecision_Here",
        ])

    def test_check_headers_reports_every_structure_problem(self):
        """Not only the expect lines: owners, crates and imports too."""
        check = gate.tla_check
        with tempfile.TemporaryDirectory() as scratch:
            tla = Path(scratch)
            (tla / "A.tla").write_text("---- MODULE A ----\n\\* lean: Ns.decide\n\\* crates: no-such-crate\n"
                                       "EXTENDS Naturals\n====\n")
            (tla / "A.cfg").write_text("\\* expect: holds\nSPECIFICATION Spec\n")
            errors = io.StringIO()
            with contextlib.redirect_stderr(errors):
                status = check.check_headers(tla, functions=set(), members={"gents"})
        self.assertEqual(status, 1)
        self.assertIn("no-such-crate is not a workspace package", errors.getvalue())
        self.assertIn("Ns.decide is not in the conformance snapshot", errors.getvalue())
        self.assertIn("does not extend LeanDecision_Ns", errors.getvalue())
        self.assertEqual(check.check_headers(functions=set(json.loads(
            (gate.ROOT / "crates/gents-lean-vocab/families.schema.json").read_text())["functions"]),
            members=set(MEMBERS)), 0)

    def test_lean_owner_keys_follow_lean_wire_names(self):
        check = gate.tla_check
        self.assertEqual(check.wire_key("TransactionReplay.disposition"), "transaction_replay_disposition")
        self.assertEqual(check.wire_key("Conformance.PluginResources.computeAllowances"),
                         "plugin_resources_compute_allowances")
        self.assertEqual(check.wire_name("MCPHealth"), "mcp_health")

    def test_tlc_results_parse(self):
        parse = gate.tla_check.parse
        stats = tlc_message(2199, 0, "1,234 states generated, 1,045 distinct states found, 0 states left on queue.")
        self.assertEqual(parse(tlc_message(2193, 0, "Model checking completed. No error has been found.") + stats, 0),
                         ("holds", 1045))
        self.assertEqual(parse(tlc_message(2110, 1, "Invariant NoLostWrite is violated.") + stats, 12),
                         ("violates NoLostWrite", 1045))
        self.assertEqual(parse(tlc_message(2116, 1, "Temporal property EventualResume was violated."), 13).verdict,
                         "violates EventualResume")
        self.assertEqual(parse(tlc_message(2116, 1, "Temporal properties were violated."), 13).verdict, "violates ?")
        self.assertEqual(parse(tlc_message(2114, 1, "Deadlock reached."), 11).verdict, "deadlock")
        self.assertTrue(parse(tlc_message(1000, 1, "Unknown operator Foo"), 255).verdict
                        .startswith("error: Unknown operator"))
        self.assertTrue(parse("", 1).verdict.startswith("error:"))

    def test_a_model_without_states_or_violated_initially_does_not_match(self):
        """TLC reports `Init == FALSE` as holding over zero states and an initial
        state's violation like any other; neither is the recorded result."""
        check = gate.tla_check
        empty = (tlc_message(2190, 0, "Finished computing initial states: 0 distinct states generated at t.")
                 + tlc_message(2193, 0, "Model checking completed. No error has been found.")
                 + tlc_message(2199, 0, "0 states generated, 0 distinct states found, 0 states left on queue."))
        self.assertEqual(check.parse(empty, 0), ("holds", 0))
        self.assertEqual(check.judge(check.Expect("holds", 2), check.parse(empty, 0)), "FEW STATES")
        self.assertEqual(check.judge(check.Expect("holds", 2), check.parse(
            tlc_message(2193, 0, "Model checking completed. No error has been found."), 0)), "FEW STATES")
        initial = tlc_message(2107, 1, "Invariant Inv is violated by the initial state:\nx = 0")
        self.assertEqual(check.parse(initial, 12).verdict, "violates Inv initially")
        self.assertEqual(check.judge(check.Expect("violates Inv", 2), check.parse(initial, 12)), "MISMATCH")
        self.assertEqual(check.judge(check.Expect("violates Inv initially", 2), check.parse(initial, 12)), "ok")
        early = tlc_message(2116, 1, "Temporal properties were violated.") + tlc_message(
            2199, 0, "3 states generated, 3 distinct states found, 0 states left on queue.")
        self.assertEqual(check.judge(check.Expect("violates ?", 2), check.parse(early, 13)), "ok")
        self.assertEqual(check.judge(check.Expect("violates ?", 40), check.parse(early, 13)), "FEW STATES")
        with tempfile.TemporaryDirectory() as scratch:
            cfg = Path(scratch) / "MCX.cfg"
            cfg.write_text("\\* expect: violates Live\n\\* states: 40\nSPECIFICATION Spec\nPROPERTY Live\n")
            self.assertEqual(check.expectation(cfg), ("violates Live", 40))
            cfg.write_text("\\* expect: violates Inv initially\nSPECIFICATION Spec\nINVARIANT Inv\n")
            self.assertEqual(check.expectation(cfg), ("violates Inv initially", 2))
            cfg.write_text("\\* expect: holds\n\\* states: many\nSPECIFICATION Spec\n")
            with self.assertRaises(check.HeaderError):
                check.expectation(cfg)
            cfg.write_text("\\* spec: A\n\\* expect: violates Live\n\\* states: 40\n"
                           "SPECIFICATION Spec\nPROPERTY Live\n")
            self.assertEqual(check.expectation(cfg), ("violates Live", 40))
            cfg.write_text("\\* spec: A\nSPECIFICATION Spec\n")
            with self.assertRaises(check.HeaderError):
                check.expectation(cfg)

    def test_tlc_runs_with_a_large_thread_stack(self):
        """A default Java thread stack overflows on a large generated table."""
        check = gate.tla_check
        command = check.tlc_command("java", "tla2tools.jar", "4g", "/tmp/x", "MCX.cfg", "MCX")
        self.assertIn("-Xss16m", command)
        self.assertLess(command.index("-Xss16m"), command.index("tlc2.TLC"))
        script = (check.TLA / "scripts/run-tlc.sh").read_text()
        self.assertIn("s/^jvm: //p", script)
        self.assertIn('"${JVM[@]}"', script)
        self.assertIn(r"s/^\\\* spec: //p", script)

    def test_a_cached_jdk_is_reinstalled_unless_its_stamp_names_the_pinned_archive(self):
        check = gate.tla_check
        key = (platform.system(), platform.machine())
        if key not in check.JDKS:
            self.skipTest(f"no pinned JDK for {key}")
        archive, digest = check.JDKS[key]
        inside = "Contents/Home/bin/java" if key[0] == "Darwin" else "bin/java"
        fetched = []

        def fetch(url, expected, destination):
            fetched.append(url.rsplit("/", 1)[1])
            destination.parent.mkdir(parents=True, exist_ok=True)
            if url == check.TLA_TOOLS["url"]:
                destination.write_bytes(b"jar")
                return
            with tarfile.open(destination, "w:gz") as bundle:
                data = b"#!/bin/sh\n"
                entry = tarfile.TarInfo(f"{check.JDK_RELEASE}/{inside}")
                entry.size = len(data)
                bundle.addfile(entry, io.BytesIO(data))

        with tempfile.TemporaryDirectory() as scratch, \
                mock.patch.dict(os.environ, {"XDG_CACHE_HOME": scratch}), \
                mock.patch.object(check, "fetch", fetch), \
                mock.patch.dict(check.TLA_TOOLS, {"sha256": hashlib.sha256(b"jar").hexdigest()}):
            home = Path(scratch) / "gents-tla" / check.JDK_RELEASE
            (home / inside).parent.mkdir(parents=True)
            (home / inside).write_text("left over by an interrupted install")
            java, _ = check.install()
            self.assertEqual(fetched, ["tla2tools.jar", archive])
            self.assertEqual(java, home / inside)
            self.assertEqual(java.read_text(), "#!/bin/sh\n")
            self.assertEqual((home / check.JDK_STAMP).read_text().strip(), digest)
            check.install()
            self.assertEqual(fetched, ["tla2tools.jar", archive])
            (home / check.JDK_STAMP).write_text("another archive\n")
            check.install()
            self.assertEqual(fetched, ["tla2tools.jar", archive, archive])

    def test_expectations_and_isolated_properties(self):
        check = gate.tla_check
        with tempfile.TemporaryDirectory() as scratch:
            cfg = Path(scratch) / "MCX.cfg"
            cfg.write_text("\\* expect: violates Live\nSPECIFICATION Spec\nINVARIANT TypeOK\nPROPERTY Live\n")
            self.assertEqual(check.expectation(cfg), ("violates Live", 2))
            cfg.write_text("\\* expect: violates Missing\nSPECIFICATION Spec\nINVARIANT TypeOK\n")
            with self.assertRaises(check.HeaderError):
                check.expectation(cfg)
            cfg.write_text("\\* expect: deadlock\nSPECIFICATION Spec\nCHECK_DEADLOCK FALSE\n")
            with self.assertRaises(check.HeaderError):
                check.expectation(cfg)
            cfg.write_text("SPECIFICATION Spec\n")
            with self.assertRaises(check.HeaderError):
                check.expectation(cfg)
        text = "\\* note\nCONSTANTS\n  N = 2\nSPECIFICATION Spec\nINVARIANT TypeOK\nPROPERTY A\nPROPERTY B\n"
        self.assertEqual(check.cfg_sections(text)["PROPERTY"], ["A", "B"])
        alone = check.without_checks(text, "B")
        self.assertEqual(check.cfg_sections(alone), {"CONSTANTS": ["N", "=", "2"], "SPECIFICATION": ["Spec"],
                                                     "PROPERTY": ["B"]})


class PipeDrain(unittest.TestCase):
    """A job's descendant that outlives it must not hold the gate on its pipe."""

    HOLDER = "import os,time; os._exit(0) if os.fork() else time.sleep(10)"
    LATE = "import os,time; os._exit(0) if os.fork() else (time.sleep(1), os.write(1, b'last line\\n'))"

    def run_as(self, code, job, idle=0.5):
        real_popen = subprocess.Popen

        def spawn(command, **kwargs):
            return real_popen(command if command[0] == "ps" else [sys.executable, "-c", code], **kwargs)

        output = io.StringIO()
        with mock.patch.object(gate.subprocess, "Popen", side_effect=spawn), \
                mock.patch.object(gate, "PIPE_DRAIN_IDLE", idle), \
                mock.patch.object(gate, "results", []), contextlib.redirect_stdout(output):
            passed = job()
            return passed, gate.results[-1][1], output.getvalue()

    def test_a_held_pipe_fails_a_cargo_job_without_hanging(self):
        passed, verdict, _ = self.run_as(self.HOLDER, lambda: gate.cargo_test("holder", [], expect_tests=False))
        self.assertFalse(passed)
        self.assertIn("output pipe still held by a descendant", verdict)

    def test_a_held_pipe_fails_a_nextest_job_without_hanging(self):
        passed, verdict, _ = self.run_as(self.HOLDER, lambda: gate.nextest(["run"], label="holder"))
        self.assertFalse(passed)
        self.assertIn("output pipe still held by a descendant", verdict)

    def test_late_output_from_a_descendant_is_kept(self):
        passed, verdict, output = self.run_as(self.LATE, lambda: gate.nextest(["run"], label="late"), idle=3.0)
        self.assertTrue(passed, verdict)
        self.assertIn("last line", output)

    def test_eof_keeps_a_partial_last_line(self):
        process = subprocess.Popen([sys.executable, "-c", "print('tail', end='')"], stdout=subprocess.PIPE)
        state = {}
        self.assertEqual(list(gate.output_lines(process, state)), [b"tail"])
        process.wait()
        process.stdout.close()
        self.assertNotIn("pipe_held", state)


REUSE = gate.load_reuse()
TREE = REUSE.tree(gate.ROOT)


def changed_blob(entries, path):
    """The tree with one file's content changed."""
    assert any(entry[0] == path for entry in entries), path
    return [(name, mode, "0" * 40 if name == path else blob) for name, mode, blob in entries]


def keys_of(selection, entries=TREE):
    return {unit: info["key"] for unit, info in gate.unit_keys(selection, MEMBERS, entries).items()}


def some_file(crate):
    directory = MEMBERS[crate][0] + "/"
    return next(path for path, _, _ in TREE if path.startswith(directory) and path.endswith(".rs"))


class ReuseKeys(unittest.TestCase):
    """A unit is skipped only if an identical input key passed before on the
    same platform: its key changes with every file the gate says can change it,
    with what the plan asks of it and with its platform, and with nothing else."""

    SELECTION = select("crates/gents-store/src/lib.rs", "apps/gents-desktop/package.json")
    LINT_PASS_UNITS = {"lint:check", "lint:clippy"}
    LINT_VARIANT_UNITS = {"lint-variants:live-e2e", "lint-variants:desktop-capabilities"}
    RUST = {*LINT_PASS_UNITS, *LINT_VARIANT_UNITS, "test:store", "test:session", "test:cli", "test:native"}
    TS = {"ts-packages", "ts-unit", "ts-mobile-perf", "ts-fuzz",
          *(f"ts-browser:{index}/{gate.BROWSER_SHARDS}" for index in range(1, gate.BROWSER_SHARDS + 1))}

    def changed_units(self, *paths):
        before = keys_of(self.SELECTION)
        entries = TREE
        for path in paths:
            entries = changed_blob(entries, path)
        after = keys_of(self.SELECTION, entries)
        return {unit for unit in before if before[unit] != after[unit]}

    def test_the_same_inputs_give_the_same_keys(self):
        self.assertEqual(keys_of(self.SELECTION),
                         keys_of(select("crates/gents-store/src/lib.rs", "apps/gents-desktop/package.json")))
        self.assertEqual(len(set(keys_of(self.SELECTION).values())), len(keys_of(self.SELECTION)))
        self.assertLessEqual(self.RUST | self.TS, set(keys_of(self.SELECTION)))

    def test_a_crate_change_changes_the_rust_units_and_formatting_but_not_the_frontend(self):
        for crate in ("gents-store", "gents-schemas", "gents-desktop-tauri"):
            with self.subTest(crate=crate):
                changed = self.changed_units(some_file(crate))
                self.assertLessEqual(self.RUST | {"fmt", "contract"}, changed)
                self.assertFalse(changed & self.TS)

    def test_a_frontend_change_changes_the_frontend_and_rust_units_but_not_formatting(self):
        changed = self.changed_units("apps/gents-desktop/package.json")
        self.assertLessEqual(self.TS | self.RUST | {"contract"}, changed)
        self.assertNotIn("fmt", changed)

    def test_an_inert_change_keeps_every_key(self):
        inert = [path for path, _, _ in TREE if gate.classify(path, MEMBERS) == {"inert"}]
        self.assertTrue(inert)
        for path in (inert[0], next(path for path in inert if path.startswith(".github/scripts/test-"))):
            with self.subTest(path=path):
                self.assertEqual(self.changed_units(path), set())

    def test_reporting_changes_preserve_product_pass_keys(self):
        self.assertEqual(self.changed_units(*gate.REPORTING_FILES), set())

    def test_build_inputs_and_the_gates_own_files_change_every_key(self):
        units = set(keys_of(self.SELECTION))
        for path in ("Makefile", ".github/workflows/ci.yml", "scripts/ci/gate.py",
                     "scripts/ci/reuse.py", ".github/actions/gate-record/action.yml"):
            with self.subTest(path=path):
                self.assertEqual(self.changed_units(path), units)

    def test_clippy_toml_and_rustfmt_toml_change_only_their_own_keys(self):
        self.assertEqual(self.changed_units("clippy.toml"), {"lint:clippy", "lint-variants:live-e2e"})
        before = keys_of(self.SELECTION)
        after = keys_of(self.SELECTION, [*TREE, ("rustfmt.toml", "100644", "1" * 40)])
        self.assertEqual({unit for unit in before if before[unit] != after[unit]}, {"fmt"})

    def test_rust_global_paths_keep_browser_bombadil_and_notary_keys_intact(self):
        full = select("crates/gents-store/src/lib.rs", "apps/gents-desktop/package.json",
                      ".github/scripts/notarize-staged-artifact.sh")
        before = keys_of(full)
        ui_and_notary = (self.TS - {"ts-packages"}) | {"notary-control"}
        for path in ("rust-toolchain.toml", ".cargo/config.toml"):
            with self.subTest(path=path):
                after = keys_of(full, changed_blob(TREE, path))
                changed = {unit for unit in before if before[unit] != after[unit]}
                self.assertLessEqual(self.RUST | {"fmt", "contract"}, changed)
                self.assertFalse(changed & (self.TS | {"notary-control"}), changed)
        for path in ("Cargo.toml", "Cargo.lock"):
            with self.subTest(path=path):
                after = keys_of(full, changed_blob(TREE, path))
                changed = {unit for unit in before if before[unit] != after[unit]}
                self.assertLessEqual(self.RUST | {"fmt", "contract", "ts-packages"}, changed)
                self.assertFalse(changed & ui_and_notary, changed)

    def test_a_new_file_in_a_closure_changes_the_key(self):
        before = keys_of(self.SELECTION)
        after = keys_of(self.SELECTION, [*TREE, (MEMBERS["gents-store"][0] + "/src/new.rs", "100644", "1" * 40)])
        self.assertNotEqual(before["test:store"], after["test:store"])
        self.assertEqual(before["ts-unit"], after["ts-unit"])

    def test_what_the_plan_asks_and_the_platform_are_in_the_key(self):
        selection = json.loads(json.dumps(self.SELECTION))
        entry = next(entry for entry in selection["matrix"] if entry["job"] == "test:store")
        base = keys_of(selection)["test:store"]
        entry["runs_on"] = ROLES["macos"]["labels"]
        self.assertNotEqual(keys_of(selection)["test:store"], base)
        entry["runs_on"] = [*ROLES["portable"]["labels"], "ci-pr", ROLES["portable"]["host_groups"][-1]]
        self.assertEqual(keys_of(selection)["test:store"], base, "routing labels other than the platform")
        entry["vera"] = "" if entry["vera"] else "gents-store"
        self.assertNotEqual(keys_of(selection)["test:store"], base)
        lint_check = keys_of(selection)["lint:check"]
        lint_clippy = keys_of(selection)["lint:clippy"]
        live = keys_of(selection)["lint-variants:live-e2e"]
        desktop = keys_of(selection)["lint-variants:desktop-capabilities"]
        live_entry = next(entry for entry in selection["lint_variants"] if entry["variant"] == "live-e2e")
        live_entry["packages"] = ["gents-cli"]
        self.assertNotEqual(keys_of(selection)["lint-variants:live-e2e"], live)
        self.assertEqual(keys_of(selection)["lint-variants:desktop-capabilities"], desktop)
        self.assertEqual(keys_of(selection)["lint:check"], lint_check, "a check the lint job does not run")
        self.assertEqual(keys_of(selection)["lint:clippy"], lint_clippy, "a check the lint job does not run")

    def test_a_pull_request_and_its_queue_entry_agree_when_nothing_else_changed(self):
        with mock.patch.dict(os.environ, {"GATE_EVENT": "pull_request"}):
            pull = keys_of(select("crates/gents-cli/src/main.rs"))
        with mock.patch.dict(os.environ, {"GATE_EVENT": "merge_group"}):
            queue = keys_of(select("crates/gents-cli/src/main.rs"))
        # A pull request runs the queue's checks, the Vera ones included.
        self.assertEqual(pull, queue)

    def test_every_selected_job_but_a_shard_is_made_of_units(self):
        selection = sharded(1, everything=True)
        jobs = {info["job"] for info in gate.unit_keys(selection, MEMBERS, TREE).values()}
        self.assertEqual(jobs, set(selection["jobs"]) - {f"shard:{gate.ARCHIVE}"})
        units = gate.unit_keys(sharded(3, everything=True), MEMBERS, TREE)
        self.assertNotIn(f"build:{gate.ARCHIVE}", {info["job"] for info in units.values()})

    def test_each_unit_names_the_platform_its_job_runs_on(self):
        keys = gate.unit_keys(select(everything=True), MEMBERS, TREE)
        for lint_pass in gate.LINT_PASSES:
            self.assertEqual(keys[f"lint:{lint_pass}"]["platform"], "Linux/X64")
        variants = gate.unit_keys(select("crates/gents-loop/src/lib.rs", tier="draft"), MEMBERS, TREE)
        for variant in gate.LINT_VARIANTS:
            self.assertEqual(variants[f"lint-variants:{variant}"]["platform"], "Linux/X64")
        self.assertEqual(keys["lean-contract"]["platform"], "Linux/X64")
        self.assertEqual(keys["contract"]["platform"], "Linux/X64")
        self.assertEqual(keys["notary-control"]["platform"], "macOS/ARM64")
        self.assertEqual(keys["fmt"]["platform"], "Linux/X64")
        self.assertEqual(keys["ts-unit"]["platform"], "Linux/X64")
        self.assertEqual(keys["test:native"]["platform"], "macOS/ARM64")
        self.assertEqual(REUSE.platform("macos-latest"), "macOS/ARM64")


class ReuseStore(unittest.TestCase):
    REPOSITORY_ID = 7

    def artifact(self, run, head=REPOSITORY_ID, expired=False):
        return {"expired": expired, "workflow_run": {"id": run, "repository_id": self.REPOSITORY_ID,
                                                     "head_repository_id": head}}

    def test_only_a_live_record_of_this_repositorys_code_is_believed(self):
        self.assertIsNone(REUSE.trusted_run([]))
        self.assertIsNone(REUSE.trusted_run([self.artifact(1, head=99)]))
        self.assertIsNone(REUSE.trusted_run([self.artifact(2, expired=True)]))
        self.assertEqual(REUSE.trusted_run([self.artifact(1, head=99), self.artifact(3)]), 3)

    def test_a_failed_lookup_is_a_miss(self):
        with mock.patch.object(REUSE.subprocess, "run", side_effect=subprocess.CalledProcessError(1, "gh")), \
                contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(REUSE.lookup("o/r", ["a", "b"]), {})

    def test_a_pass_is_recorded_only_on_the_platform_its_key_names(self):
        info = {"key": "k" * 64, "platform": "Linux/X64", "job": "fmt"}
        with tempfile.TemporaryDirectory() as directory, contextlib.redirect_stdout(io.StringIO()):
            environment = {"RUNNER_OS": "macOS", "RUNNER_ARCH": "ARM64", "RUNNER_TEMP": directory}
            self.assertIsNone(REUSE.record("fmt", info, environment))
            self.assertIsNone(REUSE.record("fmt", None, environment))
            environment.update(RUNNER_OS="Linux", RUNNER_ARCH="X64", GITHUB_RUN_ID="5")
            name, path = REUSE.record("fmt", info, environment)
            self.assertEqual(name, "gate-pass-" + info["key"])
            self.assertEqual(json.loads((Path(path) / "record.json").read_text())["run_id"], "5")


class ReusePlan(unittest.TestCase):
    def reused(self, selection, units):
        keys = gate.unit_keys(selection, MEMBERS, TREE)
        found = {keys[unit]["key"]: 42 for unit in units}
        with mock.patch.object(REUSE, "lookup", lambda repository, wanted: found):
            return gate.apply_reuse(selection, MEMBERS, True, "o/r", TREE)

    def test_a_reused_unit_leaves_its_matrix_and_a_wholly_reused_job_does_not_run(self):
        selection = self.reused(
            sharded(1, everything=True), {"test:native", "ts-unit", "lint:check", "lint:clippy", "lint-variants:wasi"}
        )
        self.assertNotIn("test:native", {entry["job"] for entry in selection["matrix"]})
        self.assertIn("test:macos-only", {entry["job"] for entry in selection["matrix"]})
        self.assertEqual([entry["unit"] for entry in selection["desktop_ui"]],
                         ["ts-mobile-perf",
                          *(f"ts-browser:{index}/{gate.BROWSER_SHARDS}" for index in range(1, gate.BROWSER_SHARDS + 1))])
        self.assertEqual(selection["lint_passes"], [])
        self.assertEqual([entry["variant"] for entry in selection["lint_variants"]],
                         ["live-e2e", "desktop-capabilities"])
        self.assertIn("lint-variants", selection["run"])
        self.assertEqual(set(selection["jobs"]) - set(selection["run"]), {"test:native", "ts-unit", "lint"})
        self.assertEqual(gate.reused_jobs(selection), {"test:native", "ts-unit", "lint"})
        # Reusing only lint:check still runs lint:clippy.
        partial_lint = self.reused(sharded(1, everything=True), {"lint:check"})
        self.assertEqual([entry["unit"] for entry in partial_lint["lint_passes"]], ["lint:clippy"])
        self.assertIn("lint", partial_lint["run"])
        self.assertNotIn("lint", gate.reused_jobs(partial_lint))
        everything = sharded(1, everything=True)
        all_variants_reused = self.reused(everything, {entry["unit"] for entry in everything["lint_variants"]})
        self.assertEqual(all_variants_reused["lint_variants"], [])
        self.assertNotIn("lint-variants", all_variants_reused["run"])
        self.assertIn("lint-variants", gate.reused_jobs(all_variants_reused))

    def test_the_vera_jobs_are_reused_apart_from_the_build(self):
        for count in (1, 6):
            with self.subTest(count=count):
                planned = sharded(count, everything=True)
                builds = [entry["unit"] for entry in planned["archives"]]
                keys = gate.unit_keys(planned, MEMBERS, TREE)
                self.assertEqual({unit: info["job"] for unit, info in keys.items() if unit.startswith("vera:")},
                                 {"vera:portable:1": "vera:portable", "vera:portable:2": "vera:portable"})
                one = self.reused(sharded(count, everything=True), {"vera:portable:1"})
                self.assertEqual([entry["unit"] for entry in one["vera"]], ["vera:portable:2"])
                self.assertIn("vera:portable", one["run"])
                both = self.reused(sharded(count, everything=True), {"vera:portable:1", "vera:portable:2"})
                self.assertEqual(both["vera"], [])
                self.assertEqual(gate.reused_jobs(both), {"vera:portable"})
                self.assertEqual(set(both["jobs"]) - set(both["run"]), {"vera:portable"})
                self.assertEqual(([entry["unit"] for entry in both["archives"]], both["shards"]),
                                 (builds, planned["shards"]))
                needs = Verdict().needs(both, vera="skipped")
                self.assertEqual(gate.verdict(needs), [])
                needs = Verdict().needs(one, vera="skipped")
                self.assertEqual(gate.verdict(needs), ["vera: the plan selected vera:portable but it was skipped"])

    def test_record_mode_looks_nothing_up(self):
        with mock.patch.object(REUSE, "lookup", side_effect=AssertionError("looked up")):
            selection = gate.apply_reuse(select(everything=True), MEMBERS, False, "o/r", TREE)
        self.assertEqual(selection["run"], selection["jobs"])
        self.assertFalse(any(info["run"] for info in selection["reuse"].values()))

    def test_the_gate_passes_a_skipped_job_only_when_every_unit_was_reused(self):
        selection = self.reused(select("crates/gents-store/src/lib.rs"), {"test:store", "lint:check", "lint:clippy"})
        needs = {name: {"result": "success"} for name in gate.ALWAYS}
        needs.update({name: {"result": "success"} for name in set(gate.WORKFLOW_JOBS.values()) | set(gate.MATRIX_JOBS)})
        needs["plan"]["outputs"] = {"plan": json.dumps(selection)}
        needs["lint"] = {"result": "skipped"}
        self.assertEqual(gate.verdict(needs), [])
        partial = self.reused(select("crates/gents-store/src/lib.rs"), {"test:store", "lint:check"})
        needs["plan"]["outputs"] = {"plan": json.dumps(partial)}
        self.assertEqual(gate.verdict(needs), ["lint: the plan selected lint but it was skipped"])
        needs["lint"] = {"result": "success"}
        needs["test"] = {"result": "failure"}
        self.assertTrue(any(problem.startswith("test:") for problem in gate.verdict(needs)))
        report = gate.reuse_report(selection, "o/r")
        self.assertIn("| `test:store` | reused [run 42](", report)
        self.assertIn("| `test:cli` | ran |", report)

    def test_only_pull_requests_and_queue_entries_look_up(self):
        step = CI.split("- name: Select gate jobs", 1)[1].split("\n      - ", 1)[0]
        mode = re.search(r"GATE_REUSE: >-\n((?:            .*\n)+)", step).group(1)
        self.assertEqual(" ".join(mode.split()), "${{ (github.event_name == 'pull_request' || "
                         "github.event_name == 'merge_group') && 'lookup' || 'record' }}")
        self.assertIn("actions: read", workflow_jobs(CI)["plan"])

    def test_every_job_that_runs_a_unit_records_it_last(self):
        jobs = workflow_jobs(CI)
        for job in sorted(set(gate.WORKFLOW_JOBS.values()) | {"test", "build"}):
            with self.subTest(job=job):
                steps = jobs[job].split("\n      - ")
                self.assertIn("uses: ./.github/actions/gate-record", steps[-1])
                self.assertIn("if: success()", steps[-1])
        action = (gate.ROOT / ".github/actions/gate-record/action.yml").read_text()
        self.assertIn("github.event.pull_request.head.repo.full_name == github.repository", action)
        self.assertIn(f"retention-days: {REUSE.RETENTION_DAYS}", action)
        self.assertIn("matrix: ${{ fromJSON(needs.plan.outputs.desktop_ui) }}", jobs["desktop-ui"])
        self.assertIn("matrix: ${{ fromJSON(needs.plan.outputs.lint_variants) }}", jobs["lint-variants"])


class LatencyArtifactName(unittest.TestCase):
    """The ci-latency upload name sanitizes what GitHub bans (W53).

    GitHub artifact names may not contain space, " , : < > | ? * \\ / or
    leading/trailing whitespace, and may not be empty (256 characters max).
    """

    def assert_safe(self, name):
        self.assertTrue(name)
        self.assertEqual(name, name.strip())
        self.assertNotIn(name, {" ", '"', ",", ":", "<", ">", "|", "?", "*", "\\", "/"})
        self.assertNotRegex(name, r'[\s",:<>|?*/\\]')
        self.assertLessEqual(len(name), 256)

    def test_plan_unit_keys_produce_safe_names(self):
        # Every unit key the plan can emit, including the colon and slash
        # forms that motivated the sanitizer.
        for unit in ("fmt", "lint", "lint:check", "lint:clippy", "contract", "ts-unit", "ts-mobile-perf", "test:store",
                     "test:cli@macos", *(f"lint-variants:{variant}" for variant in gate.LINT_VARIANTS),
                     "build:portable", "build:portable:3", "build:portable:vera-1", "build:portable:vera-2",
                     "shard:portable:2", "ts-browser:1/3", ' lint ', "ts\"fuzz", "ts<unit>", "ts|fuzz?",
                     "ts*fuzz\\x", "a,b", "a:b:c", "  ", "-"):
            with self.subTest(unit=unit):
                self.assert_safe(gate.latency_artifact_name(unit))

    def test_colon_and_slash_become_dashes(self):
        self.assertEqual(gate.latency_artifact_name("build:portable:3"), "ci-latency-build-portable-3")
        self.assertEqual(gate.latency_artifact_name("ts-browser:1/3"), "ci-latency-ts-browser-1-3")
        self.assertEqual(gate.latency_artifact_name("fmt"), "ci-latency-fmt")

    def test_action_delegates_to_gate(self):
        # The action must not rebuild the name in YAML: it stages with
        # gate.py's latency-sample command, and the upload consumes its output.
        action = (gate.ROOT / ".github/actions/gate-record/action.yml").read_text()
        self.assertIn("python3 scripts/ci/gate.py latency-sample", action)
        self.assertIn("name: ${{ steps.latency.outputs.name }}", action)


class PortableFeatureParity(unittest.TestCase):
    """Non-vera portable partitions keep workspace, core, and gents-pack features aligned for kache reuse."""

    TARGET = "x86_64-unknown-linux-gnu"
    CORE_THIRD_PARTY = ("defra-node", "tokio", "edge", "aws-lc-rs", "axum", "tower", "tracing-subscriber")

    def resolved_features(self, packages):
        selection = gate.build_arguments(packages)
        arguments = [
            arg for index, arg in enumerate(selection)
            if arg != "--cargo-profile" and (index == 0 or selection[index - 1] != "--cargo-profile")
        ]
        result = subprocess.run(
            ["cargo", "tree", "--locked", "--offline", "--target", self.TARGET,
             "-e", "normal,dev", "--prefix", "none", "-f", "{p}\t{f}", *arguments],
            cwd=gate.ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        if result.returncode != 0:
            if "--offline" in result.stderr or "offline mode" in result.stderr:
                self.skipTest("cargo offline cache unavailable on this runner")
            self.fail(f"cargo tree failed for {packages}: {result.stderr}")
        resolved = {}
        for raw_line in result.stdout.splitlines():
            line = raw_line.rstrip("\r\n")
            if not line or line.lstrip().startswith("[") or "\t" not in line:
                continue
            package, features = line.split("\t", 1)
            package = package.replace(" (*)", "").strip()
            features = features.replace(" (*)", "").strip()
            resolved.setdefault(package, set()).add(features)
        return {package: " | ".join(sorted(feats)) for package, feats in resolved.items()}

    def test_full_portable_partitions_share_unified_features(self):
        with mock.patch.dict(os.environ, {
            "GATE_FALLBACK": "",
            "GATE_FORK": "",
            "GATE_RUNNER_OVERRIDES": "",
            "GATE_EVENT": "",
            "GATE_TIER": "",
        }):
            selection = sharded(1, everything=True)
        partitions = [entry for entry in selection["archives"] if entry.get("packages")]
        self.assertGreaterEqual(len(partitions), 2)
        by_partition = {f"P{entry['partition']}": self.resolved_features(entry["packages"].split())
                        for entry in partitions}
        vera_leaks = [
            f"{part}: {pkg}"
            for part, resolved in sorted(by_partition.items())
            for pkg in resolved
            if pkg.split(" ", 1)[0] == "vera"
        ]
        self.assertEqual(vera_leaks, [], f"non-vera portable partition pulls vera: {vera_leaks}")
        all_packages = sorted({pkg for resolved in by_partition.values() for pkg in resolved})
        core_divergences = []
        for pkg in all_packages:
            name = pkg.split(" ", 1)[0]
            if name not in MEMBERS and name not in self.CORE_THIRD_PARTY:
                continue
            variants = {}
            for part, resolved in by_partition.items():
                if pkg in resolved:
                    variants.setdefault(resolved[pkg], []).append(part)
            if len(variants) > 1:
                core_divergences.append(f"{pkg.split(' (', 1)[0]}: {variants}")
        self.assertEqual(core_divergences, [],
                         "workspace/core feature divergence across portable partitions:\n" + "\n".join(core_divergences))
        pack_partitions = [part for part, resolved in sorted(by_partition.items())
                           if any(pkg.startswith("gents-pack ") for pkg in resolved)]
        self.assertGreaterEqual(len(pack_partitions), 2)
        pack_divergences = []
        for pkg in sorted({pkg for part in pack_partitions for pkg in by_partition[part]}):
            variants = {}
            for part in pack_partitions:
                if pkg in by_partition[part]:
                    variants.setdefault(by_partition[part][pkg], []).append(part)
            if len(variants) > 1:
                pack_divergences.append(f"{pkg.split(' (', 1)[0]}: {variants}")
        self.assertEqual(pack_divergences, [],
                         "feature divergence across gents-pack portable partitions:\n" + "\n".join(pack_divergences))


if __name__ == "__main__":
    unittest.main()

import contextlib
import io
import json
import os
import platform
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import tla_check

TABLE = """---- MODULE LeanDecision_Replay ----
EXTENDS TLC

disposition_table ==
  (<<FALSE>> :> "idle"
   @@ <<TRUE>> :> "retry")

disposition(flag) ==
  disposition_table[<<flag>>]
====
"""
LOCAL_TABLE = """---- MODULE LeanDecision_Packs_Install ----
EXTENDS TLC

admit_table ==
  (<<FALSE>> :> FALSE
   @@ <<TRUE>> :> TRUE)

admit(flag) ==
  admit_table[<<flag>>]
====
"""
SPEC = """---- MODULE Downstream ----
\\* lean: Replay.disposition, Packs.Install.admit
\\* crates: none
\\* models: Packs.Install.plan
EXTENDS LeanDecision_Replay, LeanDecision_Packs_Install
VARIABLE state
Init == state = "idle"
Next == admit(TRUE) /\\ state' = disposition(state = "idle")
Spec == Init /\\ [][Next]_state
TypeOK == state \\in {"idle", "retry"}
====
"""


def tools_installed():
    cache = tla_check.cache_dir()
    darwin = platform.system() == "Darwin"
    java = cache / tla_check.JDK_RELEASE / ("Contents/Home/bin/java" if darwin else "bin/java")
    return java.exists() and (cache / f"tla2tools-{tla_check.TLA_TOOLS['version']}.jar").exists()


class Downstream(unittest.TestCase):
    """A repository outside this one whose spec reads a table of this one's from a library directory."""

    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = root = Path(scratch.name).resolve()
        self.tla, self.library = root / "packs/proofs/tla", root / "gents/tla/generated"
        self.proofs, self.results = root / "packs/proofs/Packs", root / "results"
        for directory in (self.tla / "generated", self.library, self.proofs):
            directory.mkdir(parents=True)
        (root / "packs/.git").mkdir()
        (self.library / "LeanDecision_Replay.tla").write_text(TABLE)
        (self.library / "Unread.tla").write_text("---- MODULE Unread ----\n====\n")
        (self.tla / "generated/LeanDecision_Packs_Install.tla").write_text(LOCAL_TABLE)
        (self.tla / "Downstream.tla").write_text(SPEC)
        (self.tla / "MCDownstream.tla").write_text("---- MODULE MCDownstream ----\nEXTENDS Downstream\n====\n")
        (self.tla / "MCDownstream.cfg").write_text("\\* expect: holds\nSPECIFICATION Spec\nINVARIANT TypeOK\n")
        (self.proofs / "Install.lean").write_text("namespace Packs.Install\ndef plan : Nat := 0\nend Packs.Install\n")
        self.schemas = []
        for name, key in (("gents", "replay_disposition"), ("packs", "packs_install_admit")):
            self.schemas.append(root / f"{name}.schema.json")
            self.schemas[-1].write_text(json.dumps({"functions": {key: {}}}))
        self.cfg = self.tla / "MCDownstream.cfg"

    def invoke(self, command, *extra, where=None):
        """The command's exit status and output, read from the command line as a caller gives it."""
        where = ["--tla-dir", str(self.tla), "--library-dir", str(self.library)] if where is None else where
        argv = ["tla_check.py", command, *where, *extra]
        output, status = io.StringIO(), None
        with mock.patch("sys.argv", argv), mock.patch.object(tla_check, "results_dir", lambda: self.results), \
                mock.patch.dict(os.environ) as environment, \
                contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            environment.pop("GITHUB_STEP_SUMMARY", None)
            try:
                tla_check.main()
            except SystemExit as stop:
                status = stop.code
        return status, output.getvalue()

    def check_headers(self):
        flags = [flag for schema in self.schemas for flag in ("--schema", str(schema))]
        return self.invoke("check-headers", *flags, "--proofs-dir", str(self.proofs), "--no-workspace-crates")

    def test_headers_pass_against_a_library_table_two_schemas_and_downstream_lean(self):
        status, output = self.check_headers()
        self.assertEqual((status, output), (0, "tla: 1 specs and 1 configurations checked, 0 problems\n"))

    def test_headers_need_the_schema_the_proofs_and_the_library_that_hold_what_a_spec_names(self):
        status, output = self.invoke("check-headers", "--schema", str(self.schemas[0]), "--proofs-dir",
                                     str(self.library), "--no-workspace-crates")
        self.assertEqual(status, 1)
        self.assertIn("Packs.Install.admit is not in the conformance snapshot", output)
        self.assertIn("models Packs.Install.plan, which no Lean source declares", output)
        (self.library / "LeanDecision_Replay.tla").unlink()
        self.assertIn("extends LeanDecision_Replay, which is not generated", self.check_headers()[1])

    def test_a_library_table_is_held_to_the_lean_line_and_the_spec_operators(self):
        spec = self.tla / "Downstream.tla"
        spec.write_text(SPEC.replace("Replay.disposition, ", "").replace("====\n", "disposition_table == 1\n====\n"))
        status, output = self.check_headers()
        self.assertEqual(status, 1)
        self.assertIn("extends LeanDecision_Replay but names none of its owners", output)
        self.assertIn("redefines ['disposition_table'] from generated LeanDecision_Replay", output)

    def test_a_definition_after_the_closing_line_of_a_module_defines_nothing(self):
        table = self.library / "LeanDecision_Replay.tla"
        table.write_text(TABLE + "other(flag) == flag\n")
        self.assertEqual(tla_check.definitions(table), {"disposition_table", "disposition"})
        self.schemas[0].write_text(json.dumps({"functions": {"replay_disposition": {}, "replay_other": {}}}))
        (self.tla / "Downstream.tla").write_text(SPEC.replace("Replay.disposition", "Replay.disposition, Replay.other"))
        status, output = self.check_headers()
        self.assertEqual(status, 1)
        self.assertIn("names Replay.other but LeanDecision_Replay does not define other", output)
        (self.tla / "Downstream.tla").write_text(SPEC + "disposition_table == 1\n")
        self.assertEqual(self.check_headers()[0], 0)

    def test_a_named_owner_missing_from_a_library_table_is_refused(self):
        self.schemas[0].write_text(json.dumps({"functions": {"replay_disposition": {}, "replay_other": {}}}))
        spec = self.tla / "Downstream.tla"
        spec.write_text(SPEC.replace("Replay.disposition", "Replay.disposition, Replay.other"))
        status, output = self.check_headers()
        self.assertEqual(status, 1)
        self.assertIn("names Replay.other but LeanDecision_Replay does not define other", output)

    def test_a_crate_is_refused_without_a_workspace(self):
        spec = self.tla / "Downstream.tla"
        spec.write_text(SPEC.replace("crates: none", "crates: packs-runner"))
        self.assertIn("packs-runner is not a workspace package", self.check_headers()[1])
        self.assertEqual(tla_check.workspace_members(self.tla), set())

    def test_a_local_module_named_like_a_library_module_is_refused(self):
        shadow = self.tla / "generated/LeanDecision_Replay.tla"
        shadow.write_text(TABLE)
        status, output = self.check_headers()
        self.assertEqual(status, 1)
        self.assertIn(f"LeanDecision_Replay.tla: {shadow} shadows {self.library / 'LeanDecision_Replay.tla'}",
                      output)

    def test_a_module_in_two_searched_directories_is_refused_before_tlc_runs(self):
        (self.tla / "generated/LeanDecision_Packs_Install.tla").rename(self.tla / "generated/MCShared.tla")
        beside, generated = self.tla / "MCShared.tla", self.tla / "generated/MCShared.tla"
        beside.write_text("---- MODULE MCShared ----\n====\n")
        collision = f"MCShared.tla: {beside} shadows {generated}"
        self.assertEqual(tla_check.shadowed_modules(self.tla, (self.library,)), [collision])
        status, output = self.check_headers()
        self.assertEqual(status, 1)
        self.assertIn(collision, output)
        with mock.patch.object(tla_check, "install", side_effect=AssertionError("TLC must not run")), \
                mock.patch.object(tla_check, "recall", side_effect=AssertionError("no outcome may be recalled")):
            status, output = self.invoke("run", "--all")
        self.assertEqual((status, output), (1, f"tla: {collision}\n"))

    def test_a_table_beside_the_spec_resolves_as_tlc_resolves_it(self):
        (self.tla / "generated/LeanDecision_Packs_Install.tla").unlink()
        self.assertIn("extends LeanDecision_Packs_Install, which is not generated", self.check_headers()[1])
        (self.tla / "MCTables.tla").write_text(LOCAL_TABLE)
        (self.tla / "Downstream.tla").write_text(SPEC.replace("LeanDecision_Packs_Install", "MCTables"))
        self.assertEqual(tla_check.definitions(self.tla / "MCTables.tla"), {"admit_table", "admit"})
        self.assertNotIn("is not generated", self.check_headers()[1])

    def test_a_path_a_flag_names_must_exist(self):
        missing, files = self.root / "missing", self.root / "changed"
        files.write_text("")
        for flag, kind in (("--tla-dir", "directory"), ("--library-dir", "directory"),
                           ("--schema", "file"), ("--proofs-dir", "directory")):
            where = [flag, str(missing)] if flag == "--tla-dir" else ["--tla-dir", str(self.tla), flag, str(missing)]
            for command in (["check-headers"], ["run", "--all"], ["select", "--files", str(files)]):
                with self.subTest(flag=flag, command=command[0]):
                    status, _ = self.invoke(*command, where=where)
                    self.assertEqual(status, f"tla: {flag} {missing} is not a {kind}")
        self.assertEqual(self.invoke("check-headers", "--schema", str(self.tla))[0],
                         f"tla: --schema {self.tla} is not a file")

    def test_a_header_bound_config_checks_the_spec_its_header_names(self):
        (self.tla / "MCBound.cfg").write_text("\\* spec: Downstream\n\\* expect: holds\n"
                                              "SPECIFICATION Spec\nINVARIANT TypeOK\n")
        status, output = self.check_headers()
        self.assertEqual(status, 0, output)
        self.assertIn("1 specs and 2 configurations checked", output)
        cfg = self.tla / "MCBound.cfg"
        self.assertEqual(tla_check.header_spec(cfg), "Downstream")
        self.assertEqual(tla_check.checked_module(cfg), "Downstream")
        self.assertEqual(tla_check.expectation(cfg), tla_check.Expect("holds", 2))
        self.assertEqual(list(tla_check.resolved_modules(cfg, self.tla)),
                         ["local/Downstream.tla", "local/generated/LeanDecision_Packs_Install.tla"])

    def test_a_header_bound_config_is_selected_with_its_spec(self):
        (self.tla / "MCBound.cfg").write_text("\\* spec: Downstream\n\\* expect: holds\n"
                                              "SPECIFICATION Spec\nINVARIANT TypeOK\n")
        files = self.tla.parent / "changed"
        files.write_text("proofs/tla/MCBound.cfg\n")
        self.assertEqual(self.invoke("select", "--files", str(files), "--proofs-dir", str(self.proofs)),
                         (None, "Downstream\n"))

    def test_a_config_neither_named_after_a_module_nor_by_a_spec_line_is_refused(self):
        (self.tla / "MCOrphan.cfg").write_text("\\* expect: holds\nSPECIFICATION Spec\n")
        self.assertIn("no module MCOrphan.tla and no `\\* spec: <Spec>` line", self.check_headers()[1])
        (self.tla / "MCOrphan.cfg").write_text("\\* spec: Nowhere\n\\* expect: holds\nSPECIFICATION Spec\n")
        self.assertIn("spec Nowhere is not a spec here", self.check_headers()[1])

    def test_run_all_fails_when_it_finds_no_configuration(self):
        empty = self.root / "empty"
        empty.mkdir()
        status, _ = self.invoke("run", "--all", where=["--tla-dir", str(empty)])
        self.assertEqual(status, f"tla: --all found no configuration in {empty}")
        unchanged = self.root / "unchanged"
        unchanged.write_text("")
        self.assertEqual(self.invoke("run", "--files", str(unchanged)), (0, "tla: no configuration selected\n"))

    def test_a_comment_delimiter_in_a_string_hides_no_import(self):
        module = self.tla / "MCDownstream.tla"
        module.write_text("---- MODULE MCDownstream ----\nEXTENDS Downstream\n"
                          'open == "(*" \\* "\nINSTANCE Unread\nclose == "*)"\n'
                          '(* INSTANCE Outer (* INSTANCE Inner *) INSTANCE Tail *)\n'
                          'escaped == "\\"(*"\nafter == 1\n====\n')
        self.assertEqual(tla_check.extends(module), ["Downstream", "Unread"])
        self.assertEqual(tla_check.definitions(module), {"open", "close", "escaped", "after"})
        self.assertEqual(tla_check.cfg_sections('CONSTANT Open = "(*"\nINVARIANT TypeOK \\* "*)"\n'),
                         {"CONSTANTS": ["Open", "=", '"(*"'], "INVARIANT": ["TypeOK"]})
        libraries = (self.library,)
        self.assertIn("lib/0/Unread.tla", tla_check.resolved_modules(self.cfg, self.tla, libraries))
        key = tla_check.result_key(self.cfg, self.tla, libraries)
        (self.library / "Unread.tla").write_text("---- MODULE Unread ----\nx == 1\n====\n")
        self.assertNotEqual(tla_check.result_key(self.cfg, self.tla, libraries), key)

    def test_the_result_key_follows_a_java_operator_override(self):
        libraries = (self.library,)
        keys = [tla_check.result_key(self.cfg, self.tla, libraries)]
        for directory in (self.library, self.tla / "generated", self.tla):
            for body in (b"first", b"second"):
                (directory / "LeanDecision_Replay.class").write_bytes(body)
                keys.append(tla_check.result_key(self.cfg, self.tla, libraries))
        self.assertEqual(len(set(keys)), 7)

    def test_the_result_key_follows_every_module_tlc_reads_from_a_library(self):
        libraries = (self.library,)
        self.assertEqual(list(tla_check.resolved_modules(self.cfg, self.tla, libraries)),
                         ["lib/0/LeanDecision_Replay.tla", "local/Downstream.tla", "local/MCDownstream.tla",
                          "local/generated/LeanDecision_Packs_Install.tla"])
        key = tla_check.result_key(self.cfg, self.tla, libraries)
        (self.library / "Unread.tla").write_text("---- MODULE Unread ----\nx == 1\n====\n")
        self.assertEqual(tla_check.result_key(self.cfg, self.tla, libraries), key)
        (self.library / "LeanDecision_Replay.tla").write_text(TABLE.replace("retry", "abort"))
        changed = tla_check.result_key(self.cfg, self.tla, libraries)
        self.assertNotEqual(changed, key)
        earlier = self.library.with_name("earlier")
        earlier.mkdir()
        (earlier / "LeanDecision_Replay.tla").write_text(TABLE.replace("retry", "abort"))
        self.assertNotEqual(tla_check.result_key(self.cfg, self.tla, (earlier, self.library)), changed)
        self.assertNotEqual(tla_check.result_key(self.cfg, self.tla), changed)

    def test_the_trace_key_follows_the_run_the_sample_the_spec_and_the_trace_scripts(self):
        def key(sample=None):
            return tla_check.trace_key("Downstream", self.cfg, sample, self.tla)
        keys = [key(), key((23, 20, 2, 0)), key((23, 20, 2, 2)), key((24, 20, 2, 0))]
        (self.tla / "MCDownstream.tla").write_text("---- MODULE MCDownstream ----\nEXTENDS Downstream\nx == 1\n====\n")
        keys.append(key())
        self.cfg.write_text(self.cfg.read_text() + "CHECK_DEADLOCK FALSE\n")
        keys.append(key())
        (self.tla / "Downstream.tla").write_text(SPEC.replace("====\n", "\\* trace actors: Next => state\n====\n"))
        keys.append(key())
        self.assertEqual(key(), keys[-1])
        read = Path.read_bytes
        for script in ("tlc_trace.py", "tlc_simulation.py"):
            with mock.patch.object(Path, "read_bytes",
                                   lambda path, script=script: read(path) + (b"#" if path.name == script else b"")):
                keys.append(key())
        self.assertEqual(len(set(keys)), 9)

    def test_a_trace_record_is_read_only_as_a_whole_digest_of_each_expected_file(self):
        names = ["MCDownstream.sample-1.json", "MCDownstream.sample-2.json"]
        whole = {name: str(index) * 64 for index, name in enumerate(names)}
        self.assertIsNone(tla_check.recall_traces("absent", names, self.results))
        tla_check.write_record("key", {"traces": whole}, self.results)
        self.assertEqual(tla_check.recall_traces("key", names, self.results), whole)
        self.assertIsNone(tla_check.recall("key", self.results))
        tla_check.record("outcome", tla_check.Outcome("holds", 2), self.results)
        self.assertIsNone(tla_check.recall_traces("outcome", names, self.results))
        for expected in (names[:1], [*names, "MCDownstream.sample-3.json"], ["MCDownstream.json", names[1]], []):
            self.assertIsNone(tla_check.recall_traces("key", expected, self.results), expected)
        for damaged in ({}, [], None, dict.fromkeys(names, 1), dict.fromkeys(names, ""), dict.fromkeys(names, "0" * 63),
                        dict.fromkeys(names, "0" * 65), dict.fromkeys(names, "A" * 64), dict.fromkeys(names, "g" * 64),
                        {names[0]: whole[names[0]]}, {**whole, "MCExtra.json": "0" * 64}):
            tla_check.write_record("key", {"traces": damaged}, self.results)
            self.assertIsNone(tla_check.recall_traces("key", names, self.results), damaged)
        self.assertIsNone(tla_check.recall_traces("key", [], self.results))
        for torn in ("{", "[]", '{"traces"'):
            (self.results / "key.json").write_text(torn)
            self.assertIsNone(tla_check.recall_traces("key", names, self.results), torn)

    def test_selection_reads_the_downstream_repository(self):
        files = self.tla.parent / "changed"
        files.write_text("proofs/tla/generated/LeanDecision_Packs_Install.tla\n")
        self.assertEqual(self.invoke("select", "--files", str(files), "--proofs-dir", str(self.proofs)),
                         (None, "Downstream\n"))
        files.write_text("proofs/Packs/Install.lean\n")
        self.assertEqual(self.invoke("select", "--files", str(files), "--proofs-dir", str(self.proofs)),
                         (None, "Downstream\n"))

    def test_a_library_module_inside_the_repository_selects_the_specs_that_read_it(self):
        files = self.root / "changed"

        def selected(*paths):
            files.write_text("".join(path + "\n" for path in paths))
            return self.invoke("select", "--files", str(files), "--repo-root", str(self.root),
                               "--proofs-dir", str(self.proofs))
        self.assertEqual(selected("gents/tla/generated/LeanDecision_Replay.tla"), (None, "Downstream\n"))
        self.assertEqual(selected("gents/tla/generated/Unread.tla"), (None, "\n"))
        (self.library / "LeanDecision_Replay.tla").unlink()
        self.assertEqual(selected("gents/tla/generated/LeanDecision_Replay.tla"), (None, "Downstream\n"))
        self.assertEqual(selected("gents/tla/generated/Unread.class"), (None, "Downstream\n"))
        self.assertEqual(selected("packs/proofs/tla/Downstream.class"), (None, "Downstream\n"))

    def test_a_single_package_repository_selects_by_its_root_manifest(self):
        packs = self.tla.parents[1]
        (packs / "Cargo.toml").write_text('[package]\nname = "packs-runner"\nversion = "0.1.0"\n')
        self.assertEqual(tla_check.crate_of("src/lib.rs", packs), "packs-runner")
        self.assertEqual(tla_check.crate_of("build.rs", packs), "packs-runner")
        self.assertIsNone(tla_check.crate_of("src/lib.rs", self.root))
        (self.tla / "Downstream.tla").write_text(SPEC.replace("crates: none", "crates: packs-runner"))
        files = packs / "changed"
        files.write_text("src/lib.rs\n")
        self.assertEqual(self.invoke("select", "--files", str(files), "--proofs-dir", str(self.proofs)),
                         (None, "Downstream\n"))

    def test_tlc_searches_the_local_tables_before_the_libraries(self):
        command = tla_check.tlc_command("java", "jar", "1g", "scratch", self.cfg, "MCDownstream",
                                        library=(self.tla / "generated", self.library))
        self.assertIn(f"-DTLA-Library={self.tla / 'generated'}{os.pathsep}{self.library}", command)

    @unittest.skipUnless(tools_installed(), "the pinned JDK and tla2tools.jar are not installed")
    def test_run_checks_a_spec_that_extends_a_library_table_and_never_reuses_a_stale_outcome(self):
        status, output = self.invoke("run", "--all")
        self.assertEqual(status, 0, output)
        self.assertIn("tla: MCDownstream: holds, 2 distinct states", output)
        self.assertIn("(1 checked by TLC, 0 recorded)", output)
        status, output = self.invoke("run", "--all")
        self.assertEqual(status, 0, output)
        self.assertIn("(0 checked by TLC, 1 recorded)", output)
        (self.library / "LeanDecision_Replay.tla").write_text(TABLE.replace("retry", "abort"))
        status, output = self.invoke("run", "--all")
        self.assertEqual(status, 1, output)
        self.assertIn("tla: MCDownstream: violates TypeOK", output)
        self.assertIn("(1 checked by TLC, 0 recorded)", output)


class CheckedTraces(unittest.TestCase):
    """`traces --check` over this repository's specs, with TLC replaced by the checked-in traces."""

    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.results = Path(scratch.name)
        self.directory = tla_check.GENERATED / "traces"
        self.runs = []

    def witness(self, tlc, spec, cfg):
        self.runs.append(cfg.stem)
        return (self.directory / f"{cfg.stem}.json").read_bytes()

    def samples(self, tlc, spec, cfg, seed, depth, count, offset=0):
        self.runs.append((cfg.stem, seed))
        import tlc_simulation

        return {name: (self.directory / name).read_bytes()
                for name in tlc_simulation.sample_names(cfg, count, offset)}

    def check(self, fresh=False, samples=None, **patched):
        import tlc_simulation

        output = io.StringIO()
        self.runs.clear()
        replaced = {"install": lambda: ("java", "jar"), "results_dir": lambda: self.results,
                    "trace_bytes": self.witness, **patched}
        with mock.patch.multiple(tla_check, **replaced), \
                mock.patch.object(tlc_simulation, "generate", samples or self.samples), \
                contextlib.redirect_stdout(output):
            tla_check.traces(True, fresh)
        return output.getvalue()

    def records(self):
        return {path: json.loads(path.read_text())["traces"] for path in self.results.glob("*.json")}

    def record_of(self, name):
        return next(path for path, traces in self.records().items() if name in traces)

    def test_a_configuration_runs_once_and_its_record_still_catches_a_changed_trace(self):
        checked = sorted(path.name for path in self.directory.glob("*.json"))
        first = self.check()
        jobs = len(self.runs)
        self.assertGreater(jobs, 0)
        self.assertEqual(first, f"tla: {len(checked)} traces checked ({jobs} of {jobs} configurations run by TLC, "
                                "0 recorded)\n")
        self.assertEqual(self.check(), f"tla: {len(checked)} traces checked (0 of {jobs} configurations run by TLC, "
                                       f"{jobs} recorded)\n")
        self.assertEqual(self.runs, [])

        edited = self.directory / checked[0]
        digest = tla_check.sha256

        with self.assertRaises(SystemExit) as stale:
            self.check(sha256=lambda path: "0" * 64 if path == edited else digest(path))
        self.assertEqual(str(stale.exception), f"stale TLC traces: {[edited.name]}; run make tla-traces")
        self.assertEqual(len(self.runs), 1)

        glob = Path.glob
        extra = self.directory / "MCExtra.json"
        with mock.patch.object(Path, "glob", lambda path, pattern: [*glob(path, pattern), extra]
                               if path == self.directory else glob(path, pattern)), \
                self.assertRaises(SystemExit) as stale:
            self.check()
        self.assertEqual(str(stale.exception), "stale TLC traces: ['MCExtra.json']; run make tla-traces")

        key = tla_check.trace_key
        changed = next(name for name in checked if ".sample-" not in name).removesuffix(".json")
        self.check(trace_key=lambda spec, cfg, sample=None: key(spec, cfg, sample) + (
            "-changed" if cfg.stem == changed and sample is None else ""))
        self.assertEqual(self.runs, [changed])

    def test_fresh_runs_every_configuration_whatever_is_recorded(self):
        self.check()
        jobs = len(self.runs)
        self.assertIn(f"({jobs} of {jobs} configurations run by TLC, 0 recorded)", self.check(fresh=True))
        self.assertEqual(len(self.runs), jobs)
        script = Path(tla_check.__file__)
        for arguments, status in ((["traces", "--fresh"], 2), (["traces", "--check", "--fresh", "--help"], 0)):
            done = subprocess.run([sys.executable, str(script), *arguments], capture_output=True, text=True)
            self.assertEqual(done.returncode, status, done.stderr)

    def test_a_record_that_is_not_every_trace_of_its_configuration_runs_tlc_again(self):
        self.check()
        jobs = len(self.runs)
        sampled = next(traces for traces in self.records().values() if len(traces) > 1)
        witness = next(name for traces in self.records().values() for name in traces if ".sample-" not in name)
        damaged = {
            self.record_of(witness): {},
            self.record_of(min(sampled)): {min(sampled): sampled[min(sampled)]},
        }
        whole = self.records()
        for path, traces in damaged.items():
            path.write_text(json.dumps({"traces": traces}))
        self.assertIn(f"(2 of {jobs} configurations run by TLC, {jobs - 2} recorded)", self.check())
        self.assertEqual(self.records(), whole)
        self.assertEqual(self.check().count("(0 of "), 1)

    def test_a_record_the_files_do_not_match_is_replaced_by_a_run_before_anything_is_stale(self):
        self.check()
        jobs = len(self.runs)
        whole = self.records()
        witness = next(name for traces in whole.values() for name in traces if ".sample-" not in name)
        path = self.record_of(witness)
        path.write_text(json.dumps({"traces": {witness: "0" * 64}}))
        self.assertIn(f"(1 of {jobs} configurations run by TLC, {jobs - 1} recorded)", self.check())
        self.assertEqual(self.runs, [witness.removesuffix(".json")])
        self.assertEqual(self.records(), whole)
        self.check()
        self.assertEqual(self.runs, [])

        # A file TLC no longer yields is stale only after TLC said so in this run.
        def other(tlc, spec, cfg):
            self.runs.append(cfg.stem)
            return b"{}\n"
        path.write_text(json.dumps({"traces": {witness: "0" * 64}}))
        with self.assertRaises(SystemExit) as stale:
            self.check(trace_bytes=other)
        self.assertEqual(str(stale.exception), f"stale TLC traces: {[witness]}; run make tla-traces")
        self.assertEqual(self.runs, [witness.removesuffix(".json")])
        self.assertEqual(self.records()[path], {witness: tla_check.hashlib.sha256(b"{}\n").hexdigest()})
        self.check()
        self.assertEqual(self.runs, [witness.removesuffix(".json")])
        self.assertEqual(self.records(), whole)

    def test_a_run_that_yields_other_files_than_its_configurations_is_refused(self):
        def short(tlc, spec, cfg, seed, depth, count, offset=0):
            return dict(list(self.samples(tlc, spec, cfg, seed, depth, count, offset).items())[:-1])
        with self.assertRaisesRegex(ValueError, "TLC produced"):
            self.check(samples=short)
        self.assertFalse(any(".sample-" in name for traces in self.records().values() for name in traces))

    def test_a_run_that_fails_records_nothing(self):
        def fail(tlc, spec, cfg):
            raise ValueError(f"{cfg.name}: expected a violation")
        with self.assertRaises(ValueError):
            self.check(trace_bytes=fail)
        self.assertFalse(any("MC" in name and ".sample-" not in name for path in self.results.glob("*.json")
                             for name in json.loads(path.read_text())["traces"]))
        self.check()
        self.assertTrue(any(isinstance(run, str) for run in self.runs))


if __name__ == "__main__":
    unittest.main()

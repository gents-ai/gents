import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

SOURCE = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(SOURCE / "scripts/evals"))
import suites  # noqa: E402

STUB = """#!/usr/bin/env python3
import json, os, pathlib, shutil, sys
args = sys.argv[1:]
pathlib.Path(os.environ["CALL_LOG"]).write_text(json.dumps(args))
out = pathlib.Path(args[args.index("--out") + 1])
if "--from" in args:
    shutil.copytree(args[args.index("--from") + 1], out)
else:
    out.mkdir(parents=True)
    (out / "manifest.json").write_text("{}")
if "--suite" in args:
    suite = pathlib.Path(args[args.index("--suite") + 1])
    shutil.copyfile(suite / "suite.json", out / "suite.json")
print(json.dumps({"subject": str(out)}))
"""


def commit(directory):
    """DIRECTORY as a git checkout with everything in it committed; returns its HEAD."""
    for arguments in (["init", "--quiet"], ["add", "--all"],
                      ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false",
                       "commit", "--quiet", "--allow-empty", "--message", "suites"]):
        subprocess.run(["git", "-C", str(directory), *arguments], check=True, capture_output=True)
    return subprocess.check_output(["git", "-C", str(directory), "rev-parse", "HEAD"], text=True).strip()


def write_suite(fixtures, directory, suite_id, cases=(), **suite):
    """A suite under FIXTURES whose CASES are (file stem, split, checks per stage) rows."""
    root = pathlib.Path(fixtures) / directory
    (root / "cases").mkdir(parents=True)
    (root / "suite.json").write_text(json.dumps({"id": suite_id, "title": suite_id, "coverage": ["x"], **suite}))
    (root / "pack_config.json").write_text(json.dumps({"eval_definitions": [{
        "definition_id": f"{suite_id}-def", "cases": [f"./cases/{stem}.json" for stem, _, _ in cases]}]}))
    for stem, split, checks in cases:
        (root / f"cases/{stem}.json").write_text(json.dumps({
            "case_id": stem.replace("_", "-"), "split": split,
            "stages": [{"stage_id": f"s{index}", "checks": [{}] * count} for index, count in enumerate(checks)]}))
    return root


class ReleaseProvenanceTests(unittest.TestCase):
    def test_release_tagged_binary_matches_verified_image(self):
        revision = "abcde12345" * 4
        version = f"gents 1.0.0-rc4 ({revision}, tag v1.0.0-rc4)\n"
        with mock.patch.dict(os.environ, {"GENTS_IMAGE_COMMIT": revision, "GENTS_BIN": "gents"}, clear=True), \
             mock.patch.object(suites, "git", return_value=None), \
             mock.patch.object(suites.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, version)):
            self.assertEqual(suites.launcher_divergences(SOURCE, SOURCE, False), [])

    def test_unpinned_core_packs_are_never_reported_as_this_checkouts(self):
        revision = "abcde12345" * 4
        matching = "0" * 64 + "+" + "1" * 40
        for stamp, current in [(f"{matching}-unpinned", f"{matching}-unpinned"), (f"{matching}-dirty-unpinned", matching),
                               (matching, f"{matching}-unpinned")]:
            def run(command, current=current, **_):
                version = command[1:] == ["runtime", "version"]
                return subprocess.CompletedProcess(command, 0, f"gents 1.0.0 ({revision})\n" if version else f"{current}\n")

            with self.subTest(stamp=stamp, current=current), tempfile.TemporaryDirectory() as packs, \
                 mock.patch.dict(os.environ, {"GENTS_BIN": "gents", "GENTS_CORE_PACKS_DIR": packs}, clear=True), \
                 mock.patch.object(suites, "git", side_effect=lambda _, *args: revision if args[0] == "rev-parse" else ""), \
                 mock.patch.object(suites.subprocess, "run", side_effect=run):
                (pathlib.Path(packs) / "SOURCE").write_text(f"{stamp}\n")
                self.assertEqual([found["kind"] for found in suites.launcher_divergences(SOURCE, SOURCE, True)],
                                 ["core_packs_unpinned"])


class LauncherDivergenceTests(unittest.TestCase):
    REVISION = "abcde12345" * 4

    def divergences(self, version, git, **environment):
        with mock.patch.dict(os.environ, {"GENTS_BIN": "gents", **environment}, clear=True), \
             mock.patch.object(suites, "git", side_effect=git), \
             mock.patch.object(suites.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, version)):
            return {found["kind"]: found["detail"] for found in suites.launcher_divergences(SOURCE, SOURCE / "suites", False)}

    def test_a_binary_is_checked_against_the_launcher_checkout_not_the_suites(self):
        def git(_, *arguments):
            return self.REVISION if arguments[0] == "rev-parse" else ""

        other = self.divergences(f"gents 1.0.0 ({'f' * 40})\n", git)
        self.assertIn(f"the launcher checkout is at {self.REVISION}", other["binary_not_checkout"])
        unknown = self.divergences("gents 1.0.0\n", git)
        self.assertIn(f"the launcher checkout ({self.REVISION})", unknown["binary_unchecked"])
        for detail in (other["binary_not_checkout"], unknown["binary_unchecked"]):
            self.assertNotIn("suites", detail)

    def test_suites_outside_a_checkout_are_reported_unless_an_image_carries_the_launch(self):
        def git(directory, *arguments):
            if directory == SOURCE / "suites":
                return None
            return self.REVISION if arguments[0] == "rev-parse" else ""

        version = f"gents 1.0.0 ({self.REVISION})\n"
        self.assertIn("cannot be tied to a suites revision", self.divergences(version, git)["suites_unversioned"])
        self.assertNotIn("suites_unversioned", self.divergences(version, git, GENTS_IMAGE_COMMIT=self.REVISION))
        self.assertNotIn("suites_unversioned",
                         self.divergences(version, lambda _, *arguments: self.REVISION if arguments[0] == "rev-parse" else ""))

    def test_a_directory_revision_is_its_checkouts_commit_marked_when_it_differs(self):
        with tempfile.TemporaryDirectory() as temporary:
            checkout = pathlib.Path(temporary).resolve()
            self.assertIsNone(suites.revision(checkout))
            write_suite(checkout / "suites", "probe", "probe")
            (checkout / "README.md").write_text("beside the suites\n")
            head = commit(checkout)
            self.assertEqual(suites.revision(checkout / "suites"), head)
            (checkout / "README.md").write_text("changed beside the suites\n")
            self.assertEqual(suites.revision(checkout / "suites"), head)
            (checkout / "suites/probe/vectors").mkdir()
            (checkout / "suites/probe/vectors/new.json").write_text("{}")
            self.assertEqual(suites.revision(checkout / "suites"), f"{head}-dirty")

    def test_untracked_files_mark_a_revision_whatever_the_checkout_configures(self):
        with tempfile.TemporaryDirectory() as temporary:
            checkout = pathlib.Path(temporary).resolve()
            write_suite(checkout / "suites", "probe", "probe")
            head = commit(checkout)
            subprocess.run(["git", "-C", str(checkout), "config", "status.showUntrackedFiles", "no"], check=True)
            self.assertEqual(suites.revision(checkout / "suites"), head)
            (checkout / "suites/probe/cases/new.json").write_text("{}")
            self.assertEqual(suites.revision(checkout / "suites"), f"{head}-dirty")
            self.assertTrue(suites.changed(checkout, "suites"))
            self.assertFalse(suites.changed(checkout, "elsewhere"))

    def test_a_failed_git_status_is_refused_and_never_read_as_clean(self):
        def git(_, *arguments):
            return self.REVISION if arguments[0] == "rev-parse" else None

        with mock.patch.object(suites, "git", side_effect=git):
            with self.assertRaisesRegex(SystemExit, "git status failed"):
                suites.revision(SOURCE)
            with self.assertRaisesRegex(SystemExit, "git status failed"):
                suites.changed(SOURCE, "scripts/evals")
        with self.assertRaisesRegex(SystemExit, "git status failed"):
            self.divergences(f"gents 1.0.0 ({self.REVISION})\n", git)
        with tempfile.TemporaryDirectory() as temporary:
            checkout = pathlib.Path(temporary).resolve()
            write_suite(checkout / "suites", "probe", "probe")
            commit(checkout)
            (checkout / ".git/index").write_bytes(b"not an index")
            with self.assertRaisesRegex(SystemExit, "git status failed"):
                suites.revision(checkout / "suites")
        with tempfile.TemporaryDirectory() as temporary:
            self.assertIsNone(suites.changed(temporary, "."), "outside a checkout nothing is known to differ")


class RegistryTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = pathlib.Path(temporary.name).resolve()
        self.fixtures = self.root / "suites"
        write_suite(self.fixtures, "agent_config", "agent-config",
                    [("grants", "train", [2, 1]), ("limits", "validation", [3]), ("secret", "held_out", [1])])
        write_suite(self.fixtures, "agent_delegation", "agent-delegation", [("handoff", "validation", [1])])
        write_suite(self.fixtures, "ladder/inference_config", "inference-config", [("minimal", "train", [])],
                    blocked_reason="waits on a backend")
        write_suite(self.fixtures, "native_packs", "native-packs")
        (self.root / suites.MATRIX).parent.mkdir(parents=True)
        (self.root / suites.MATRIX).write_text(json.dumps({"default": ["agent-config", "native-packs", "inference-config"]}))

    def test_every_suite_is_registered_once_with_its_directory_and_definition(self):
        registry = suites.matrix(self.root, self.fixtures)
        self.assertEqual([(suite["id"], suite["path"], suite["definition_id"]) for suite in registry["suites"]],
                         [("agent-config", "agent_config", "agent-config-def"),
                          ("agent-delegation", "agent_delegation", "agent-delegation-def"),
                          ("inference-config", "ladder/inference_config", "inference-config-def"),
                          ("native-packs", "native_packs", "native-packs-def")])
        for suite in registry["suites"]:
            self.assertEqual(pathlib.Path(suite["directory"]), self.fixtures / suite["path"])
        write_suite(self.fixtures, "twice", "native-packs")
        with self.assertRaisesRegex(SystemExit, "registered twice"):
            suites.suites(self.fixtures)

    def test_a_suite_directory_is_one_suite_and_hidden_directories_hold_none(self):
        (self.fixtures / ".hidden/x").mkdir(parents=True)
        (self.fixtures / ".hidden/x/suite.json").write_text("{not json")
        write_suite(self.fixtures, "ladder/.draft", "native-packs")
        (self.fixtures / "agent_config/nested").mkdir()
        (self.fixtures / "agent_config/nested/suite.json").write_text("{not json")
        write_suite(self.fixtures, "agent_config/vectors/old", "agent-config")
        self.assertEqual([suite["path"] for suite in suites.suites(self.fixtures)],
                         ["agent_config", "agent_delegation", "ladder/inference_config", "native_packs"])
        self.assertEqual([(suite["id"], suite["path"]) for suite in suites.suites(self.fixtures / "agent_config")],
                         [("agent-config", ".")])
        self.assertEqual([suite["id"] for suite in suites.suites(self.fixtures / "ladder/.draft")], ["native-packs"])
        write_suite(self.fixtures, ".hidden/y", "hidden")
        self.assertEqual([suite["id"] for suite in suites.suites(self.fixtures / ".hidden/y")], ["hidden"])
        with self.assertRaises(ValueError):
            suites.suites(self.fixtures / ".hidden")

    def test_selection_matches_an_id_or_its_first_word(self):
        self.assertEqual(suites.select(self.root, self.fixtures, "inference", "1/1"), ["inference-config"])
        self.assertEqual(suites.select(self.root, self.fixtures, "native-packs", "1/1"), ["native-packs"])
        with self.assertRaisesRegex(SystemExit, "ambiguous"):
            suites.select(self.root, self.fixtures, "agent", "1/1")
        self.assertEqual(suites.select(self.root, self.fixtures, "all", "2/2"), ["native-packs"])

    def test_the_suites_directory_own_matrix_replaces_the_checkouts(self):
        self.assertEqual(suites.matrix(self.root, self.fixtures)["default"],
                         ["agent-config", "native-packs", "inference-config"])
        (self.fixtures / "matrix.json").write_text(json.dumps({"default": ["agent-delegation"]}))
        self.assertEqual(suites.matrix(self.root, self.fixtures)["default"], ["agent-delegation"])
        self.assertEqual(suites.select(self.root, self.fixtures, "all", "1/1"), ["agent-delegation"])

    def test_cases_count_stages_and_checks_in_suite_then_definition_order(self):
        self.assertEqual(suites.cases(self.fixtures), [
            {"suite": "agent-config", "case_id": "grants", "split": "train", "stages": 2, "checks": 3,
             "path": "agent_config/cases/grants.json"},
            {"suite": "agent-config", "case_id": "limits", "split": "validation", "stages": 1, "checks": 3,
             "path": "agent_config/cases/limits.json"},
            {"suite": "agent-config", "case_id": "secret", "split": "held_out", "stages": 1, "checks": 1,
             "path": "agent_config/cases/secret.json"},
            {"suite": "agent-delegation", "case_id": "handoff", "split": "validation", "stages": 1, "checks": 1,
             "path": "agent_delegation/cases/handoff.json"},
            {"suite": "inference-config", "case_id": "minimal", "split": "train", "stages": 0, "checks": 0,
             "path": "ladder/inference_config/cases/minimal.json"},
        ])
        self.assertEqual([case["case_id"] for case in suites.cases(self.fixtures, "validation")], ["limits", "handoff"])
        for case in suites.cases(self.fixtures):
            self.assertEqual(json.loads((self.fixtures / case["path"]).read_text())["split"], case["split"])
        with self.assertRaisesRegex(SystemExit, "--split must be one of"):
            suites.cases(self.fixtures, "test")

    def test_the_listing_totals_each_suites_cases(self):
        lines = suites.listing(self.root, self.fixtures, 3).splitlines()
        self.assertEqual(lines[1].split(), ["agent-config", "1", "1", "1", "4", "7", "x"])
        self.assertEqual(lines[2].split(), ["agent-delegation", "0", "1", "0", "1", "1", "x"])
        self.assertEqual(lines[4], "  waits on a backend")
        self.assertEqual(lines[5].split(), ["native-packs", "0", "0", "0", "0", "0", "x"])
        self.assertIn("each selected case runs 3 trials", lines[-1])


class LocationTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = pathlib.Path(temporary.name).resolve()
        (self.root / "scripts/evals").mkdir(parents=True)
        shutil.copy(SOURCE / "scripts/evals/suites.py", self.root / "scripts/evals")
        self.flagged, self.named = self.root / "flagged", self.root / "named"
        write_suite(self.flagged, "probe", "from-flag", [("only", "validation", [2])])
        write_suite(self.named, "probe", "from-environment", [("only", "train", [1])])

    def run_suites(self, *arguments, suites_dir=None):
        environment = {key: value for key, value in os.environ.items() if key != suites.SUITES_DIR}
        if suites_dir:
            environment[suites.SUITES_DIR] = str(suites_dir)
        return subprocess.run([sys.executable, str(self.root / "scripts/evals/suites.py"), *arguments],
                              env=environment, capture_output=True, text=True)

    def test_the_flag_wins_over_the_environment_before_or_after_the_command(self):
        for arguments in (["--suites-dir", str(self.flagged), "cases", "--json"],
                          ["cases", "--json", "--suites-dir", str(self.flagged)],
                          ["cases", f"--suites-dir={self.flagged}", "--json"]):
            with self.subTest(arguments=arguments):
                result = self.run_suites(*arguments, suites_dir=self.named)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout), [
                    {"suite": "from-flag", "case_id": "only", "split": "validation", "stages": 1, "checks": 2,
                     "path": "probe/cases/only.json"}])

    def test_the_environment_names_the_directory_when_no_flag_does(self):
        result = self.run_suites("cases", "--json", suites_dir=self.named)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([case["suite"] for case in json.loads(result.stdout)], ["from-environment"])
        self.assertEqual(self.run_suites("field", "from-environment", "directory", suites_dir=self.named).stdout.strip(),
                         str(self.named / "probe"))
        self.assertEqual(self.run_suites("select", "from", "1/1", suites_dir=self.named).stdout, "from-environment\n")

    def test_cases_filter_one_split_on_either_side_of_the_flag(self):
        for arguments in (["cases", "--json", "--split", "train"], ["cases", "--split", "train", "--json"],
                          ["cases", "--json", "--split=train"]):
            with self.subTest(arguments=arguments):
                self.assertEqual(json.loads(self.run_suites(*arguments, suites_dir=self.flagged).stdout), [])
                listed = json.loads(self.run_suites(*arguments, suites_dir=self.named).stdout)
                self.assertEqual([case["case_id"] for case in listed], ["only"])
        for arguments in (["cases"], ["cases", "--json", "--split", "test"], ["cases", "--json", "--split"],
                          ["cases", "--json", "extra"]):
            with self.subTest(arguments=arguments):
                self.assertNotEqual(self.run_suites(*arguments, suites_dir=self.named).returncode, 0)

    def test_without_a_named_directory_the_launch_is_refused(self):
        for arguments in (["cases", "--json"], ["list", "1"], ["select", "all", "1/1"], ["field", "probe", "path"]):
            with self.subTest(arguments=arguments):
                result = self.run_suites(*arguments)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("pass --suites-dir DIR or set GENTS_EVAL_SUITES_DIR", result.stderr)
        absent = self.run_suites("cases", "--json", "--suites-dir", str(self.root / "absent"))
        self.assertNotEqual(absent.returncode, 0)
        self.assertIn("is not a directory", absent.stderr)
        self.assertEqual(self.run_suites("command-execution").returncode, 0)


class FixtureDeclarationTests(unittest.TestCase):
    def test_a_suite_fixture_needs_a_distinct_name_and_a_reason(self):
        with tempfile.TemporaryDirectory() as temporary:
            for fixtures in [[{"name": "a"}], [{"name": "a", "why": "x"}, {"name": "a", "why": "y"}],
                             [{"name": "a", "why": "x", "remove": []}]]:
                shutil.rmtree(pathlib.Path(temporary) / "probe", ignore_errors=True)
                write_suite(temporary, "probe", "probe", subject_fixtures=fixtures)
                with self.subTest(fixtures=fixtures), self.assertRaisesRegex(SystemExit, "distinct name and a why"):
                    suites.suites(temporary)


class SuiteFileTests(unittest.TestCase):
    def registered(self, **suite):
        with tempfile.TemporaryDirectory() as temporary:
            root = write_suite(temporary, "probe", "probe")
            (root / "suite.json").write_text(json.dumps({"id": "probe", "title": "Probe", "coverage": [], **suite}))
            return suites.suites(temporary)

    def test_a_suite_id_is_a_plain_name(self):
        for suite_id in ("../x", "a/b", "-x", "", "a b", ".", "..", ".x", "_x", "x\n", "a\\b", 7, None, ["x"]):
            with self.subTest(suite_id=suite_id), self.assertRaisesRegex(SystemExit, r"^probe/suite\.json: id .* must match"):
                self.registered(id=suite_id)
        for suite_id in ("a", "7", "agent-config", "A1.b_c-d"):
            with self.subTest(suite_id=suite_id):
                self.assertEqual([suite["id"] for suite in self.registered(id=suite_id)], [suite_id])

    def test_unvectored_cases_is_a_count(self):
        for count in (-1, True, False, "3", 1.5, 3.0, None, [3]):
            with self.subTest(count=count), self.assertRaisesRegex(SystemExit, r"^probe/suite\.json: unvectored_cases"):
                self.registered(unvectored_cases=count)
        for count in (0, 3):
            with self.subTest(count=count):
                self.assertEqual(self.registered(unvectored_cases=count)[0]["unvectored_cases"], count)
        self.assertNotIn("unvectored_cases", self.registered()[0])


class PrepareTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = pathlib.Path(temporary.name).resolve()
        (self.root / "scripts/evals").mkdir(parents=True)
        shutil.copy(SOURCE / "scripts/evals/suites.py", self.root / "scripts/evals")
        (self.root / suites.MATRIX).write_text(json.dumps({"default": ["probe"]}))
        self.fixtures = self.root / "suites"
        self.suite = write_suite(self.fixtures, "probe", "probe")
        self.stub = self.root / "gents"
        self.stub.write_text(STUB)
        self.stub.chmod(0o755)
        self.log = self.root / "call.json"

    def run_suites(self, *arguments, **environment):
        base = {key: value for key, value in os.environ.items()
                if key not in {"GENTS_EVAL_COMMAND_EXECUTION", "GENTS_EVAL_SUBJECT", "GENTS_EVAL_AGENT_MEMORY", "GENTS_BIN"}}
        base.update(GENTS_BIN=str(self.stub), CALL_LOG=str(self.log), GENTS_EVAL_SUITES_DIR=str(self.fixtures))
        return subprocess.run([sys.executable, str(self.root / "scripts/evals/suites.py"), *arguments],
                              env=base | environment, capture_output=True, text=True)

    def prepare(self, **environment):
        result = self.run_suites("prepare-subject", "probe", str(self.root / "out"), **environment)
        self.assertEqual(result.returncode, 0, result.stderr)
        return pathlib.Path(result.stdout.strip())

    def test_gents_writes_the_subject_with_no_commands_by_default_and_the_suite_fixtures(self):
        (self.root / "out").mkdir()
        self.assertEqual(self.prepare(GENTS_EVAL_COMMAND_EXECUTION=""), self.root / "out")
        call = json.loads(self.log.read_text())
        self.assertEqual(call[:-1], ["utils", "eval", "subject", "--out", str(self.root / "out"),
                                     "--command-execution", "off", "--suite"])
        self.assertEqual(pathlib.Path(call[-1]).name, self.suite.name)
        self.assertNotEqual(pathlib.Path(call[-1]).resolve(), self.suite.resolve())

    def test_the_subject_is_layered_from_a_copy_without_vectors_or_git(self):
        (self.suite / "vectors").mkdir()
        (self.suite / "vectors/answer.json").write_text('{"expected": "answer"}')
        (self.suite / ".git").mkdir()
        (self.suite / ".git/HEAD").write_text("ref: refs/heads/main\n")
        (self.suite / "fixtures").mkdir()
        (self.suite / "fixtures/seed.txt").write_text("seed")
        (self.suite / "answers").symlink_to("vectors")
        (self.suite / "leak.json").symlink_to(self.suite / "vectors/answer.json")
        self.stub.write_text(STUB + """
seen = sorted(path.relative_to(suite).as_posix() for path in suite.rglob("*"))
pathlib.Path(os.environ["CALL_LOG"]).write_text(json.dumps(seen))
""")
        self.prepare()
        self.assertEqual(json.loads(self.log.read_text()),
                         ["cases", "fixtures", "fixtures/seed.txt", "pack_config.json", "suite.json"])
        self.assertTrue((self.suite / "vectors/answer.json").is_file())

    def test_unrestricted_is_passed_on_and_an_unknown_mode_is_refused(self):
        self.prepare(GENTS_EVAL_COMMAND_EXECUTION="unrestricted")
        call = json.loads(self.log.read_text())
        self.assertEqual(call[call.index("--command-execution") + 1], "unrestricted")
        self.assertEqual(self.run_suites("command-execution", GENTS_EVAL_COMMAND_EXECUTION="unrestricted").stdout, "unrestricted\n")
        refused = self.run_suites("prepare-subject", "probe", str(self.root / "out"), GENTS_EVAL_COMMAND_EXECUTION="sandboxed")
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("GENTS_EVAL_COMMAND_EXECUTION must be one of off, unrestricted", refused.stderr)

    def test_the_subject_override_is_the_base_the_fixtures_layer_on(self):
        other = self.root / "elsewhere"
        other.mkdir()
        (other / "marker").write_text("override")
        out = self.prepare(GENTS_EVAL_SUBJECT=str(other))
        call = json.loads(self.log.read_text())
        self.assertEqual(call[call.index("--from") + 1], str(other))
        self.assertTrue((out / "marker").is_file())

    def test_memory_off_preserves_the_suite_and_its_existing_fixtures(self):
        suite_file = self.suite / "suite.json"
        definition = json.loads(suite_file.read_text())
        definition["subject_fixtures"] = [{"name": "labels", "why": "labels used by the case"}]
        suite_file.write_text(json.dumps(definition))
        default = json.loads((self.prepare() / "suite.json").read_text())
        controlled = json.loads((self.prepare(GENTS_EVAL_AGENT_MEMORY="off") / "suite.json").read_text())
        fixture = controlled["subject_fixtures"].pop()
        self.assertEqual(default, definition)
        self.assertEqual(controlled, definition)
        self.assertEqual(json.loads(suite_file.read_text()), definition)
        self.assertEqual(fixture["engineer"], {"tools": {"built_ins": {"enable_memory_tool": False}}})
        output = self.root / "divergences.json"
        result = self.run_suites("launcher-divergences", str(output), GENTS_EVAL_AGENT_MEMORY="off")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(any(item["kind"] == "agent_memory_off" and item["severity"] == "narrows"
                            for item in json.loads(output.read_text())))

    def test_memory_control_requires_a_known_mode_and_the_shipped_subject(self):
        for environment in ({"GENTS_EVAL_AGENT_MEMORY": "maybe"},
                            {"GENTS_EVAL_AGENT_MEMORY": "off", "GENTS_EVAL_SUBJECT": str(self.root)}):
            with self.subTest(environment=environment):
                result = self.run_suites("prepare-subject", "probe", str(self.root / "out"), **environment)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(self.log.exists())

    def test_a_failed_subject_write_stops_the_launch(self):
        self.stub.write_text("#!/bin/sh\necho 'a fixture may not change' >&2\nexit 3\n")
        result = self.run_suites("prepare-subject", "probe", str(self.root / "out"))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("gents utils eval subject failed: a fixture may not change", result.stderr)

    def test_a_named_suite_is_selected_where_the_default_list_names_absent_suites(self):
        (self.root / suites.MATRIX).write_text(json.dumps({"default": ["absent"]}))
        self.assertEqual(suites.select(self.root, self.fixtures, "probe", "1/1"), ["probe"])
        with self.assertRaisesRegex(SystemExit, "default names no suite.json"):
            suites.select(self.root, self.fixtures, "all", "1/1")

    def test_unknown_suite_keys_are_refused(self):
        for key in ["subject", "split", "preset_self_config"]:
            (self.suite / "suite.json").write_text(json.dumps({"id": "probe", "title": "Probe", "coverage": [], key: "x"}))
            with self.subTest(key=key), self.assertRaisesRegex(SystemExit, "unknown keys"):
                suites.suites(self.fixtures)


class StageDefinitionTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = pathlib.Path(temporary.name).resolve()
        self.source = write_suite(self.root / "suites", "probe", "probe", [("only", "train", [1])])
        (self.source / "vectors").mkdir()
        (self.source / "vectors/only.json").write_text('{"expected": "answer"}')
        (self.source / ".git").mkdir()
        (self.source / ".git/HEAD").write_text("ref: refs/heads/main\n")
        (self.source / "fixtures/vectors").mkdir(parents=True)
        (self.source / "fixtures/vectors/embedding.json").write_text("[0.5]")
        self.before = self.tree(self.source)

    def tree(self, root):
        return {path.relative_to(root).as_posix(): path.read_bytes() if path.is_file() else None
                for path in root.rglob("*")}

    def test_the_copy_holds_the_source_without_its_vectors_or_git(self):
        destination = self.root / "home/definitions/probe"
        destination.mkdir(parents=True)
        (destination / "stale.json").write_text("{}")
        self.assertEqual(suites.stage_definition(self.source, destination), destination)
        self.assertEqual(sorted(self.tree(destination)),
                         ["cases", "cases/only.json", "fixtures", "fixtures/vectors", "fixtures/vectors/embedding.json",
                          "pack_config.json", "suite.json"])
        self.assertEqual(self.tree(self.source), self.before)
        self.assertEqual([path.name for path in destination.parent.iterdir()], ["probe"])

    def test_a_copy_that_is_holds_or_lies_in_its_source_is_refused_and_the_source_kept(self):
        (self.root / "link").symlink_to(self.source)
        (self.root / "above").symlink_to(self.source.parent)
        for destination in (self.source, self.source / "cases", self.source / "new", self.source.parent, self.root,
                            self.root / "link" / "cases", self.root / "above" / "probe",
                            self.source / "cases" / ".." / ".." / "probe"):
            with self.subTest(destination=destination), self.assertRaisesRegex(SystemExit, "overlap"):
                suites.stage_definition(self.source, destination)
            self.assertEqual(self.tree(self.source), self.before)
        for source in (self.root / "link", self.root / "above" / "probe"):
            with self.subTest(source=source), self.assertRaisesRegex(SystemExit, "overlap"):
                suites.stage_definition(source, self.source)
            self.assertEqual(self.tree(self.source), self.before)
        with self.assertRaisesRegex(SystemExit, "is not a directory"):
            suites.stage_definition(self.root / "absent", self.root / "copy")

    def test_a_destination_link_is_replaced_and_never_followed(self):
        for target in (self.source, self.source / "vectors"):
            with self.subTest(target=target):
                destination = self.root / "definitions" / "probe"
                destination.parent.mkdir(exist_ok=True)
                if destination.is_symlink():
                    destination.unlink()
                elif destination.exists():
                    shutil.rmtree(destination)
                destination.symlink_to(target)
                suites.stage_definition(self.source, destination)
                self.assertFalse(destination.is_symlink())
                self.assertFalse((destination / "vectors").exists())
                self.assertEqual(self.tree(self.source), self.before)

    def test_links_to_the_withheld_entries_are_left_out(self):
        (self.source / "answers").symlink_to("vectors")
        (self.source / "cases/leak.json").symlink_to(self.source / "vectors/only.json")
        (self.source / "cases/alias.json").symlink_to("only.json")
        destination = suites.stage_definition(self.source, self.root / "copy")
        self.assertFalse((destination / "answers").is_symlink())
        self.assertFalse((destination / "cases/leak.json").is_symlink())
        self.assertEqual(os.readlink(destination / "cases/alias.json"), "only.json")
        self.assertFalse(any("answer" in path.read_text() for path in destination.rglob("*") if path.is_file()))

    def test_the_command_stages_a_definition(self):
        result = subprocess.run([sys.executable, str(SOURCE / "scripts/evals/suites.py"), "stage-definition",
                                 str(self.source), str(self.root / "copy")], capture_output=True, text=True)
        self.assertEqual((result.returncode, result.stdout.strip()), (0, str(self.root / "copy")), result.stderr)
        self.assertFalse((self.root / "copy/vectors").exists())
        refused = subprocess.run([sys.executable, str(SOURCE / "scripts/evals/suites.py"), "stage-definition",
                                  str(self.source), str(self.source)], capture_output=True, text=True)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("overlap", refused.stderr)
        self.assertEqual(self.tree(self.source), self.before)


if __name__ == "__main__":
    unittest.main()

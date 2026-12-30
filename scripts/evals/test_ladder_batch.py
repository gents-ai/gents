import json
import os
import pathlib
import shutil
import subprocess
import tempfile
import unittest


class LadderBatchTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = pathlib.Path(self.temporary.name)
        source = pathlib.Path(__file__).resolve().parents[2]
        self.scripts = self.root / "scripts/evals"
        self.scripts.mkdir(parents=True)
        shutil.copy(source / "scripts/evals/run-ladder.sh", self.scripts)
        shutil.copy(source / "scripts/evals/suites.py", self.scripts)
        (self.scripts / "matrix.json").write_text(json.dumps({"default": ["first-rung", "second-rung"]}))
        shutil.copytree(source / "scripts/evals/targets", self.scripts / "targets")
        self.fixtures = self.root / "suites"
        for suite in ("first-rung", "second-rung", "outside-the-default"):
            directory = self.fixtures / suite.replace("-", "_")
            (directory / "cases").mkdir(parents=True)
            (directory / "suite.json").write_text(json.dumps({"id": suite, "title": suite, "coverage": ["x"]}))
            (directory / "pack_config.json").write_text(json.dumps({"eval_definitions": [{
                "definition_id": f"{suite}-definition", "subject": {},
                "cases": ["./cases/train.json", "./cases/validation.json", "./cases/held_out.json"]}]}))
            for split in ("train", "validation", "held_out"):
                (directory / f"cases/{split}.json").write_text(json.dumps(
                    {"case_id": f"{suite}-{split}", "split": split, "stages": []}))
                (directory / "vectors").mkdir(exist_ok=True)
                (directory / f"vectors/{split}.json").write_text(json.dumps({"expected": "answer"}))
        self.home = self.root / "eval-home"
        self.home.mkdir()
        (self.home / "init.json").write_text(json.dumps({"node_did": "did:test:node"}))
        self.bin = self.root / "bin"
        self.bin.mkdir()
        git = self.bin / "git"
        git.write_text("#!/bin/sh\necho abc123\n")
        git.chmod(0o755)
        stub = self.bin / "gents"
        stub.write_text('''#!/usr/bin/env python3
import json, os, pathlib, sys
args = sys.argv[1:]
log = pathlib.Path(os.environ["CALL_LOG"])
with log.open("a") as stream:
    stream.write(json.dumps(args) + "\\n")
if args[:3] == ["utils", "data", "query"]:
    assert "--graphql" not in args, args
    assert args[args.index("--collection") + 1] == "DefaultAgentSelection", args
    print(json.dumps({"results": [{"node_did": "did:test:node", "default_agent_did": None if os.getenv("MISSING_DEFAULT_AGENT") else "did:test:provisioned-agent"}]}))
elif args[:2] == ["runtime", "version"]:
    print("gents 1.0.0 (abc1234)")
elif args[:3] == ["utils", "eval", "subject"]:
    out = pathlib.Path(args[args.index("--out") + 1])
    out.mkdir(parents=True)
    (out / "manifest.json").write_text(json.dumps({"assets": ["pack_config.json"],
        "inference_slots": [{"name": "engineer", "agents": ["engineer"]}]}))
    (out / "pack_config.json").write_text(json.dumps({"agents": [{"agent_slot": "engineer", "context_id": "c"}],
        "contexts": [{"context_id": "c", "tools_id": "t"}], "tools": [{"tools_id": "t"}]}))
    suite = pathlib.Path(args[args.index("--suite") + 1])
    fixtures = json.loads((suite / "suite.json").read_text()).get("subject_fixtures", [])
    print(json.dumps({"subject": str(out), "command_execution": args[args.index("--command-execution") + 1],
                      "fixtures": [fixture["name"] for fixture in fixtures]}))
elif args[:2] == ["config", "apply"] and os.getenv("FAIL_CONFIG_APPLY"):
    print(json.dumps({"errors": ["specific validation failure"]}))
    raise SystemExit(1)
elif args[:3] == ["utils", "eval", "batch"]:
    plan = json.loads(pathlib.Path(args[args.index("--plan") + 1]).read_text())
    calls = [json.loads(line) for line in log.read_text().splitlines()]
    applied = [call[call.index("--root") + 1] for call in calls if call[:2] == ["config", "apply"]]
    assert len(applied) == 3, applied
    assert all(pathlib.Path(path).is_dir() for path in applied)
    for path in applied:
        config = json.loads((pathlib.Path(path) / "pack_config.json").read_text())
        assert "default_agent_did" not in config["node"], config
        assert config["default_agent_selection"]["default_agent_did"] == "did:test:provisioned-agent", config
        if "inference_profiles" in config:
            assert config["inference_profiles"][0]["execution_id"] == config["inference_execution"][0]["execution_id"], config
    assert len(plan["runs"]) == 4, plan
    assert not any(call[:3] == ["utils", "eval", "run"] for call in calls)
elif args[:2] != ["config", "apply"]:
    raise SystemExit("unexpected command: " + repr(args))
''')
        stub.chmod(0o755)
        self.log = self.root / "calls.jsonl"
        self.env = dict(os.environ, PATH=str(self.bin) + os.pathsep + os.environ["PATH"],
                        GENTS_BIN=str(stub), GENTS_EVAL_HOME=str(self.home),
                        GENTS_EVAL_WATCH="0", GENTS_EVAL_TARGET="workstation-1",
                        GENTS_EVAL_SPLITS="train validation", GENTS_EVAL_PER_TRIAL="3", CALL_LOG=str(self.log),
                        GENTS_EVAL_SUITES_DIR=str(self.fixtures))
        self.env.pop("GENTS_EVAL_TRIAL_TIMEOUT", None)

    def run_ladder(self, *arguments, **environment):
        return subprocess.run(["bash", str(self.scripts / "run-ladder.sh"), *arguments],
                              env=dict(self.env, **environment), capture_output=True, text=True)

    def test_all_prepared_before_one_batch_with_shared_trial_cap(self):
        result = self.run_ladder("all", "--backend", "workstation-2", "--trials", "2", "--concurrency", "8")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertFalse(any(call[:2] == ["runtime", "server"] for call in calls),
                         "run-ladder.sh must not boot an outer DefraDB runtime server")
        batches = [call for call in calls if call[:3] == ["utils", "eval", "batch"]]
        self.assertEqual(len(batches), 1)
        batch = batches[0]
        self.assertEqual(batch[batch.index("--concurrency") + 1], "2")
        plan = json.loads(pathlib.Path(batch[batch.index("--plan") + 1]).read_text())
        ids = []
        for run in plan["runs"]:
            args = run["args"]
            ids.append(args[args.index("--run-id") + 1])
            self.assertEqual(args[args.index("--trials") + 1], "2")
            self.assertEqual(args[args.index("--concurrency") + 1], "2")
            self.assertEqual(args[args.index("--profile") + 1], "engineer=did:test:node:default")
            self.assertTrue(pathlib.Path(args[args.index("--cell") + 1].split("=", 1)[1].rsplit(":", 1)[0]).is_dir())
            for forbidden in ["--home", "--graphql", "--json"]:
                self.assertNotIn(forbidden, args)
        self.assertEqual(len(ids), len(set(ids)))
        self.assertEqual(len(ids), 4)
        definitions = [pathlib.Path(call[call.index("--root") + 1]) for call in calls if call[:2] == ["config", "apply"]][1:]
        self.assertEqual([root.name for root in definitions], ["first-rung", "second-rung"])
        for root in definitions:
            self.assertTrue((root / "cases/train.json").is_file())
            self.assertFalse((root / "vectors").exists(), "a trial's definition carries no grader vectors")

    def test_the_subject_and_definition_are_staged_without_vectors_or_git_and_the_suites_are_kept(self):
        for suite in ("first_rung", "second_rung"):
            (self.fixtures / suite / ".git").mkdir()
            (self.fixtures / suite / ".git/HEAD").write_text("ref: refs/heads/main\n")
            (self.fixtures / suite / "answers").symlink_to("vectors")
        before = {path.relative_to(self.fixtures).as_posix(): path.read_bytes() if path.is_file() else None
                  for path in self.fixtures.rglob("*")}
        stub = self.bin / "gents"
        stub.write_text(stub.read_text().replace(
            '    suite = pathlib.Path(args[args.index("--suite") + 1])\n',
            '    suite = pathlib.Path(args[args.index("--suite") + 1])\n'
            '    with open(os.environ["SUBJECT_SOURCES"], "a") as seen:\n'
            '        seen.write(json.dumps(sorted(p.relative_to(suite).as_posix() for p in suite.rglob("*"))) + "\\n")\n'))
        sources = self.root / "subject-sources.jsonl"
        result = self.run_ladder("all", "--concurrency", "3", SUBJECT_SOURCES=str(sources))
        self.assertEqual(result.returncode, 0, result.stderr)
        seen = [json.loads(line) for line in sources.read_text().splitlines()]
        self.assertEqual(len(seen), 2)
        for entries in seen:
            self.assertEqual(entries, ["cases", "cases/held_out.json", "cases/train.json", "cases/validation.json",
                                       "pack_config.json", "suite.json"])
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        for root in [pathlib.Path(call[call.index("--root") + 1]) for call in calls if call[:2] == ["config", "apply"]][1:]:
            self.assertEqual(sorted(path.name for path in root.iterdir()), ["cases", "pack_config.json", "suite.json"])
        self.assertEqual({path.relative_to(self.fixtures).as_posix(): path.read_bytes() if path.is_file() else None
                          for path in self.fixtures.rglob("*")}, before)

    def test_a_definition_source_that_overlaps_its_copy_is_refused_and_kept(self):
        definitions = self.home / "definitions"
        for source in (definitions / "first-rung", definitions, self.home):
            with self.subTest(source=source):
                (definitions / "first-rung/cases").mkdir(parents=True, exist_ok=True)
                kept = definitions / "first-rung/cases/kept.json"
                kept.write_text("{}")
                result = self.run_ladder("first-rung", "--concurrency", "3", GENTS_EVAL_DEFINITION_SOURCE=str(source))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("overlap", result.stderr)
                self.assertEqual(kept.read_text(), "{}")
                self.assertFalse(any(call[:2] == ["config", "apply"] and "definitions" in " ".join(call)
                                     for call in map(json.loads, self.log.read_text().splitlines())))

    def test_a_definition_override_is_staged_without_its_vectors_and_left_as_it_was(self):
        override = self.root / "override"
        shutil.copytree(self.fixtures / "first_rung", override)
        self.assertTrue((override / "vectors/train.json").is_file())
        result = self.run_ladder("all", "--concurrency", "3", GENTS_EVAL_DEFINITION_SOURCE=str(override))
        self.assertEqual(result.returncode, 0, result.stderr)
        for level in ("first-rung", "second-rung"):
            self.assertFalse((self.home / "definitions" / level / "vectors").exists())
            self.assertTrue((self.home / "definitions" / level / "cases/train.json").is_file())
        self.assertTrue((override / "vectors/train.json").is_file())

    def applied_definitions(self):
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        roots = [pathlib.Path(call[call.index("--root") + 1]) for call in calls if call[:2] == ["config", "apply"]]
        return [json.loads((root / "pack_config.json").read_text())["eval_definitions"][0]["definition_id"]
                for root in roots[1:]]

    def test_the_flag_names_the_suites_directory_over_the_environment(self):
        empty = self.root / "empty"
        empty.mkdir()
        result = self.run_ladder("all", "--suites-dir", str(self.fixtures), "--concurrency", "3",
                                 GENTS_EVAL_SUITES_DIR=str(empty))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.applied_definitions(), ["first-rung-definition", "second-rung-definition"])
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        subjects = [pathlib.Path(call[call.index("--suite") + 1]) for call in calls if call[:3] == ["utils", "eval", "subject"]]
        self.assertEqual([subject.name for subject in subjects], ["first_rung", "second_rung"])
        self.assertFalse(any(self.fixtures.resolve() in subject.resolve().parents for subject in subjects),
                         "a subject is layered from a staged copy, never the suites directory")

    def test_the_suites_directory_own_default_list_is_the_one_all_runs(self):
        (self.fixtures / "matrix.json").write_text(json.dumps({"default": ["second-rung", "outside-the-default"]}))
        result = self.run_ladder("all", "--concurrency", "3")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.applied_definitions(), ["second-rung-definition", "outside-the-default-definition"])

    def test_a_suite_id_that_is_not_a_plain_name_stops_before_any_cli_call_or_removal(self):
        kept = self.root / "kept"
        kept.mkdir()
        (kept / "file").write_text("kept")
        for suite_id in ("../../kept", "..", ".", "a/b", "-rf", "a b"):
            (self.scripts / "suites.py").write_text(
                "import sys\nprint({'select': %r, 'command-execution': 'off'}[sys.argv[1]])\n" % suite_id)
            with self.subTest(suite_id=suite_id):
                result = self.run_ladder("all")
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn(f"suite id {suite_id} is not a plain name", result.stderr)
                self.assertFalse(self.log.exists())
                self.assertEqual((kept / "file").read_text(), "kept")
                self.assertFalse((self.home / "definitions").exists())

    def test_no_suites_directory_stops_before_any_cli_call(self):
        self.env.pop("GENTS_EVAL_SUITES_DIR")
        for arguments in (["all"], ["list"]):
            with self.subTest(arguments=arguments):
                result = self.run_ladder(*arguments)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("pass --suites-dir DIR or set GENTS_EVAL_SUITES_DIR", result.stderr)
                self.assertFalse(self.log.exists())

    def inference_config(self):
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        roots = [call[call.index("--root") + 1] for call in calls if call[:2] == ["config", "apply"]]
        return json.loads((pathlib.Path(roots[0]) / "pack_config.json").read_text())

    def test_trials_run_the_shipped_backend_default_unless_overridden(self):
        result = self.run_ladder("all", "--concurrency", "3")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.inference_config()["inference_backends"][0]["max_concurrent"], 3)
        self.log.unlink()
        self.env.pop("GENTS_EVAL_PER_TRIAL")
        result = self.run_ladder("all", "--concurrency", "3")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("max_concurrent", self.inference_config()["inference_backends"][0])
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        batch = next(call for call in calls if call[:3] == ["utils", "eval", "batch"])
        self.assertEqual(batch[batch.index("--concurrency") + 1], "3")
        self.assertIn("the backend default of calls per trial", result.stderr)

    def test_default_sampling_sets_only_temperature(self):
        self.env.pop("GENTS_EVAL_TOP_P", None)
        self.env.pop("GENTS_EVAL_TEMPERATURE", None)
        result = self.run_ladder("all", "--concurrency", "3")
        self.assertEqual(result.returncode, 0, result.stderr)
        sampling = self.inference_config()["inference_sampling"][0]
        self.assertEqual(sampling["temperature"], 1.0)
        self.assertNotIn("top_p", sampling)

    def test_explicit_top_p_reaches_the_profile(self):
        result = self.run_ladder("all", "--concurrency", "3", GENTS_EVAL_TOP_P="0.8")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.inference_config()["inference_sampling"][0]["top_p"], 0.8)

    def test_empty_sampling_leaves_the_target_defaults(self):
        result = self.run_ladder("all", "--concurrency", "3", GENTS_EVAL_TEMPERATURE="", GENTS_EVAL_TOP_P="")
        self.assertEqual(result.returncode, 0, result.stderr)
        sampling = self.inference_config()["inference_sampling"][0]
        self.assertNotIn("temperature", sampling)
        self.assertNotIn("top_p", sampling)
        self.assertIn("temperature target, top_p target", result.stderr)

    def test_target_file_overrides_the_named_target(self):
        target = json.loads((self.scripts / "targets/workstation-1.json").read_text())
        target["inference_backends"][0]["endpoint"] = "http://model.invalid/v1"
        target["inference_profiles"][0]["model_name"] = "file-model"
        path = self.root / "elsewhere.json"
        path.write_text(json.dumps(target))
        result = self.run_ladder("all", "--concurrency", "3", GENTS_EVAL_TARGET="ci", GENTS_EVAL_TARGET_FILE=str(path))
        self.assertEqual(result.returncode, 0, result.stderr)
        config = self.inference_config()
        self.assertEqual(config["inference_backends"][0]["endpoint"], "http://model.invalid/v1")
        self.assertEqual(config["inference_profiles"][0]["profile_id"], "did:test:node:default")
        self.assertEqual(config["inference_profiles"][0]["model_name"], "file-model")
        plan = json.loads(next(self.home.glob("batch-*.json")).read_text())
        for run in plan["runs"]:
            self.assertIn("engineer=did:test:node:default", run["args"])

    def test_repeated_launches_retain_distinct_saved_plans_and_subjects(self):
        for mode in ("default", "off"):
            self.log.unlink(missing_ok=True)
            result = self.run_ladder("all", "--concurrency", "3", GENTS_EVAL_AGENT_MEMORY=mode)
            self.assertEqual(result.returncode, 0, result.stderr)
        plans = sorted(self.home.glob("batch-*.json"))
        self.assertEqual(len(plans), 2)
        run_ids = []
        subjects = []
        for plan in plans:
            paths = set()
            for run in json.loads(plan.read_text())["runs"]:
                args = run["args"]
                run_ids.append(args[args.index("--run-id") + 1])
                subject = args[args.index("--cell") + 1].split("=", 1)[1].rsplit(":", 1)[0]
                paths.add(pathlib.Path(subject))
            subjects.append(paths)
        self.assertEqual(len(run_ids), 8)
        self.assertEqual(len(set(run_ids)), 8)
        self.assertTrue(subjects[0].isdisjoint(subjects[1]))
        for paths, expected in zip(subjects, (False, True)):
            self.assertEqual(len(paths), 2)
            for subject in paths:
                receipt = json.loads(subject.with_name(subject.name + ".receipt.json").read_text())
                self.assertEqual("benchmark-memory-off" in receipt["fixtures"], expected)

    def test_missing_default_agent_stops_before_config_apply(self):
        result = self.run_ladder("all", MISSING_DEFAULT_AGENT="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("initialized node has no unambiguous default agent", result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertFalse(any(call[:2] == ["config", "apply"] for call in calls))
        self.assertFalse(any(call[:3] == ["utils", "eval", "batch"] for call in calls))

    def test_failed_config_apply_reports_validation_details(self):
        result = self.run_ladder("all", FAIL_CONFIG_APPLY="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("specific validation failure", result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertFalse(any(call[:3] == ["utils", "eval", "batch"] for call in calls))

    def test_help_does_not_initialize_or_call_cli(self):
        result = self.run_ladder("--help")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(self.log.exists())
        script = (self.scripts / "run-ladder.sh").read_text().splitlines()
        header = [line[2:] if line.startswith("# ") else line[1:] for line in script[1:script.index("set -euo pipefail")]]
        self.assertEqual(result.stdout.splitlines(), header)

    def test_invalid_matrix_stops_before_any_cli_call(self):
        (self.scripts / "matrix.json").write_text("{invalid")
        result = self.run_ladder("all")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("JSONDecodeError", result.stderr)
        self.assertFalse(self.log.exists())

    def test_rejects_duplicate_splits_before_any_cli_call(self):
        result = self.run_ladder("all", GENTS_EVAL_SPLITS="train train")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("distinct", result.stderr)
        self.assertFalse(self.log.exists())

    def test_plan_rejects_duplicate_run_ids(self):
        script = (self.scripts / "run-ladder.sh").read_text()
        program = script.split("<<'PYPLAN'\n", 1)[1].split("\nPYPLAN", 1)[0]
        plan = self.root / "duplicate.json"
        plan.write_text(json.dumps({"runs": [{"args": ["definition", "--run-id", "same"]}]}))
        import sys
        from unittest.mock import patch
        arguments = ["plan", str(plan), "definition", str(self.root), "profile", "train", "3", "2", "same", "divergences.json"]
        before = plan.read_bytes()
        with patch.object(sys, "argv", arguments):
            with self.assertRaisesRegex(SystemExit, "duplicate run id"):
                exec(compile(program, "run-ladder.sh:plan", "exec"), {})
        self.assertEqual(plan.read_bytes(), before)

    def test_rejects_zero_trial_capacity_before_any_cli_call(self):
        result = self.run_ladder("all", "--concurrency", "2")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("at least", result.stderr)
        self.assertFalse(self.log.exists())

    def test_rejects_empty_selected_runs_without_batch(self):
        for pack in self.fixtures.rglob("pack_config.json"):
            config = json.loads(pack.read_text())
            for definition in config.get("eval_definitions", []):
                definition["cases"] = []
            pack.write_text(json.dumps(config))
        result = self.run_ladder("all", "--target", "workstation-2", "--concurrency", "3")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("contain no runs", result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertFalse(any(call[:3] == ["utils", "eval", "batch"] for call in calls))

    def test_trial_timeout_defaults_overrides_disables_and_rejects_invalid(self):
        result = self.run_ladder("all", "--concurrency", "3")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        batch = next(call for call in calls if call[:3] == ["utils", "eval", "batch"])
        self.assertEqual(batch[batch.index("--trial-timeout") + 1], "2400")

        self.log.unlink()
        result = self.run_ladder("all", "--concurrency", "3", "--trial-timeout", "900")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        batch = next(call for call in calls if call[:3] == ["utils", "eval", "batch"])
        self.assertEqual(batch[batch.index("--trial-timeout") + 1], "900")

        for disabled in ("0", "00", ""):
            with self.subTest(disabled=disabled):
                self.log.unlink()
                result = self.run_ladder("all", "--concurrency", "3", GENTS_EVAL_TRIAL_TIMEOUT=disabled)
                self.assertEqual(result.returncode, 0, result.stderr)
                calls = [json.loads(line) for line in self.log.read_text().splitlines()]
                batch = next(call for call in calls if call[:3] == ["utils", "eval", "batch"])
                self.assertNotIn("--trial-timeout", batch)
                self.assertIn("env -u GENTS_EVAL_TRIAL_TIMEOUT", result.stderr)

        self.log.unlink()
        result = self.run_ladder("all", "--concurrency", "3", "--trial-timeout", "abc")
        self.assertEqual(result.returncode, 2)
        self.assertIn("--trial-timeout", result.stderr)
        self.assertFalse(self.log.exists())

    def test_allow_node_oauth_defaults_off_forwards_when_enabled_and_rejects_invalid(self):
        result = self.run_ladder("all", "--concurrency", "3")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        batch = next(call for call in calls if call[:3] == ["utils", "eval", "batch"])
        self.assertNotIn("--allow-node-oauth", batch)

        for label, arguments, env in (
            ("flag", ("all", "--concurrency", "3", "--allow-node-oauth"), {}),
            ("env", ("all", "--concurrency", "3"), {"GENTS_EVAL_ALLOW_NODE_OAUTH": "1"}),
        ):
            with self.subTest(label=label):
                self.log.unlink()
                result = self.run_ladder(*arguments, **env)
                self.assertEqual(result.returncode, 0, result.stderr)
                calls = [json.loads(line) for line in self.log.read_text().splitlines()]
                batch = next(call for call in calls if call[:3] == ["utils", "eval", "batch"])
                self.assertIn("--allow-node-oauth", batch)
                self.assertIn("--allow-node-oauth", result.stderr)

        self.log.unlink()
        result = self.run_ladder("all", "--concurrency", "3", GENTS_EVAL_ALLOW_NODE_OAUTH="maybe")
        self.assertEqual(result.returncode, 2)
        self.assertIn("GENTS_EVAL_ALLOW_NODE_OAUTH", result.stderr)
        self.assertFalse(self.log.exists())

        result = self.run_ladder(
            "all",
            "--concurrency",
            "3",
            "--allow-node-oauth",
            GENTS_EVAL_COMMAND_EXECUTION="unrestricted",
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("host bash", result.stderr)
        self.assertFalse(self.log.exists())

    def test_target_home_preserves_existing_home_profile_and_requires_init(self):
        stub = self.bin / "gents"
        stub.write_text(stub.read_text().replace("assert len(applied) == 3, applied", "assert len(applied) in (2, 3), applied"))
        self.env.pop("GENTS_EVAL_PER_TRIAL", None)
        result = self.run_ladder("all", "--target", "home", "--concurrency", "3", "--allow-node-oauth")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        applied = [call[call.index("--root") + 1] for call in calls if call[:2] == ["config", "apply"]]
        self.assertEqual(len(applied), 2, "only suite definitions should be applied for --target home")
        batch = next(call for call in calls if call[:3] == ["utils", "eval", "batch"])
        self.assertIn("--allow-node-oauth", batch)
        plan = json.loads(pathlib.Path(batch[batch.index("--plan") + 1]).read_text())
        for run in plan["runs"]:
            args = run["args"]
            self.assertNotIn("--profile", args)

        for conflict_env in (
            {"GENTS_EVAL_TARGET_FILE": str(self.scripts / "targets/workstation-1.json")},
            {"GENTS_EVAL_PER_TRIAL": "3"},
            {"GENTS_EVAL_REASONING": "high"},
            {"GENTS_EVAL_TEMPERATURE": "0.7"},
            {"GENTS_EVAL_TOP_P": "0.9"},
        ):
            with self.subTest(conflict_env=conflict_env):
                self.log.unlink(missing_ok=True)
                result = self.run_ladder("all", "--target", "home", "--concurrency", "3", **conflict_env)
                self.assertEqual(result.returncode, 2)
                self.assertIn("--target home", result.stderr)
                self.assertFalse(self.log.exists())

        self.log.unlink(missing_ok=True)
        uninitialized = self.root / "uninitialized-home"
        result = self.run_ladder("all", "--target", "home", "--concurrency", "3", GENTS_EVAL_HOME=str(uninitialized))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("requires an initialized GENTS_EVAL_HOME with init.json", result.stderr)
        self.assertFalse(self.log.exists())

    def test_workstation_targets_enable_replay_plaintext_reasoning_and_warn_when_omitted(self):
        for target_name in ("workstation-1", "workstation-2"):
            with self.subTest(target=target_name):
                self.log.unlink(missing_ok=True)
                result = self.run_ladder("all", "--target", target_name, "--concurrency", "3")
                self.assertEqual(result.returncode, 0, result.stderr)
                profile = self.inference_config()["inference_profiles"][0]
                self.assertIs(profile.get("replay_plaintext_reasoning"), True)
                self.assertNotIn("replay_plaintext_reasoning is unset or false", result.stderr)

        for value in (None, False):
            with self.subTest(replay_plaintext_reasoning=value):
                self.log.unlink(missing_ok=True)
                target = json.loads((self.scripts / "targets/workstation-2.json").read_text())
                target["inference_backends"][0]["provider_kind"] = "OpenAiCompatible"
                if value is None:
                    target["inference_profiles"][0].pop("replay_plaintext_reasoning", None)
                else:
                    target["inference_profiles"][0]["replay_plaintext_reasoning"] = False
                path = self.root / f"compat-{value}.json"
                path.write_text(json.dumps(target))
                result = self.run_ladder("all", "--concurrency", "3", GENTS_EVAL_TARGET_FILE=str(path))
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("replay_plaintext_reasoning is unset or false", result.stderr)

        for provider_kind in ("OpenAiCompatible", "Vllm"):
            for effort in ("minimal", "ultra"):
                with self.subTest(provider_kind=provider_kind, effort=effort):
                    self.log.unlink(missing_ok=True)
                    target = json.loads((self.scripts / "targets/workstation-2.json").read_text())
                    target["inference_backends"][0]["provider_kind"] = provider_kind
                    target["inference_backends"][0].pop("openai_wire_api", None)
                    target["inference_profiles"][0].pop("replay_plaintext_reasoning", None)
                    path = self.root / f"default-wire-{provider_kind}-{effort}.json"
                    path.write_text(json.dumps(target))
                    result = self.run_ladder(
                        "all", "--concurrency", "3", GENTS_EVAL_TARGET_FILE=str(path), GENTS_EVAL_REASONING=effort
                    )
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn("replay_plaintext_reasoning is unset or false", result.stderr)

        self.log.unlink(missing_ok=True)
        target = json.loads((self.scripts / "targets/workstation-2.json").read_text())
        target["inference_backends"][0]["provider_kind"] = "OpenAiCompatible"
        target["inference_backends"][0].pop("openai_wire_api", None)
        target["inference_profiles"][0].pop("replay_plaintext_reasoning", None)
        path = self.root / "compat-reasoning-none.json"
        path.write_text(json.dumps(target))
        result = self.run_ladder(
            "all", "--concurrency", "3", GENTS_EVAL_TARGET_FILE=str(path), GENTS_EVAL_REASONING="none"
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("replay_plaintext_reasoning is unset or false", result.stderr)


if __name__ == "__main__":
    unittest.main()

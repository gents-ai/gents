from decimal import Decimal
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

SOURCE = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(SOURCE / "scripts/evals"))
from release_evidence import attribute_failures, check, compare, required_cases  # noqa: E402
from test_suites import commit, write_suite  # noqa: E402


class ReleaseEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.configuration = {"model": "candidate", "gents_revision": "candidate-sha",
                              "suites_revision": "suites-sha", "command_execution": "unrestricted"}
        self.expected = {"first": {("first", "case-a", "train"), ("first", "case-b", "validation")},
                         "second": {("second", "case-c", "validation")}}

    def report(self, *rows, **overrides):
        return {**self.configuration, "scope": "suites", "concurrency": 2, "trials": 3,
                "reasoning_effort": "high", "outcome": "pass", "divergences": [], "seed_base": 1000,
                "agent_memory": "default", **overrides, "cases": {
            f"{suite}/{case}": {"suite": suite, "case_id": case, "split": split,
                              "planned": 3, "finished": finished, "passes": passes,
                              "trials": [{"trial_index": index,
                                          "class": "pass" if index < passes else "fail",
                                          "seed": overrides.get("seed_base", 1000) + index}
                                         for index in range(finished)]}
            for suite, case, split, finished, passes in rows
        }}

    def test_complete_reports_pass_each_suite_only_at_its_explicit_bar(self):
        reports = [self.report(("first", "case-a", "train", 3, 3),
                               ("first", "case-b", "validation", 3, 2)),
                   self.report(("second", "case-c", "validation", 3, 2))]
        result = check(self.expected, reports, self.configuration, 3, Decimal("0.7"))
        self.assertEqual(result["suites"]["first"]["status"], "passes")
        self.assertEqual(result["suites"]["second"]["status"], "below_bar")
        self.assertFalse(result["passed"])
        self.assertTrue(check(self.expected, reports, self.configuration, 3, Decimal("0.65"))["passed"])

    def test_candidate_only_cannot_pool_different_launch_settings(self):
        first = self.report(("first", "case-a", "train", 3, 3),
                            ("first", "case-b", "validation", 3, 3))
        second = self.report(("second", "case-c", "validation", 3, 3))
        for name, value in {"reasoning_effort": "low", "scope": "case", "concurrency": 3,
                            "trials": 4, "shards": 2, "subject": "another"}.items():
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, name):
                check(self.expected, [first, {**second, name: value}], self.configuration, 3, Decimal("1"))
        for name in ("reasoning_effort", "scope", "concurrency", "trials"):
            with self.subTest(missing=name), self.assertRaisesRegex(ValueError, name):
                check(self.expected, [{**first, name: None}], self.configuration, 3, Decimal("1"))

    def test_diagnose_failures_even_in_passing_suites(self):
        report = self.report(("first", "case-a", "train", 3, 2))
        result = check({"first": {("first", "case-a", "train")}}, [report],
                       self.configuration, 3, Decimal("0.5"))
        record = dict(suite="first", case_id="case-a", split="train", cause="product",
                      issue="https://github.com/gents-ai/gents/issues/42")
        self.assertTrue(result["passed"])
        for invalid in ([], [record, record], [dict(record, split="validation")],
                        [dict(record, cause="grader", issue=None)], [dict(record, cause="other")],
                        [dict(record, issue="https://github.com/gents-ai/gents/pull/42")]):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                attribute_failures(result, invalid)
        attribute_failures(result, [record])
        self.assertEqual(result["failed_cases"][0]["diagnosis"]["issue"], record["issue"])

    def test_absent_or_ungraded_case_blocks_even_when_report_succeeded(self):
        report = self.report(("first", "case-a", "train", 2, 2),
                             ("second", "case-c", "validation", 3, 3))
        result = check(self.expected, [report], self.configuration, 3, Decimal("0.5"))
        self.assertFalse(result["passed"])
        self.assertEqual(result["suites"]["first"]["status"], "insufficient_evidence")
        self.assertEqual(result["suites"]["first"]["missing_cases"], [("case-b", "validation")])
        self.assertEqual(result["suites"]["first"]["incomplete_cases"], [("case-a", "train")])

    def test_ungraded_observations_are_distinct_from_missing_trials_and_failed_grades(self):
        key = ("first", "case-a", "train")
        for contained in (False, True):
            report = self.report((*key, 1, 0), outcome="fail")
            case = report["cases"]["first/case-a"]
            observation = ({"state": "unreadable", "attempts": 2, "class": None} if contained else
                           {"class": "abandoned", "stages": [{"terminal_state": "cancelled"}]})
            if contained:
                report["trials_detail"] = [
                    dict(suite=key[0], case_id=key[1], split=key[2], trial_index=1, **observation),
                    dict(suite=key[0], case_id=key[1], split=key[2], state="done", **case.pop("trials")[0]),
                ]
            else:
                case["trials"].append(dict(trial_index=1, **observation))
            result = check({"first": {key}}, [report], self.configuration, 3, Decimal("0"))
            self.assertFalse(result["passed"])
            self.assertEqual(result["suites"]["first"]["graded"], 1)
            self.assertEqual(result["failed_cases"][0]["trials"], [{"trial_index": 0}])
            self.assertEqual(result["incomplete_evidence"], [{
                "suite": key[0], "case_id": key[1], "split": key[2], "planned": 3,
                "unobserved": 1, "ungraded": [dict(trial_index=1, **observation)],
            }])

    def test_duplicate_incomparable_and_unusable_reports_are_refused(self):
        row = ("first", "case-a", "train", 3, 3)
        for reports, message in (([self.report(row), self.report(row)], "multiple results"),
                                 ([self.report(row, model="other")], "model does not match"),
                                 ([self.report(row, outcome="skipped")], "completed eval outcome")):
            with self.subTest(message=message), self.assertRaisesRegex(ValueError, message):
                check(self.expected, reports, self.configuration, 3, Decimal("0.5"))

    def test_binary_not_checkout_divergence_is_refused(self):
        report = self.report(
            ("first", "case-a", "train", 3, 3),
            divergences=[{"severity": "narrows", "kind": "binary_not_checkout",
                          "detail": "gents was built from old, the launcher checkout is at new"}],
        )
        with self.assertRaisesRegex(ValueError, "binary does not match"):
            check(self.expected, [report], self.configuration, 3, Decimal("0.5"))

    def test_a_report_from_another_dirty_or_unrecorded_suites_revision_is_refused(self):
        run = {"scope": "suites", "concurrency": 2, "trials": 3, "seed_base": 1000,
               "agent_memory": "default", "reasoning_effort": "high"}
        case = ("first", "case-a", "train")
        expected = {"first": {case}}
        candidate = self.report((*case, 3, 3), **run)
        stock = self.report((*case, 3, 3), model="stock", **run)

        def compared(candidate, stock):
            return compare(expected, [candidate], [stock], self.configuration, "stock", 3, Decimal("1"), Decimal("0"))

        self.assertTrue(compared(candidate, stock)["passed"])
        for revision in ("other-suites-sha", "suites-sha-dirty", None):
            with self.subTest(revision=revision):
                with self.assertRaisesRegex(ValueError, "suites_revision does not match"):
                    check(expected, [dict(candidate, suites_revision=revision)], self.configuration, 3, Decimal("1"))
                with self.assertRaisesRegex(ValueError, "suites_revision does not match"):
                    compared(dict(candidate, suites_revision=revision), stock)
                with self.assertRaisesRegex(ValueError, "suites_revision does not match"):
                    compared(candidate, dict(stock, suites_revision=revision))
        unrecorded = dict(candidate)
        del unrecorded["suites_revision"]
        with self.assertRaisesRegex(ValueError, "suites_revision does not match"):
            check(expected, [unrecorded], self.configuration, 3, Decimal("1"))

    def test_the_required_revisions_are_the_clean_checkouts_the_gate_runs_against(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary).resolve()
            (root / "repo/scripts/evals").mkdir(parents=True)
            for name in ("release_evidence.py", "suites.py"):
                shutil.copy(SOURCE / "scripts/evals" / name, root / "repo/scripts/evals")
            gents = commit(root / "repo")
            write_suite(root / "engineer/suites", "first", "first", [("case_a", "train", [1])])
            suites_head = commit(root / "engineer")
            configuration = {"model": "candidate", "sampling": "target", "command_execution": "off", "isolation": "embedded"}

            def gate(suites_revision, gents_revision=gents, passes=3, diagnoses=None, memory_control=False):
                self.configuration = {**configuration, "gents_revision": gents_revision, "suites_revision": suites_revision}
                (root / "result.json").write_text(json.dumps(self.report(("first", "case-a", "train", 3, passes))))
                options = []
                if memory_control:
                    control = self.report(("first", "case-a", "train", 3, 3), agent_memory="off",
                                          divergences=[{"kind": "agent_memory_off"}])
                    (root / "control.json").write_text(json.dumps(control))
                    options = ["--memory-off-baseline", "--baseline-report", str(root / "control.json"),
                               "--max-regression", "0"]
                if diagnoses is not None:
                    (root / "diagnoses.json").write_text(json.dumps(diagnoses))
                    options = ["--diagnoses", str(root / "diagnoses.json")]
                return subprocess.run(
                    [sys.executable, str(root / "repo/scripts/evals/release_evidence.py"), str(root / "result.json"),
                     "--suites-dir", str(root / "engineer/suites"), "--suite", "first", "--split", "train",
                     "--trials", "3", "--minimum-pass-rate", "0.5", "--model", "candidate", "--sampling", "target",
                     "--command-execution", "off", "--isolation", "embedded", *options], capture_output=True, text=True)

            accepted = gate(suites_head)
            self.assertEqual(accepted.returncode, 0, accepted.stderr)
            self.assertEqual(json.loads(accepted.stdout)["configuration"]["suites_revision"], suites_head)
            measured = gate(suites_head, memory_control=True)
            self.assertEqual(measured.returncode, 0, measured.stderr)
            self.assertEqual(json.loads(measured.stdout)["baseline"]["configuration"]["agent_memory"], "off")
            untriaged = gate(suites_head, passes=2)
            self.assertEqual(untriaged.returncode, 1, untriaged.stderr)
            self.assertFalse(json.loads(untriaged.stdout)["passed"])
            diagnosed = gate(suites_head, passes=2, diagnoses=[
                {"suite": "first", "case_id": "case-a", "split": "train", "cause": "model"}])
            self.assertEqual(diagnosed.returncode, 0, diagnosed.stderr)
            for revision in (f"{suites_head}-dirty", gents, None):
                with self.subTest(revision=revision):
                    refused = gate(revision)
                    self.assertEqual(refused.returncode, 2)
                    self.assertIn("report suites_revision does not match", refused.stderr)
            self.assertIn("report gents_revision does not match", gate(suites_head, suites_head).stderr)
            (root / "engineer/suites/first/cases/case_a.json").write_text("{}")
            dirty = gate(f"{suites_head}-dirty")
            self.assertEqual(dirty.returncode, 2)
            self.assertIn("clean suites checkout", dirty.stderr)

    def test_untracked_suite_files_and_a_failed_git_status_are_never_a_clean_checkout(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary).resolve()
            (root / "repo/scripts/evals").mkdir(parents=True)
            for name in ("release_evidence.py", "suites.py"):
                shutil.copy(SOURCE / "scripts/evals" / name, root / "repo/scripts/evals")
            gents = commit(root / "repo")
            write_suite(root / "engineer/suites", "first", "first", [("case_a", "train", [1])])
            suites_head = commit(root / "engineer")
            subprocess.run(["git", "-C", str(root / "engineer"), "config", "status.showUntrackedFiles", "no"], check=True)
            self.configuration = {"model": "candidate", "sampling": "target", "command_execution": "off",
                                  "isolation": "embedded", "gents_revision": gents, "suites_revision": suites_head}
            (root / "result.json").write_text(json.dumps(self.report(("first", "case-a", "train", 3, 3))))

            def gate():
                return subprocess.run(
                    [sys.executable, "-B", str(root / "repo/scripts/evals/release_evidence.py"), str(root / "result.json"),
                     "--suites-dir", str(root / "engineer/suites"), "--suite", "first", "--split", "train",
                     "--trials", "3", "--minimum-pass-rate", "1", "--model", "candidate", "--sampling", "target",
                     "--command-execution", "off", "--isolation", "embedded"], capture_output=True, text=True)

            self.assertEqual(gate().returncode, 0)
            (root / "engineer/suites/first/vectors").mkdir()
            (root / "engineer/suites/first/vectors/untracked.json").write_text("{}")
            untracked = gate()
            self.assertEqual(untracked.returncode, 2)
            self.assertIn("clean suites checkout", untracked.stderr)
            shutil.rmtree(root / "engineer/suites/first/vectors")
            self.assertEqual(gate().returncode, 0)
            (root / "engineer/.git/index").write_bytes(b"not an index")
            unknown = gate()
            self.assertNotEqual(unknown.returncode, 0)
            self.assertIn("git status failed", unknown.stderr)
            self.assertEqual(unknown.stdout, "")

    def test_standalone_gate_checks_recorded_seeds(self):
        case = ("first", "case-a", "train")
        report = self.report((*case, 3, 3))
        report["cases"]["first/case-a"]["trials"][1]["seed"] = 1000
        with self.assertRaisesRegex(ValueError, "trial 1 does not record its required seed"):
            check({"first": {case}}, [report], self.configuration, 3, Decimal("1"))

    def test_release_requires_verified_launch_evidence(self):
        case = ("first", "case-a", "train")
        for kind in ("divergences_unrecorded", "binary_unchecked", "checkout_dirty", "dirty_build",
                     "suites_unversioned", "agent_memory_off"):
            for fields in ({"divergences": [{"kind": kind}]}, {"smoke_runs": [{**self.configuration, "divergences": [{"kind": kind}]}]}):
                with self.subTest(kind=kind, fields=fields), self.assertRaisesRegex(ValueError, kind):
                    report = self.report((*case, 3, 3), **fields)
                    check({"first": {case}}, [report], self.configuration, 3, Decimal("1"))
        for fields in ({"divergences": None}, {"smoke_runs": [self.configuration]}, {"agent_memory": "off"}):
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                report = self.report((*case, 3, 3), **fields)
                check({"first": {case}}, [report], self.configuration, 3, Decimal("1"))

    def test_all_grades_cannot_hide_a_stopped_or_failed_launcher(self):
        case = ("first", "case-a", "train")

        def accepted(**fields):
            report = self.report((*case, 3, 3), **fields)
            return check({"first": {case}}, [report], self.configuration, 3, Decimal("1"))["passed"]

        ladder = dict(scope="ladder", shards=2, stopped_at_deadline=0)
        self.assertTrue(accepted(**ladder, launcher_exits=[0, 0]))
        for exits in ([0, 1], [None, 0], [0], [False, 0], None):
            with self.subTest(exits=exits), self.assertRaisesRegex(ValueError, "launcher"):
                accepted(**ladder, outcome="fail", launcher_exits=exits)
        stopped = dict(stopped_at_deadline=True, outcome="fail")
        with self.assertRaisesRegex(ValueError, "deadline"):
            accepted(**stopped)
        with self.assertRaisesRegex(ValueError, "deadline"):
            accepted(scope="smoke", smoke_runs=[{**self.configuration, **stopped, "divergences": []}])

    def test_smoke_runs_must_match_the_report_revisions_and_graded_cases(self):
        case = ("first", "case-a", "train")
        run = {**self.configuration, "divergences": [], "suite": case[0], "case_id": case[1],
               "target_sampling": True, "stopped_at_deadline": False}
        report = self.report((*case, 3, 3), scope="smoke", divergences=None, smoke_runs=[run])
        expected = {"first": {case}}
        self.assertTrue(check(expected, [report], self.configuration, 3, Decimal("1"))["passed"])
        for field in ("gents_revision", "suites_revision"):
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, f"smoke run {field}"):
                check(expected, [dict(report, smoke_runs=[run, dict(run, **{field: "other"})])],
                      self.configuration, 3, Decimal("1"))

        for runs in ([run, run], [dict(run, case_id="case-b")], [dict(run, target_sampling=False)],
                     [dict(run, stopped_at_deadline=None)]):
            report = self.report((*case, 3, 3), scope="smoke", divergences=None, smoke_runs=runs)
            with self.subTest(runs=runs), self.assertRaisesRegex(ValueError, "completed launch"):
                check({"first": {case}}, [report], self.configuration, 3, Decimal("1"))

    def test_contained_rows_cannot_be_silently_dropped_from_another_report(self):
        case = ("first", "case-a", "train")
        report = self.report((*case, 3, 3))
        stray = self.report(trials_detail=[{"suite": "first", "case_id": "case-a", "split": "train",
                                            "trial_index": 0, "state": "done", "class": "fail", "seed": 1000}])
        with self.assertRaisesRegex(ValueError, "without a case summary"):
            check({"first": {case}}, [report, stray], self.configuration, 3, Decimal("1"))

    def test_duplicate_trial_cannot_substitute_for_a_missing_trial(self):
        report = self.report(("first", "case-a", "train", 3, 3))
        report["cases"]["first/case-a"]["trials"][2]["trial_index"] = 1
        with self.assertRaisesRegex(ValueError, "duplicate trial index 1"):
            check(self.expected, [report], self.configuration, 3, Decimal("0.5"))

    def test_definition_and_subject_overrides_are_refused(self):
        case = ("first", "case-a", "train")
        for kind in ("definition_override", "subject_override"):
            divergence = {**self.configuration, "divergences": [{"kind": kind}]}
            for report_fields in (divergence, {"smoke_runs": [divergence]}):
                with self.subTest(kind=kind, fields=report_fields):
                    report = self.report((*case, 3, 3), **report_fields)
                    with self.assertRaisesRegex(ValueError, f"eval override: {kind}"):
                        check({"first": {case}}, [report], self.configuration, 3, Decimal("1"))

    def test_contained_report_requires_matching_completed_trial_rows(self):
        case = ("first", "case-a", "train")
        rows = [{"suite": case[0], "case_id": case[1], "split": case[2],
                 "state": "done", "class": "pass", "trial_index": index, "seed": 1000 + index} for index in range(3)]
        report = self.report((*case, 3, 3), trials_detail=rows)
        del report["cases"]["first/case-a"]["trials"]
        expected = {"first": {case}}
        self.assertTrue(check(expected, [report], self.configuration, 3, Decimal("1"))["passed"])
        report["trials_detail"] = [*rows[:2], {**rows[2], "state": "timed out"}]
        with self.assertRaisesRegex(ValueError, "trial 2 has class 'pass' with non-done state 'timed out'"):
            check(expected, [report], self.configuration, 3, Decimal("1"))
        report["trials_detail"] = [*rows[:2], {**rows[2], "split": "validation"}]
        with self.assertRaisesRegex(ValueError, "counts do not match"):
            check(expected, [report], self.configuration, 3, Decimal("1"))
        incomplete = self.report((*case, 2, 2), trials_detail=[*rows[:2], {**rows[2], "state": "timed out"}])
        del incomplete["cases"]["first/case-a"]["trials"]
        with self.assertRaisesRegex(ValueError, "trial 2 has class 'pass' with non-done state 'timed out'"):
            check(expected, [incomplete], self.configuration, 3, Decimal("1"))

    def test_checkout_divergence_inside_smoke_run_is_refused_and_null_smoke_runs_is_allowed(self):
        report = self.report(("first", "case-a", "train", 3, 3),
                             smoke_runs=[{**self.configuration, "divergences": [{"kind": "binary_not_checkout"}]}])
        with self.assertRaisesRegex(ValueError, "binary does not match"):
            check(self.expected, [report], self.configuration, 3, Decimal("0.5"))
        case = ("first", "case-a", "train")
        null_smoke = self.report((*case, 3, 3), smoke_runs=None)
        self.assertTrue(check({"first": {case}}, [null_smoke], self.configuration, 3, Decimal("1"))["passed"])

    def test_malformed_evidence_cannot_hide_a_checkout_mismatch(self):
        case = ("first", "case-a", "train")
        mismatch = {"kind": "binary_not_checkout"}
        for fields in ({"smoke_runs": {}}, {"smoke_runs": [None]},
                       {"divergences": mismatch}, {"divergences": [{}]},
                       {"smoke_runs": [{"divergences": [None]}]},
                       {"smoke_runs": [{"divergences": mismatch}]}):
            report = self.report((*case, 3, 3), **fields)
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                check({"first": {case}}, [report], self.configuration, 3, Decimal("1"))

    def test_usage_is_scoped_to_selected_grades_and_preserves_partial_coverage(self):
        case = ("first", "case-a", "train")
        report = self.report((*case, 3, 2), ("first", "case-b", "validation", 3, 3))
        trials = report["cases"]["first/case-a"]["trials"]
        for trial in trials:
            trial.update(tokens={"input": 10, "output": 0}, tool_calls=2, model_turns=3)
        trials[1]["tokens"]["input"] = None
        result = check({"first": {case}, "second": self.expected["second"]}, [report],
                       self.configuration, 3, Decimal("0.5"))
        self.assertEqual(result["suites"]["first"]["graded_usage"],
                         {"input_tokens": None, "output_tokens": 0, "tool_calls": 6, "model_turns": 9})
        self.assertIsNone(result["suites"]["second"]["graded_usage"])
        failure = result["failed_cases"][0]["trials"][0]
        self.assertEqual(failure["tokens"], {"input": 10, "output": 0})
        self.assertEqual(failure["tool_calls"], 2)

    def test_failure_evidence_includes_losing_trials_in_a_passing_case(self):
        case = ("first", "case-a", "train")
        embedded = self.report((*case, 3, 2))
        embedded["cases"]["first/case-a"]["trials"][2]["unmet"] = ["read: stale row"]
        contained_case = ("second", "case-c", "validation")
        contained = self.report((*contained_case, 3, 2), trials_detail=[
            {"suite": "second", "case_id": "case-c", "split": "validation", "state": "done",
             "class": "fail" if index == 0 else "pass", "trial_index": index, "seed": 1000 + index,
             "failed_verdicts": ["write/documents: row missing"] if index == 0 else []}
            for index in reversed(range(3))
        ])
        result = check({"first": {case}, "second": {contained_case}}, [contained, embedded],
                       self.configuration, 3, Decimal("0.65"))
        self.assertTrue(result["passed"])
        self.assertEqual(result["failed_cases"], [
            {"suite": "first", "case_id": "case-a", "split": "train",
             "trials": [{"trial_index": 2, "unmet": ["read: stale row"]}]},
            {"suite": "second", "case_id": "case-c", "split": "validation",
             "trials": [{"trial_index": 0, "failed_verdicts": ["write/documents: row missing"]}]},
        ])

    def test_case_inventory_comes_from_existing_suite_registry(self):
        with tempfile.TemporaryDirectory() as temporary:
            suite = pathlib.Path(temporary) / "hygiene_smoke"
            (suite / "cases").mkdir(parents=True)
            (suite / "suite.json").write_text(json.dumps({"id": "hygiene-smoke", "title": "Hygiene", "coverage": []}))
            (suite / "pack_config.json").write_text(json.dumps({"eval_definitions": [{
                "definition_id": "hygiene", "cases": ["./cases/totals.json", "./cases/held.json"]}]}))
            (suite / "cases/totals.json").write_text(json.dumps(
                {"case_id": "core-data-tables-totals", "split": "train", "stages": []}))
            (suite / "cases/held.json").write_text(json.dumps({"case_id": "held", "split": "held_out", "stages": []}))
            selected = required_cases(temporary, ["hygiene-smoke"], ["train", "validation"])
            self.assertEqual(selected, {"hygiene-smoke": {("hygiene-smoke", "core-data-tables-totals", "train")}})
            with self.assertRaisesRegex(ValueError, "unknown suite"):
                required_cases(temporary, ["nonexistent"], ["train"])
            with self.assertRaisesRegex(ValueError, "no selected cases"):
                required_cases(temporary, ["hygiene-smoke"], ["validation"])

    def test_comparison_requires_release_floor_and_margin_in_each_suite(self):
        run = {"scope": "suites", "concurrency": 2, "trials": 3, "seed_base": 1000,
               "agent_memory": "default", "reasoning_effort": "high"}
        stock = self.report(("first", "case-a", "train", 3, 3),
                            ("first", "case-b", "validation", 3, 3),
                            ("second", "case-c", "validation", 3, 1), model="stock", **run)
        candidate = self.report(("first", "case-a", "train", 3, 2),
                                ("first", "case-b", "validation", 3, 3),
                                ("second", "case-c", "validation", 3, 3), **run)

        def comparison(floor, margin):
            return compare(self.expected, [candidate], [stock], self.configuration, "stock", 3,
                           Decimal(floor), Decimal(margin))

        accepted = comparison("0.8", "0.17")
        self.assertTrue(accepted["passed"])
        self.assertEqual(accepted["baseline"]["suites"]["second"]["status"], "below_bar")
        rejected = comparison("0.8", "0.16")
        self.assertFalse(rejected["passed"])
        self.assertFalse(rejected["suites"]["first"]["within_margin"])
        self.assertTrue(rejected["suites"]["second"]["within_margin"])
        self.assertFalse(comparison("0.85", "0.17")["passed"])

        self.assertFalse(comparison("0.8", "0.166666666666666666666666666666666")["passed"])
        self.assertFalse(comparison("0.833333333333333333333333333333334", "0.17")["passed"])

    def test_memory_comparison_changes_only_memory_and_checks_launch_evidence(self):
        case = ("first", "case-a", "train")
        default = self.report((*case, 3, 2))
        off = self.report((*case, 3, 3), agent_memory="off", divergences=[{"kind": "agent_memory_off"}])

        def paired(candidate, control):
            return compare({"first": {case}}, [candidate], [control], self.configuration, None,
                           3, Decimal("0.5"), Decimal("0.3"))

        self.assertFalse(paired(default, off)["suites"]["first"]["within_margin"])
        self.assertTrue(paired(self.report((*case, 3, 3)), off)["passed"])
        for field, change in (("model", "other"), ("seed_base", 1), ("agent_memory", "default"),
                              ("divergences", [])):
            with self.subTest(field=field), self.assertRaises(ValueError):
                paired(default, dict(off, **{field: change}))
        with self.assertRaises(ValueError):
            paired(off, off)
        with self.assertRaises(ValueError):
            compare({"first": {case}}, [default], [off], self.configuration, "candidate",
                    3, Decimal("0.5"), Decimal("0.3"))

    def test_comparison_preserves_incomplete_evidence_and_rejects_configuration_drift(self):
        run = {"scope": "suites", "concurrency": 2, "trials": 3, "seed_base": 1000,
               "agent_memory": "default", "reasoning_effort": "high"}
        case = ("first", "case-a", "train")
        expected = {"first": {case}}
        candidate = self.report((*case, 3, 3), **run)
        stock = self.report((*case, 2, 2), model="stock", **run)
        result = compare(expected, [candidate], [stock], self.configuration, "stock", 3,
                         Decimal("0.5"), Decimal("1"))
        self.assertFalse(result["passed"])
        self.assertIsNone(result["suites"]["first"]["within_margin"])
        stock["concurrency"] = 4
        with self.assertRaisesRegex(ValueError, "concurrency does not match"):
            compare(expected, [candidate], [stock], self.configuration, "stock", 3, Decimal("0.5"), Decimal("1"))

    def test_comparison_requires_matched_seed_memory_and_reasoning_observations(self):
        run = {"scope": "suites", "concurrency": 2, "trials": 3, "seed_base": 1000,
               "agent_memory": "default", "reasoning_effort": "high"}
        case = ("first", "case-a", "train")
        candidate = self.report((*case, 3, 3), **run)

        def compare_stock(stock):
            return compare({"first": {case}}, [candidate], [stock], self.configuration, "stock", 3,
                           Decimal("1"), Decimal("0"))

        for field, value in {"seed_base": 2000, "agent_memory": "off", "reasoning_effort": "low"}.items():
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, f"{field} does not match"):
                compare_stock(self.report((*case, 3, 3), model="stock", **{**run, field: value}))
        stock = self.report((*case, 3, 3), model="stock", **run)
        self.assertTrue(compare_stock(stock)["passed"])
        with self.assertRaisesRegex(ValueError, "agent_memory_off"):
            compare_stock(dict(stock, divergences=[{"kind": "agent_memory_off"}]))
        stock["cases"]["first/case-a"]["trials"][1]["seed"] = 9999
        with self.assertRaisesRegex(ValueError, "trial 1 does not record its required seed"):
            compare_stock(stock)


if __name__ == "__main__":
    unittest.main()

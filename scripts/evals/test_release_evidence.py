from decimal import Decimal
import unittest

from release_evidence import check, compare, required_cases, ROOT


class ReleaseEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.configuration = {"model": "candidate", "gents_revision": "candidate-sha",
                              "command_execution": "unrestricted"}
        self.expected = {"first": {("first", "case-a", "train"), ("first", "case-b", "validation")},
                         "second": {("second", "case-c", "validation")}}

    def report(self, *rows, **overrides):
        return {**self.configuration, "outcome": "pass", **overrides, "cases": {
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

    def test_absent_or_ungraded_case_blocks_even_when_report_succeeded(self):
        report = self.report(("first", "case-a", "train", 2, 2),
                             ("second", "case-c", "validation", 3, 3))
        result = check(self.expected, [report], self.configuration, 3, Decimal("0.5"))
        self.assertFalse(result["passed"])
        self.assertEqual(result["suites"]["first"]["status"], "insufficient_evidence")
        self.assertEqual(result["suites"]["first"]["missing_cases"], [("case-b", "validation")])
        self.assertEqual(result["suites"]["first"]["incomplete_cases"], [("case-a", "train")])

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
                          "detail": "gents was built from old, the suites come from new"}],
        )
        with self.assertRaisesRegex(ValueError, "binary does not match"):
            check(self.expected, [report], self.configuration, 3, Decimal("0.5"))

    def test_duplicate_trial_cannot_substitute_for_a_missing_trial(self):
        report = self.report(("first", "case-a", "train", 3, 3))
        report["cases"]["first/case-a"]["trials"][2]["trial_index"] = 1
        with self.assertRaisesRegex(ValueError, "duplicate trial index 1"):
            check(self.expected, [report], self.configuration, 3, Decimal("0.5"))

    def test_definition_and_subject_overrides_are_refused(self):
        case = ("first", "case-a", "train")
        for kind in ("definition_override", "subject_override"):
            divergence = {"divergences": [{"kind": kind}]}
            for report_fields in (divergence, {"smoke_runs": [divergence]}):
                with self.subTest(kind=kind, fields=report_fields):
                    report = self.report((*case, 3, 3), **report_fields)
                    with self.assertRaisesRegex(ValueError, f"eval override: {kind}"):
                        check({"first": {case}}, [report], self.configuration, 3, Decimal("1"))

    def test_contained_report_requires_matching_completed_trial_rows(self):
        case = ("first", "case-a", "train")
        rows = [{"suite": case[0], "case_id": case[1], "split": case[2],
                 "state": "done", "class": "pass", "trial_index": index} for index in range(3)]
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
                             smoke_runs=[{"divergences": [{"kind": "binary_not_checkout"}]}])
        with self.assertRaisesRegex(ValueError, "binary does not match"):
            check(self.expected, [report], self.configuration, 3, Decimal("0.5"))
        case = ("first", "case-a", "train")
        null_smoke = self.report((*case, 3, 3), smoke_runs=None)
        self.assertTrue(check({"first": {case}}, [null_smoke], self.configuration, 3, Decimal("1"))["passed"])

    def test_failure_evidence_includes_losing_trials_in_a_passing_case(self):
        case = ("first", "case-a", "train")
        embedded = self.report((*case, 3, 2))
        embedded["cases"]["first/case-a"]["trials"][2]["unmet"] = ["read: stale row"]
        contained_case = ("second", "case-c", "validation")
        contained = self.report((*contained_case, 3, 2), trials_detail=[
            {"suite": "second", "case_id": "case-c", "split": "validation", "state": "done",
             "class": "fail" if index == 0 else "pass", "trial_index": index,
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
        selected = required_cases(ROOT, ["hygiene-smoke"], ["train", "validation"])
        self.assertIn(("hygiene-smoke", "kiln-flag-and-question", "train"), selected["hygiene-smoke"])
        with self.assertRaisesRegex(ValueError, "unknown suite"):
            required_cases(ROOT, ["nonexistent"], ["train"])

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
        stock["cases"]["first/case-a"]["trials"][1]["seed"] = 9999
        with self.assertRaisesRegex(ValueError, "trial 1 does not record its required seed"):
            compare_stock(stock)


if __name__ == "__main__":
    unittest.main()

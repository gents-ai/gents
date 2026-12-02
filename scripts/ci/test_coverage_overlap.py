import unittest
from pathlib import Path

from coverage_overlap import Coverage, Run, function_spans, report, source_lines


class CoverageExportTests(unittest.TestCase):
    def test_function_location_uses_mapping_file_and_collapses_instantiations(self):
        root = Path("/workspace")
        function = {
            "name": "first_symbol",
            "count": 1,
            "filenames": ["/dependency/lib.rs", "/workspace/crate.rs"],
            "regions": [[3, 2, 3, 14, 1, 1, 0, 0]],
        }
        exported = {"data": [{"functions": [
            function,
            {**function, "name": "other_symbol"},
            {**function, "count": 0, "regions": [[7, 1, 7, 8, 0, 1, 0, 0]]},
            {**function, "regions": [[3, 2, 3, 14, 1, 0, 0, 0]]},
        ]}]}
        reached = {("crate.rs", 3, 2, 3, 14)}
        self.assertEqual(set(function_spans(root, exported, inventory=False)), reached)
        self.assertEqual(
            set(function_spans(root, exported, inventory=True)),
            reached | {("crate.rs", 7, 1, 7, 8)},
        )

    def test_lcov_includes_zero_count_in_inventory_only(self):
        root = Path("/workspace")
        exported = (
            "SF:/workspace/crate.rs\nDA:2,4\nDA:3,0\nend_of_record\n"
            "SF:/dependency/lib.rs\nDA:1,4\nend_of_record\n"
        )
        self.assertEqual(set(source_lines(root, exported, inventory=False)), {("crate.rs", 2)})
        self.assertEqual(
            set(source_lines(root, exported, inventory=True)), {("crate.rs", 2), ("crate.rs", 3)}
        )


class CoverageReportTests(unittest.TestCase):
    def test_candidates_require_both_dimensions_and_strictly_lower_cost(self):
        covered_function = ("crate.rs", 1, 1, 1, 9)
        other_function_on_same_line = ("crate.rs", 1, 10, 1, 20)
        third_function = ("crate.rs", 4, 1, 4, 9)
        first_line = ("crate.rs", 1)
        extra_line = ("crate.rs", 2)
        untouched_line = ("crate.rs", 4)
        first_test = Coverage({covered_function}, {first_line})
        same_line = Coverage({other_function_on_same_line}, {first_line})
        extra_coverage = Coverage({covered_function}, {first_line, extra_line})
        inventory = Coverage(
            {covered_function, other_function_on_same_line, third_function},
            {first_line, extra_line, untouched_line},
        )
        runs = [
            Run("runtime/integration", "expensive", 9, first_test),
            Run("client/integration", None, 7, first_test),
            Run("owner/integration", "conformance_replay", 1, first_test),
            Run("owner/integration", "same_cost", 1, first_test),
            Run("other/integration", None, 4, extra_coverage),
            Run("other/integration", "separate_function", 2, same_line),
            Run("empty/integration", None, 10, Coverage(set(), set())),
        ]

        result = report(inventory, runs)

        self.assertEqual(
            [(entry["binary"], entry["test"]) for entry in result["candidates"]],
            [("runtime/integration", "expensive"), ("client/integration", None)],
        )
        for entry in result["candidates"]:
            self.assertEqual(entry["covered_by"]["test"], "conformance_replay")
        self.assertEqual(
            result["uncovered_in_measured_runs"],
            {"functions": [third_function], "lines": [untouched_line]},
        )


    def test_whole_binary_does_not_count_as_replacement_for_its_own_test(self):
        inventory = Coverage({("owner.rs", 1, 1, 1, 9)}, {("owner.rs", 1)})
        runs = [Run("owner/integration", None, 1, inventory),
                Run("owner/integration", "expensive", 2, inventory)]
        self.assertEqual(report(inventory, runs)["candidates"], [])


if __name__ == "__main__":
    unittest.main()

import os
import tempfile
import unittest
from unittest.mock import patch
from pathlib import Path

from coverage_overlap import Coverage, Run, cargo_test_environment, cargo_test_manifest, function_spans, measure, report, source_lines


class CoverageExportTests(unittest.TestCase):
    def test_measured_runs_need_independent_profiles_and_numeric_costs(self):
        inventory = Coverage({"function"}, {("lib.rs", 1)})
        suite = {"binary": "unit", "objects": ["unit"], "seconds": 10, "profile": "suite"}
        with tempfile.TemporaryDirectory() as directory, patch("coverage_overlap.export", return_value=inventory):
            root = Path(directory)
            (root / "suite").touch()
            os.link(root / "suite", root / "alias")
            individual = dict(suite, test="one", seconds=1, profile="alias")
            with self.assertRaisesRegex(ValueError, "reused profile"):
                measure({"runs": [suite, individual]}, root, root, None, inventory)
            with self.assertRaisesRegex(ValueError, "positive elapsed"):
                measure({"runs": [dict(suite, seconds=True)]}, root, root, None, inventory)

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


class CargoCoverageTests(unittest.TestCase):
    def test_only_selected_harnesses_become_runs_and_can_profile_child_binaries(self):
        packages = {"selected": {"name": "owner", "manifest_path": "/workspace/owner/Cargo.toml"}}
        artifacts = [
            {"package_id": package, "executable": executable,
             "profile": {"test": test}, "target": {"name": name, "kind": [kind]}}
            for package, executable, test, name, kind in [
                ("selected", "/build/libtest", True, "owner", "lib"),
                ("selected", "/build/integration", True, "integration", "test"),
                ("selected", "/build/helper", False, "helper", "bin"),
                ("selected", "/build/build-script", False, "build-script", "custom-build"),
                ("dependency", "/build/dependency-test", True, "dependency", "lib"),
                ("dependency", "/build/dependency-bin", False, "dependency-bin", "bin"),
            ]
        ]
        manifest = cargo_test_manifest(packages, artifacts, ["owner/lib::test_module::test_name"])
        self.assertEqual(manifest, {"binaries": [
            {"binary": "owner/integration", "objects": ["/build/integration", "/build/helper"],
             "tests": [], "cwd": "/workspace/owner", "bins": {"helper": "/build/helper"}},
            {"binary": "owner/lib", "objects": ["/build/libtest", "/build/helper"],
             "tests": ["test_module::test_name"], "cwd": "/workspace/owner", "bins": {}},
        ]})
        integration, unit = manifest["binaries"]
        self.assertEqual(cargo_test_environment(integration, "/workspace/owner"), {
            "CARGO_MANIFEST_DIR": "/workspace/owner", "CARGO_BIN_EXE_helper": "/build/helper"})
        self.assertEqual(cargo_test_environment(unit, "/workspace/owner"),
                         {"CARGO_MANIFEST_DIR": "/workspace/owner"})
        self.assertEqual(cargo_test_environment({"binary": "external"}, "/workspace/owner"),
                         {"CARGO_MANIFEST_DIR": "/workspace/owner"})
        with self.assertRaisesRegex(ValueError, "expected a built package/target::test"):
            cargo_test_manifest(packages, artifacts, ["dependency/lib::test_name"])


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


    def test_two_suites_cannot_each_be_replaced_by_a_test_in_the_other(self):
        inventory = Coverage({("owner.rs", 1, 1, 1, 9)}, {("owner.rs", 1)})
        runs = [Run(name, test, seconds, inventory)
                for name in ("left", "right")
                for test, seconds in (("case", 1), (None, 3))]
        candidate, = report(inventory, runs)["candidates"]
        self.assertIsNone(candidate["test"])
        self.assertNotEqual(candidate["binary"], candidate["covered_by"]["binary"])

    def test_suite_used_as_a_replacement_keeps_its_constituent_cases(self):
        inventory = Coverage({("owner.rs", 1, 1, 1, 9)}, {("owner.rs", 1)})
        runs = [Run("left", None, 1, inventory), Run("right", "first", 2, inventory),
                Run("left", "second", 3, inventory)]
        candidate, = report(inventory, runs)["candidates"]
        self.assertEqual(candidate["test"], "first")
        self.assertEqual(candidate["covered_by"]["binary"], "left")

    def test_suite_and_its_own_test_cannot_replace_each_other(self):
        inventory = Coverage({("owner.rs", 1, 1, 1, 9)}, {("owner.rs", 1)})
        runs = [Run("owner/integration", None, 1, inventory),
                Run("owner/integration", "expensive", 2, inventory)]
        self.assertEqual(report(inventory, runs)["candidates"], [])
        runs[0] = Run("owner/integration", None, 3, inventory)
        self.assertEqual(report(inventory, runs)["candidates"], [])


if __name__ == "__main__":
    unittest.main()

import hashlib
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest

from test_suites import commit, write_suite


class TrainingEvidenceTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = pathlib.Path(temporary.name)
        self.fixtures = root / "suites"
        suite = write_suite(self.fixtures, "one", "one", [
            ("learn", "train", [1]), ("check", "validation", [1]), ("secret", "held_out", [1])])
        config = suite / "pack_config.json"
        pack = json.loads(config.read_text())
        pack["eval_definitions"][0]["comparability_version"] = 2
        config.write_text(json.dumps(pack))
        self.revision = commit(self.fixtures)
        self.first, self.second = root / "first.jsonl", root / "second.jsonl"

    def row(self, **overrides):
        return json.dumps({"run_id": "run", "definition_id": "one-def", "comparability_version": 2,
                           "case_id": "learn", "split": "train", "cell_id": "baseline",
                           "trial_id": "a", "trial_index": 0, "attempt": 1, "stages": [], **overrides}) + "\n"

    def check(self, *paths):
        script = pathlib.Path(__file__).with_name("training_evidence.py")
        return subprocess.run([sys.executable, script, "--suites-dir", self.fixtures, *paths],
                              capture_output=True, text=True)

    def refused(self, message, *paths):
        result = self.check(*paths)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn(message, result.stderr)

    def test_manifest_binds_each_trial_to_the_exact_export_bytes_and_registry_revision(self):
        self.first.write_bytes(self.row().encode().replace(b"\n", b"\r\n"))
        self.second.write_text(self.row(trial_id="b", run_id="another"))
        result = self.check(self.first, self.second)
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = json.loads(result.stdout)
        self.assertEqual(manifest["suites_revision"], self.revision)
        self.assertEqual(manifest["split"], "train")
        self.assertEqual(manifest["trial_count"], 2)
        for entry, path, trial in zip(manifest["exports"], [self.first, self.second], ["a", "b"]):
            self.assertEqual(entry["sha256"], hashlib.sha256(path.read_bytes()).hexdigest())
            self.assertEqual(entry["trials"][0]["trial_id"], trial)
            self.assertEqual(entry["trials"][0]["case_id"], "learn")

    def test_mixed_exports_and_relabelled_cases_are_refused_without_a_partial_manifest(self):
        self.first.write_text(self.row())
        for case, split in [("check", "validation"), ("secret", "held_out")]:
            for row in [self.row(case_id=case), self.row(split=split)]:
                with self.subTest(case=case, row=row):
                    self.second.write_text(self.row(trial_id="b", trial_index=1) + row)
                    self.refused("second.jsonl line 2", self.first, self.second)

    def test_unregistered_stale_or_ambiguous_rows_are_refused(self):
        for row in [self.row(definition_id="other"), self.row(case_id="unknown"),
                    self.row(comparability_version=1), self.row(trial_id=""),
                    self.row().replace('"split":', '"split": "held_out", "split":'),
                    "{}\n", "{", ""]:
            with self.subTest(row=row):
                self.first.write_text(row)
                self.refused("first.jsonl", self.first)

    def test_two_exports_of_the_same_slot_cannot_count_both_attempts(self):
        self.first.write_text(self.row())
        self.second.write_text(self.row(trial_id="retry", attempt=2))
        self.refused("duplicate slot", self.first, self.second)
        for change in ({"trial_index": 1}, {"cell_id": "variant"}, {"run_id": "other"}):
            with self.subTest(change=change):
                self.second.write_text(self.row(trial_id="next", **change))
                result = self.check(self.first, self.second)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout)["trial_count"], 2)

    def test_invalid_slot_indices_are_refused(self):
        for index in (True, -1, "0", 2**32):
            with self.subTest(index=index):
                self.first.write_text(self.row(trial_index=index))
                self.refused("trial_index", self.first)

    def test_duplicate_trial_across_files_is_refused(self):
        self.first.write_text(self.row())
        self.second.write_text(self.row())
        self.refused("duplicate trial", self.first, self.second)

    def test_git_ignored_cases_cannot_define_the_training_split(self):
        (self.fixtures / ".gitignore").write_text("extra/\n")
        commit(self.fixtures)
        extra = write_suite(self.fixtures, "extra", "extra", [("other", "train", [1])])
        config = extra / "pack_config.json"
        pack = json.loads(config.read_text())
        pack["eval_definitions"][0]["comparability_version"] = 2
        config.write_text(json.dumps(pack))
        self.first.write_text(self.row(definition_id="extra-def", case_id="other"))
        self.refused("not committed", self.first)

    def test_symlinked_case_cannot_change_split_outside_the_suites_revision(self):
        case = self.fixtures / "one/cases/check.json"
        other = self.fixtures.parent / "other.json"
        case.rename(other)
        case.symlink_to(other)
        commit(self.fixtures)
        other.write_text(other.read_text().replace("validation", "train"))
        self.first.write_text(self.row(case_id="check"))
        self.refused("not committed", self.first)

    def test_dirty_suites_checkout_is_refused(self):
        self.first.write_text(self.row())
        (self.fixtures / "untracked").touch()
        self.refused("clean suites checkout", self.first)


if __name__ == "__main__":
    unittest.main()

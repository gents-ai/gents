import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


SOURCE = Path(__file__).resolve().parents[2]


class LatencyPublisherTests(unittest.TestCase):
    def run_command(self, *args, cwd=None, env=None):
        return subprocess.run(args, cwd=cwd or self.source, env=env, check=True,
                              text=True, capture_output=True)

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        self.source = root / "source"
        self.source.mkdir()
        self.remote = root / "remote.git"
        self.samples = root / "samples"
        self.samples.mkdir()
        self.summary = root / "summary"
        self.run_command("git", "init", "-q")
        self.run_command("git", "init", "-q", "--bare", str(self.remote))
        self.run_command("git", "remote", "add", "latency", str(self.remote))
        for file in (".github/scripts/publish-ci-latency.sh", "scripts/ci/ci-latency-batch.py",
                     "scripts/ci/ci-latency-report.py"):
            destination = self.source / file
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(SOURCE / file, destination)

    def artifact(self, directory, run_id, unit, seconds):
        path = self.samples / directory
        path.mkdir()
        (path / "record.json").write_text(json.dumps({"run_id": run_id, "unit": unit}))
        (path / "latency.json").write_text(json.dumps(
            {"steps": [{"step": "build", "seconds": seconds}], "total_seconds": seconds}))

    def publish(self):
        env = dict(os.environ, CI_LATENCY_REMOTE="latency", GITHUB_TOKEN="",
                   GITHUB_STEP_SUMMARY=str(self.summary))
        return self.run_command(".github/scripts/publish-ci-latency.sh", str(self.samples), env=env)

    def from_data_branch(self, *args):
        return self.run_command("git", "--git-dir", str(self.remote), *args).stdout

    def test_publish_batches_deduplicates_and_retries_a_rejected_push(self):
        self.artifact("portable", "123", "test:foundation", 90)
        self.artifact("same-sample", "123", "test:foundation", 90)
        self.artifact("desktop", "123", "test:desktop", "200")
        self.artifact("invalid", "124", "test:desktop", "NaN")
        result = self.publish()
        self.assertIn("Appended 2", result.stdout)
        self.assertIn("skipping invalid", result.stderr)
        self.assertEqual(self.from_data_branch("rev-list", "--count", "ci-latency-data").strip(), "1")
        self.assertEqual(self.publish().stdout.strip(), "Appended 0 new latency samples")
        self.assertEqual(self.from_data_branch("rev-list", "--count", "ci-latency-data").strip(), "1")

        hook = self.remote / "hooks/pre-receive"
        hook.write_text("#!/bin/sh\nif test ! -f rejected-once; then touch rejected-once; exit 1; fi\n")
        hook.chmod(0o755)
        self.artifact("next-run", "125", "test:foundation", 110)
        retry = self.publish()
        self.assertIn("hook declined", retry.stderr)
        self.assertEqual(self.from_data_branch("rev-list", "--count", "ci-latency-data").strip(), "2")
        rows = [json.loads(line) for line in self.from_data_branch(
            "show", "ci-latency-data:latency.jsonl").splitlines()]
        self.assertEqual({(row["run_id"], row["job"]) for row in rows},
                         {("123", "test:foundation"), ("123", "test:desktop"), ("125", "test:foundation")})
        report = self.from_data_branch("show", "ci-latency-data:trend.md")
        self.assertIn("3 samples", report)
        self.assertTrue(self.summary.read_text().endswith(report))

    def test_empty_archive_can_publish_a_summary(self):
        self.publish()
        self.assertEqual(self.from_data_branch("show", "ci-latency-data:latency.jsonl"), "")
        self.assertIn("No latency samples", self.summary.read_text())


if __name__ == "__main__":
    unittest.main()

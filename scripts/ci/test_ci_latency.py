from datetime import datetime, timedelta, timezone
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
        path.mkdir(parents=True)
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

    def test_gate_duration_includes_queue_time_and_ignores_missing_or_invalid_observations(self):
        start = datetime.now(timezone.utc).replace(microsecond=0) - timedelta(days=1)
        (self.samples / "run-dates.tsv").write_text("".join(
            f"{run}\t{start.isoformat()}\n" for run in range(1, 6)))
        for run, seconds in ((1, 2700), (2, 2701), (3, -1), (6, 120)):
            end = start + timedelta(seconds=seconds)
            (self.samples / f"{run}.gate").write_text(
                f"gate\t{start.isoformat()}\t{start.isoformat()}\t{end.isoformat()}\n")
        self.artifact("2/portable", "2", "PR workflow start-to-gate", 15)
        (self.samples / "4.gate").write_text("")
        self.assertIn("Appended 2", self.publish().stdout)
        self.assertIn("including queue time): 1/2", self.summary.read_text())
        self.assertIn("Appended 0", self.publish().stdout)

    def test_parallel_job_start_delays_exclude_upstream_work_and_execution(self):
        start = datetime.now(timezone.utc).replace(microsecond=0) - timedelta(days=1)

        def at(seconds):
            return (start + timedelta(seconds=seconds)).isoformat()

        (self.samples / "run-dates.tsv").write_text(f"1\t{at(0)}\n")
        (self.samples / "1.gate").write_text(
            f"contract\t{at(12)}\t{at(90)}\t{at(100)}\n"
            f"lint\t{at(12)}\t{at(60)}\t{at(99)}\n"
            f"gate\t{at(100)}\t{at(101)}\t{at(102)}\n")
        self.publish()
        report = self.summary.read_text()
        self.assertIn("| `contract` | 1 | 78s | 78s |", report)
        self.assertIn("| `lint` | 1 | 48s | 48s |", report)
        self.assertIn("| `PR workflow start-to-gate` | 1 | 102s |", report)

    def test_late_runs_show_last_finishes_including_ties(self):
        start = datetime.now(timezone.utc).replace(microsecond=0) - timedelta(days=1)

        def at(seconds):
            return (start + timedelta(seconds=seconds)).isoformat()

        (self.samples / "run-dates.tsv").write_text(f"1\t{at(0)}\n")
        (self.samples / "1.gate").write_text(
            f"lint\t{at(10)}\t{at(2500)}\t{at(2600)}\n"
            f"build\t{at(1000)}\t{at(2000)}\t{at(2700)}\n"
            f"gate\t{at(2701)}\t{at(2702)}\t{at(2710)}\n"
            f"test\t{at(200)}\t{at(2500)}\t{at(2700)}\n")
        self.publish()
        report = self.summary.read_text()
        self.assertIn("| 1 | `build` | 1000s | 1000s | 700s | 10s | 2710s |", report)
        self.assertIn("| 1 | `test` | 200s | 2300s | 200s | 10s | 2710s |", report)
        self.assertNotIn("| 1 | `lint`", report)

    def test_inconsistent_and_overflowing_timings_do_not_displace_valid_samples(self):
        self.artifact("a", "1", "test:desktop", 10**400)
        self.artifact("b", "1", "test:desktop", 12)
        self.artifact("c", "1", "test:desktop", 15)
        path = self.samples / "b/latency.json"
        path.write_text(json.dumps({**json.loads(path.read_text()), "total_seconds": 0}))
        self.publish()
        row = json.loads(self.from_data_branch("show", "ci-latency-data:latency.jsonl"))
        self.assertEqual(row["total_seconds"], 15)

    def test_empty_archive_can_publish_a_summary(self):
        self.publish()
        self.assertEqual(self.from_data_branch("show", "ci-latency-data:latency.jsonl"), "")
        self.assertIn("No latency samples", self.summary.read_text())

    def test_trend_uses_run_dates_instead_of_download_order(self):
        oldest = (datetime.now(timezone.utc) - timedelta(days=2)).isoformat()
        newest = (datetime.now(timezone.utc) - timedelta(days=1)).isoformat()
        (self.samples / "run-dates.tsv").write_text(f"123\t{newest}\n124\t{oldest}\n")
        self.artifact("123/another-run", "124", "test:foundation", 1)
        self.artifact("123/first-download", "123", "test:foundation", 90)
        self.artifact("124/last-download", "124", "test:foundation", 200)
        self.artifact("125/unlisted-run", "125", "test:foundation", 300)
        result = self.publish()
        self.assertIn("Appended 2", result.stdout)
        self.assertIn("skipping 123/another-run", result.stderr)
        self.assertIn("skipping 125/unlisted-run", result.stderr)
        rows = [json.loads(line) for line in self.from_data_branch(
            "show", "ci-latency-data:latency.jsonl").splitlines()]
        self.assertEqual({row["run_id"]: row["timestamp"] for row in rows},
                         {"123": newest, "124": oldest})
        self.assertIn("| `test:foundation` | 2 | 90s |", self.summary.read_text())


if __name__ == "__main__":
    unittest.main()

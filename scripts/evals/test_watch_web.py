import importlib.util
import json
import os
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("watch_web", Path(__file__).with_name("watch-web.py"))
viewer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(viewer)


class SnapshotTests(unittest.TestCase):
    def test_live_holder_overrides_provisional_abandoned_and_preserves_missing_usage(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            run = root / "station/eval/runs/run"
            run.mkdir(parents=True)
            report = {"report": {"run": {"run_id": "run", "created_at": "2026-01-01"},
                "cells": [{"cell_id": "engineer", "label": "Engineer",
                    "subject": {"agent_slot": "engineer", "pack_digest": "sha256:pack",
                                "unrecognized": "fixture-only"}, "slots": [
                    {"case_id": "crew", "trial_index": 0, "class": "abandoned",
                     "latest": {"trial_id": "running", "attempt": 0}},
                    {"case_id": "crew", "trial_index": 1, "class": "pass",
                     "latest": {"trial_id": "done", "attempt": 0}}]}]},
                "trials": {"done": {"live": {"input_tokens": 42, "tool_calls": 5}}}}
            (run / "report.json").write_text(json.dumps(report))
            progress = {"slots": {"active": {"cell_id": "engineer", "case_id": "crew", "trial_index": 0,
                "pid": os.getpid(), "attempt": 0, "written_at": "2000-01-01T00:00:00Z",
                "stage_id": "setup", "live": {"input_tokens": None, "tool_calls": 3}}}}
            progress["slots"]["retained"] = dict(progress["slots"]["active"], trial_index=1)

            def publish():
                staged = run / "staged"
                staged.write_text(json.dumps(progress))
                os.utime(staged, (1700000000, 1700000000))
                staged.replace(run / "progress.json")

            publish()
            snapshots = viewer.Snapshots(root)
            index = snapshots.runs()[0]
            self.assertEqual(index["counts"], {"running": 1, "pass": 1})
            self.assertNotIn("subjects", index)
            detail = snapshots.runs(index["key"])[0]
            self.assertEqual(detail["slots"][0]["state"], "running")
            self.assertEqual(detail["subjects"], [{"cell_id": "engineer", "label": "Engineer",
                                                 "subject": {"agent_slot": "engineer",
                                                             "pack_digest": "sha256:pack"}}])
            self.assertIsNone(detail["slots"][0]["live"]["input_tokens"])
            self.assertEqual(detail["slots"][1]["state"], "pass")
            self.assertFalse(detail["slots"][1]["worker_unobserved"])
            self.assertEqual(detail["slots"][1]["live"]["input_tokens"], 42)
            (run / "progress.json").write_text("{")
            self.assertEqual(snapshots.runs()[0]["counts"], index["counts"])
            progress["slots"]["active"]["pid"] = -1
            publish()
            self.assertEqual(snapshots.runs()[0]["counts"], {"abandoned": 1, "pass": 1})
            incomplete = snapshots.runs(index["key"])[0]["slots"][0]
            self.assertTrue(incomplete["worker_unobserved"])
            self.assertEqual(incomplete["live"]["tool_calls"], 3)
            self.assertEqual(incomplete["stage"], "setup")
            progress["slots"]["retained"]["attempt"] = 1
            publish()
            retry = snapshots.runs(index["key"])[0]["slots"][1]
            self.assertEqual(retry["state"], "running")
            self.assertEqual(retry["class"], "pass")
            self.assertEqual(snapshots.runs("not-a-run"), [])

    def test_discovery_does_not_follow_homes_outside_the_selected_root(self):
        with tempfile.TemporaryDirectory() as root, tempfile.TemporaryDirectory() as outside:
            run = Path(outside) / "eval/runs/private"
            run.mkdir(parents=True)
            (run / "report.json").write_text(json.dumps({"report": {"run": {"run_id": "private"}}}))
            (Path(root) / "linked-home").symlink_to(outside, target_is_directory=True)
            self.assertEqual(viewer.Snapshots(Path(root)).runs(), [])


if __name__ == "__main__":
    unittest.main()

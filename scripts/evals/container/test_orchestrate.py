from concurrent.futures import ThreadPoolExecutor
from threading import Barrier
import io
import json
import os
import pathlib
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import orchestrate  # noqa: E402

TARGET = {"inference_backends": [{"endpoint": "http://127.0.0.1:18781/v1"}],
          "inference_profiles": [{"model_name": "inkling-2-mini"}]}
IMAGE_ID = "sha256:" + "1" * 64


def write(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(value if isinstance(value, str) else json.dumps(value))


class HostileFiles(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = pathlib.Path(directory.name)
        self.secret = self.root / "secret"
        self.secret.write_text("host file")

    def test_reads_follow_no_link_and_take_only_small_regular_files(self):
        export = self.root / "export"
        write(export / "result.json", {"exit_code": 0})
        (export / "linked.json").symlink_to(self.secret)
        (export / "big.json").write_bytes(b" " * 100)
        (export / "dir.json").mkdir()
        os.mkfifo(export / "fifo.json")
        (export / "home").symlink_to(self.root)
        self.assertEqual(orchestrate.untrusted_json(export, ["result.json"], 64), {"exit_code": 0})
        for parts in (["linked.json"], ["big.json"], ["dir.json"], ["fifo.json"], ["home", "secret"],
                      ["..", "secret"], ["/etc/passwd"], ["missing.json"], []):
            with self.assertRaises(orchestrate.Untrusted, msg=parts):
                orchestrate.read_untrusted(export, parts, 64)

    def test_a_result_must_be_well_formed_and_name_a_plain_run(self):
        good = {"exit_code": 0, "run_ids": ["ladder-l1-abc"]}
        self.assertEqual(orchestrate.validated_result(good), {"exit_code": 0, "run_id": "ladder-l1-abc"})
        for bad in ([], {"exit_code": "0", "run_ids": []}, {"exit_code": True, "run_ids": []},
                    {"exit_code": 300, "run_ids": []}, {"exit_code": 0, "run_ids": "x"},
                    {"exit_code": 0, "run_ids": ["../../etc"]}, {"exit_code": 0, "run_ids": ["/abs"]},
                    {"exit_code": 0, "run_ids": ["a,dst=/"]}, {"exit_code": 0, "run_ids": ["a", "b"]}):
            with self.assertRaises(orchestrate.Untrusted, msg=bad):
                orchestrate.validated_result(bad)

    def tar(self, members):
        stream = io.BytesIO()
        with tarfile.open(fileobj=stream, mode="w") as archive:
            for info, data in members:
                archive.addfile(info, io.BytesIO(data) if data is not None else None)
        stream.seek(0)
        return stream

    def entry(self, name, kind=tarfile.REGTYPE, data=b"", link=""):
        info = tarfile.TarInfo(name)
        info.type, info.linkname = kind, link
        info.size = len(data) if kind == tarfile.REGTYPE else 0
        return info, data if kind == tarfile.REGTYPE else None

    def test_an_export_keeps_only_regular_files_and_directories_inside_it(self):
        stream = self.tar([
            self.entry("./home", tarfile.DIRTYPE),
            self.entry("./home/report.json", data=b"{}"),
            self.entry("./result.json", tarfile.SYMTYPE, link=str(self.secret)),
            self.entry("./home/inner", tarfile.SYMTYPE, link="report.json"),
            self.entry("./hard", tarfile.LNKTYPE, link="./home/report.json"),
            self.entry("/abs.json", data=b"x"),
            self.entry("../escape.json", data=b"x"),
            self.entry("./dev", tarfile.CHRTYPE),
            self.entry("./fifo", tarfile.FIFOTYPE),
        ])
        destination = self.root / "attempt" / "eval"
        skipped = orchestrate.extract_export(stream, destination, 1 << 20)
        found = sorted(str(path.relative_to(destination)) for path in destination.rglob("*"))
        self.assertEqual(found, ["home", "home/report.json"])
        self.assertEqual(len(skipped), 7, skipped)
        self.assertFalse((self.root / "escape.json").exists())
        self.assertEqual(self.secret.read_text(), "host file")

    def test_an_export_is_bounded_in_bytes_and_entries(self):
        big = self.tar([self.entry("./big", data=b"x" * 200_000)])
        with self.assertRaises(orchestrate.Untrusted):
            orchestrate.extract_export(big, self.root / "a" / "eval", 64 * 1024)
        many = self.tar([self.entry(f"./f{index}") for index in range(20)])
        with self.assertRaises(orchestrate.Untrusted):
            orchestrate.extract_export(many, self.root / "b" / "eval", 1 << 20, limit_files=10)


class HostileRun(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(directory.cleanup)
        self.run_dir = pathlib.Path(directory.name) / "run"
        write(self.run_dir / "targets" / "replica-a.json", TARGET)
        source = self.run_dir / "source"
        write(source / "scripts/evals/matrix.json", {"default": ["s1"]})
        fixtures = source / orchestrate.FIXTURES
        for suite in ("s1", "s2"):
            write(fixtures / f"ladder/{suite}/suite.json", {"id": suite, "title": suite, "coverage": []})
            write(fixtures / f"ladder/{suite}/pack_config.json",
                  {"eval_definitions": [{"definition_id": f"{suite}-definition", "cases": ["./cases/a.json"]}]})
            write(fixtures / f"ladder/{suite}/cases/a.json", {"case_id": f"{suite}-case", "split": "train"})
        self.config = {"name": "hostile", "image": "gents-eval:abc", "image_id": IMAGE_ID,
                       "suites": ["s1"], "cases": [], "splits": ["train"],
                       "trials": 1, "per_replica": 1, "per_trial": 1, "cpuset_pool": "off", "seed_base": 1000,
                       "command_execution": "unrestricted", "replicas": ["replica-a"],
                       "limits": {"cpus": "4", "memory": "8g", "pids": 4096, "disk": "1m", "trial_secs": 60}}
        write(self.run_dir / "run.json", self.config)

    def test_a_case_id_that_is_not_a_plain_name_is_refused_before_any_mount(self):
        for case_id in ("a,dst=/etc", "../a", "a b", "a\nb", ""):
            write(self.run_dir / "source" / orchestrate.FIXTURES / "ladder/s1/cases/a.json",
                  {"case_id": case_id, "split": "train"})
            with self.assertRaises(ValueError, msg=case_id):
                orchestrate.Run(self.run_dir).plan()
        self.assertFalse((self.run_dir / "slots").exists())

    def test_names_that_reach_docker_must_be_plain(self):
        for key, value in (("name", "a,b"), ("image", "gents eval"), ("suites", ["s1,dst=/"]),
                           ("image_id", "gents-eval:abc"), ("image_id", IMAGE_ID + "a"),
                           ("limits", {"disk": "1g,uid=0", "trial_secs": 60}), ("command_execution", "yes"),
                           ("cpuset_pool", "4-7 --privileged"), ("cpuset_pool", "7-4"), ("per_trial", 0),
                           ("per_trial", "2"), ("order", "random"), ("export_jsonl", "yes")):
            write(self.run_dir / "run.json", {**self.config, key: value})
            with self.assertRaises(ValueError, msg=key):
                orchestrate.Run(self.run_dir)
        with self.assertRaises(ValueError):
            orchestrate.mount_path("/data/runs/a,dst=/etc")

    def test_a_missing_image_pin_is_refused(self):
        config = self.config.copy()
        config.pop("image_id")
        write(self.run_dir / "run.json", config)
        with self.assertRaisesRegex(ValueError, "has no pinned image ID"):
            orchestrate.Run(self.run_dir)

    def test_an_attempt_uses_the_recorded_local_image_even_if_the_tag_changes(self):
        write(self.run_dir / "run.json", {**self.config, "image": "gents-eval:retagged"})
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        absent = subprocess.CalledProcessError(125, "docker run")
        with patch.object(run, "docker", return_value=""), patch.object(orchestrate.subprocess, "run") as docker:
            docker.side_effect = [absent, None]
            with self.assertRaises(subprocess.CalledProcessError):
                run.run_slot(slots[0], run.replicas[0], Mock(), suites["s1"], None)
        start = docker.call_args_list[0].args[0]
        self.assertEqual(start[:2], ["docker", "run"])
        self.assertEqual(start[-3:-1], [IMAGE_ID, "sleep"])
        self.assertIn("--pull=never", start)

    def test_an_attempt_and_its_summary_use_the_recorded_agent_memory_setting(self):
        write(self.run_dir / "run.json", {**self.config, "agent_memory": "off"})
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        with patch.object(run, "docker", return_value=""), patch.object(orchestrate.subprocess, "run") as docker:
            docker.side_effect = [subprocess.CalledProcessError(125, "docker run"), None]
            with self.assertRaises(subprocess.CalledProcessError):
                run.run_slot(slots[0], run.replicas[0], Mock(), suites["s1"], None)
        self.assertIn("GENTS_EVAL_AGENT_MEMORY=off", docker.call_args_list[0].args[0])
        self.assertEqual(orchestrate.summarize(run, slots)["agent_memory"], "off")

    def test_each_running_attempt_has_its_own_cpu_slice_from_the_pool(self):
        write(self.run_dir / "run.json", {**self.config, "cpuset_pool": "4-13"})
        run = orchestrate.Run(self.run_dir)
        self.assertEqual(run.cpuset_slices(), ["4,5,6,7", "8,9,10,11"])
        run.config["cpuset_pool"] = "auto"
        run.docker = lambda *args: "10\n"
        self.assertEqual(run.cpuset_slices(), ["4,5,6,7"])
        run.docker = lambda *args: "6\n"
        with self.assertRaises(ValueError):
            run.cpuset_slices()
        run.config["cpuset_pool"] = "off"
        self.assertIsNone(run.cpuset_slices())

    def test_a_suite_sees_only_its_own_fixtures(self):
        slots, suites = orchestrate.Run(self.run_dir).plan()
        self.assertEqual(slots, ["s1.s1-case.t0"])
        view = suites["s1"]["view"]
        self.assertTrue((view / "ladder/s1/cases/a.json").is_file())
        self.assertFalse((view / "ladder/s2").exists())

    def test_suite_view_filters_cases_strictly_to_requested_splits(self):
        src = self.run_dir / "source" / orchestrate.FIXTURES / "ladder/s1"
        write(src / "README.md", "# s1\n")
        write(src / "fixtures/seed.txt", "fixture-data\n")
        write(src / "cases/train_case.json", {"case_id": "train-case", "split": "train"})
        write(src / "cases/val_case.json", {"case_id": "val-case", "split": "validation"})
        write(src / "cases/held_case.json", {"case_id": "held-case", "split": "held_out"})
        write(src / "cases/unreferenced_held.json", {"case_id": "orphan-held", "split": "held_out"})
        (src / "cases/a.json").unlink()
        write(src / "pack_config.json", {
            "eval_definitions": [{
                "definition_id": "s1-definition",
                "cases": [
                    "./cases/train_case.json",
                    "./cases/val_case.json",
                    "./cases/held_case.json",
                ],
            }]
        })
        write(src / "manifest.json", {
            "manifest_version": 1,
            "name": "s1",
            "version": "1.0.0",
            "description": "s1",
            "authors": ["test"],
            "tags": ["eval"],
            "kind": "documents",
            "assets": [
                "README.md",
                "pack_config.json",
                "cases/train_case.json",
                "cases/val_case.json",
                "cases/held_case.json",
            ],
            "config": "pack_config.json",
        })

        for splits, expected_cases, expected_files in (
            (["train"], ["./cases/train_case.json"], ["train_case.json"]),
            (["validation"], ["./cases/val_case.json"], ["val_case.json"]),
            (["train", "validation"], ["./cases/train_case.json", "./cases/val_case.json"],
             ["train_case.json", "val_case.json"]),
            (["held_out"], ["./cases/held_case.json"], ["held_case.json"]),
        ):
            with self.subTest(splits=splits):
                if (self.run_dir / "slots").exists():
                    orchestrate.shutil.rmtree(self.run_dir / "slots")
                write(self.run_dir / "run.json", {**self.config, "splits": splits})
                _, suites = orchestrate.Run(self.run_dir).plan()
                suite_dir = suites["s1"]["view"] / "ladder/s1"
                present_case_files = sorted(p.name for p in (suite_dir / "cases").glob("*.json"))
                self.assertEqual(present_case_files, expected_files)
                for path in (suite_dir / "cases").rglob("*.json"):
                    self.assertIn(json.loads(path.read_text())["split"], splits)
                if "held_out" not in splits:
                    self.assertFalse((suite_dir / "cases/held_case.json").exists())
                self.assertFalse((suite_dir / "cases/unreferenced_held.json").exists())
                pack_config = json.loads((suite_dir / "pack_config.json").read_text())
                self.assertEqual(pack_config["eval_definitions"][0]["cases"], expected_cases)
                manifest = json.loads((suite_dir / "manifest.json").read_text())
                expected_assets = ["README.md", "pack_config.json"] + [f"cases/{name}" for name in expected_files]
                self.assertEqual(manifest["assets"], expected_assets)
                self.assertTrue((suite_dir / "suite.json").is_file())
                self.assertTrue((suite_dir / "README.md").is_file())
                self.assertEqual((suite_dir / "fixtures/seed.txt").read_text(), "fixture-data\n")

        # overrides/definition is also filtered to the requested splits before mounting.
        override_def = self.run_dir / "overrides" / "definition"
        write(override_def / "pack_config.json", {
            "eval_definitions": [{
                "definition_id": "s1-definition",
                "cases": ["./cases/train_case.json", "./cases/held_case.json"],
            }]
        })
        write(override_def / "cases/train_case.json", {"case_id": "train-case", "split": "train"})
        write(override_def / "cases/held_case.json", {"case_id": "held-case", "split": "held_out"})
        write(self.run_dir / "run.json", {**self.config, "splits": ["train"]})
        run = orchestrate.Run(self.run_dir)
        start = Barrier(8)

        def mount_override():
            start.wait()
            return run.overrides()

        with patch.object(run, "stage_filtered_definition", wraps=run.stage_filtered_definition) as stage:
            with ThreadPoolExecutor(max_workers=8) as pool:
                workers = [pool.submit(mount_override) for _ in range(8)]
                mounts = workers[0].result()
                self.assertTrue(all(worker.result() == mounts for worker in workers))
            stage.assert_called_once()
        self.assertEqual(len(mounts), 2)
        self.assertIn("overrides-view", mounts[1])
        override_view = self.run_dir / "overrides-view" / "definition"
        self.assertTrue((override_view / "cases/train_case.json").is_file())
        self.assertFalse((override_view / "cases/held_case.json").exists())

        for bad_splits in ([], ["unknown"], "train"):
            with self.subTest(bad_splits=bad_splits):
                write(self.run_dir / "run.json", {**self.config, "splits": bad_splits})
                with self.assertRaises(ValueError):
                    orchestrate.Run(self.run_dir)

    def test_case_selection_keeps_only_named_cases_in_selected_splits(self):
        root = self.run_dir / "source" / orchestrate.FIXTURES / "ladder/s1"
        write(root / "cases/b.json", {"case_id": "other", "split": "train"})
        write(root / "pack_config.json",
              {"eval_definitions": [{"definition_id": "s1-definition", "cases": ["./cases/a.json", "./cases/b.json"]}]})
        write(self.run_dir / "run.json", {**self.config, "cases": ["other"], "trials": 2})
        slots, _ = orchestrate.Run(self.run_dir).plan()
        self.assertEqual(slots, ["s1.other.t0", "s1.other.t1"])

    def test_missing_or_excluded_cases_cannot_start_a_partial_run(self):
        for config in ({"cases": ["s1-case", "absent"]}, {"cases": ["s1-case"], "splits": ["held_out"]}):
            with self.subTest(config=config):
                write(self.run_dir / "run.json", {**self.config, **config})
                with self.assertRaisesRegex(SystemExit, "cases absent"):
                    orchestrate.Run(self.run_dir).plan()
                self.assertFalse((self.run_dir / "slots").exists())

    def done_with(self, slot_id, export):
        write(self.run_dir / "slots" / slot_id / "state.json",
              {"state": "done", "attempt": 1, "run_id": "run-1", "export": str(export)})

    def test_a_hostile_export_never_breaks_the_summary(self):
        run = orchestrate.Run(self.run_dir)
        slots, _ = run.plan()
        export = self.run_dir / "slots" / slots[0] / "attempts" / "1" / "eval"
        report = export / "home/eval/runs/run-1/report.json"
        self.done_with(slots[0], export)
        for hostile in ("not json", json.dumps({"report": {"cells": []}}), json.dumps([1, 2])):
            write(report, hostile)
            summary = orchestrate.summarize(run, slots)
            self.assertEqual(summary["slots"][0]["state"], "unreadable", hostile)
        report.unlink()
        report.symlink_to(self.run_dir / "run.json")
        self.assertEqual(orchestrate.summarize(run, slots)["slots"][0]["state"], "unreadable")
        report.unlink()
        write(report, {"report": {"cells": [{"counts": {"pass": 1}, "usage": {"input_tokens": 5, "output_tokens": 2},
                                             "slots": [{"case_id": "s1-case", "class": "pass", "score_bp": 10000,
                                                        "verdicts": [{"check": "x" * 500}]}]}]}})
        summary = orchestrate.summarize(run, slots)
        self.assertEqual(summary["image_id"], IMAGE_ID)
        entry = summary["slots"][0]
        self.assertEqual((entry["state"], entry["class"], entry["input_tokens"]), ("done", "pass", 5))
        self.assertLessEqual(len(entry["verdicts"][0]["check"]), 130)
        self.assertEqual(summary["results"], "unauthenticated")
        write(self.run_dir / "slots" / slots[0] / "state.json", "{broken")
        self.assertEqual(orchestrate.summarize(run, slots)["slots"][0]["state"], "unreadable")

    def test_settling_an_attempt_trusts_nothing_the_trial_wrote(self):
        run = orchestrate.Run(self.run_dir)
        slots, _ = run.plan()
        (run.dir / "logs" / slots[0]).mkdir(parents=True)
        export = run.dir / "slots" / slots[0] / "attempts" / "1" / "eval"
        export.mkdir(parents=True)
        (export / "result.json").symlink_to(run.dir / "run.json")
        run.settle(slots[0], 1, 0, "exited", export)
        self.assertEqual(run.state(slots[0])["state"], "exit 0")
        (export / "result.json").unlink()
        write(export / "result.json", {"exit_code": 0, "run_ids": ["../../../etc"]})
        run.settle(slots[0], 1, 0, "exited", export)
        self.assertNotEqual(run.state(slots[0])["state"], "done")
        write(export / "result.json", {"exit_code": 0, "run_ids": ["run-1"]})
        run.settle(slots[0], 1, 137, "timed out", export)
        self.assertEqual(run.state(slots[0])["state"], "timed out")
        run.settle(slots[0], 1, 0, "exited", export)
        self.assertEqual(run.state(slots[0])["state"], "done")
        run.settle(slots[0], 2, orchestrate.NOTHING_RAN, "exited", None)
        self.assertEqual(run.state(slots[0])["state"], "exit 3")

    def test_resume_checks_pinned_image_and_launch_fails_on_orchestrator_error(self):
        script = pathlib.Path(__file__).resolve().parents[1] / "run-container.sh"
        bin_dir = self.run_dir.parent / "bin"
        bin_dir.mkdir()
        docker = bin_dir / "docker"
        docker.write_text("#!/usr/bin/env bash\n[ \"${FAKE_DOCKER_MISSING:-0}\" = 1 ] && exit 1\nexit 0\n")
        docker.chmod(0o755)
        setsid = bin_dir / "setsid"
        setsid.write_text("#!/usr/bin/env bash\nexec \"$@\"\n")
        setsid.chmod(0o755)
        launcher = self.run_dir / "launcher" / "orchestrate.py"
        write(launcher, "import sys; print('boom on launch'); sys.exit(2)\n")
        env = dict(
            os.environ,
            PATH=f"{bin_dir}:{os.environ['PATH']}",
            GENTS_EVAL_CONTAINER_HOST="local",
            GENTS_EVAL_CONTAINER_ROOT=str(self.run_dir.parent),
        )
        missing = subprocess.run(
            ["bash", str(script), "resume", "--name", self.run_dir.name],
            env={**env, "FAKE_DOCKER_MISSING": "1"},
            capture_output=True,
            text=True,
        )
        self.assertEqual(missing.returncode, 2, missing.stderr)
        self.assertIn("is missing on local", missing.stderr)
        self.assertFalse((self.run_dir / "orchestrator.log").exists())

        failed = subprocess.run(
            ["bash", str(script), "resume", "--name", self.run_dir.name],
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(failed.returncode, 0, failed.stderr)
        self.assertIn("boom on launch", failed.stderr)

    def test_lpt_orders_heavier_cases_first_with_deterministic_tie_breaking_and_lexical_opt_out(self):
        fixtures = self.run_dir / "source" / orchestrate.FIXTURES
        write(self.run_dir / "source/scripts/evals/matrix.json", {"default": ["s1", "s2"]})
        write(fixtures / "ladder/s1/pack_config.json",
              {"eval_definitions": [{"definition_id": "s1-definition",
                                     "cases": ["./cases/fast.json", "./cases/tie-a.json"]}]})
        write(fixtures / "ladder/s1/cases/fast.json", {
            "case_id": "a-fast", "split": "train",
            "stages": [{"stage_id": "s1", "prompt": "hi", "checks": [{}]}],
        })
        write(fixtures / "ladder/s1/cases/tie-a.json", {
            "case_id": "tie-a", "split": "train",
            "stages": [
                {"stage_id": "s1", "prompt": "p1", "settle": True, "checks": [{}, {}]},
                {"stage_id": "s2", "seed": {}, "settle": True, "checks": [{}]},
            ],
        })
        write(fixtures / "ladder/s2/pack_config.json",
              {"eval_definitions": [{"definition_id": "s2-definition",
                                     "cases": ["./cases/tie-b.json", "./cases/heavy.json"]}]})
        write(fixtures / "ladder/s2/cases/tie-b.json", {
            "case_id": "tie-b", "split": "train",
            "stages": [
                {"stage_id": "s1", "prompt": "p1", "settle": True, "checks": [{}, {}]},
                {"stage_id": "s2", "seed": {}, "settle": True, "checks": [{}]},
            ],
        })
        write(fixtures / "ladder/s2/cases/heavy.json", {
            "case_id": "z-heavy", "split": "train",
            "stages": [
                {"stage_id": "s1", "prompt": "build", "continuation": {"max": 2}, "settle": True, "checks": [{}, {}]},
                {"stage_id": "s2", "seed": {}, "deadline_secs": 900, "settle": True, "checks": [{}, {}]},
                {"stage_id": "s3", "prompt": "verify", "settle": True, "checks": [{}, {}]},
            ],
        })
        write(self.run_dir / "run.json", {**self.config, "suites": ["s1", "s2"], "trials": 2})
        lpt_slots, _ = orchestrate.Run(self.run_dir).plan()
        self.assertEqual(lpt_slots, [
            "s2.z-heavy.t0", "s2.z-heavy.t1",
            "s1.tie-a.t0", "s2.tie-b.t0",
            "s1.tie-a.t1", "s2.tie-b.t1",
            "s1.a-fast.t0", "s1.a-fast.t1",
        ])

        write(self.run_dir / "run.json", {**self.config, "suites": ["s1", "s2"], "trials": 2, "order": "lexical"})
        lexical_slots, _ = orchestrate.Run(self.run_dir).plan()
        self.assertEqual(lexical_slots, [
            "s1.a-fast.t0", "s1.a-fast.t1",
            "s1.tie-a.t0", "s1.tie-a.t1",
            "s2.tie-b.t0", "s2.tie-b.t1",
            "s2.z-heavy.t0", "s2.z-heavy.t1",
        ])

    def test_lpt_retries_keep_heavy_slot_ahead_of_light_tail_slots(self):
        fixtures = self.run_dir / "source" / orchestrate.FIXTURES
        write(fixtures / "ladder/s1/pack_config.json",
              {"eval_definitions": [{"definition_id": "s1-definition",
                                     "cases": ["./cases/fast.json", "./cases/heavy.json"]}]})
        write(fixtures / "ladder/s1/cases/fast.json", {
            "case_id": "fast", "split": "train",
            "stages": [{"stage_id": "s1", "prompt": "hi", "checks": [{}]}],
        })
        write(fixtures / "ladder/s1/cases/heavy.json", {
            "case_id": "heavy", "split": "train",
            "stages": [
                {"stage_id": "s1", "prompt": "p1", "continuation": {"max": 2}, "settle": True, "checks": [{}, {}]},
                {"stage_id": "s2", "seed": {}, "deadline_secs": 900, "settle": True, "checks": [{}, {}]},
            ],
        })
        write(self.run_dir / "run.json", {**self.config, "suites": ["s1"], "trials": 1})
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        self.assertEqual(slots, ["s1.heavy.t0", "s1.fast.t0"])
        run.admission = orchestrate.threading.BoundedSemaphore(1)
        work = orchestrate.queue.PriorityQueue()
        for index, slot_id in enumerate(slots):
            work.put((run.slot_priority(slot_id, 0, index), index, slot_id))
        order = []

        def fake_run_slot(slot_id, replica, relays, suite, cpus):
            order.append(slot_id)
            attempt = order.count(slot_id)
            state = "exit 1" if slot_id == "s1.heavy.t0" and attempt == 1 else "done"
            write(run.dir / "slots" / slot_id / "state.json", {"state": state, "attempt": attempt})

        with patch.object(run, "replica_ready", return_value=True), patch.object(run, "run_slot", side_effect=fake_run_slot):
            run.worker(run.replicas[0], work, Mock(), suites)
        self.assertEqual(order, ["s1.heavy.t0", "s1.heavy.t0", "s1.fast.t0"])

        # An unhealthy replica puts its popped slot back with its LPT tuple priority intact.
        work_requeue = orchestrate.queue.PriorityQueue()
        for index, slot_id in enumerate(slots):
            work_requeue.put((run.slot_priority(slot_id, 0, index), index, slot_id))
        with patch.object(run, "replica_ready", return_value=False):
            run.worker(run.replicas[0], work_requeue, Mock(), suites)
        drained = []
        while not work_requeue.empty():
            drained.append(work_requeue.get_nowait()[2])
        self.assertEqual(drained, ["s1.heavy.t0", "s1.fast.t0"])

    def test_inline_export_flag_passes_env_and_collects_valid_jsonl_without_breaking_verdict(self):
        write(self.run_dir / "run.json", {**self.config, "export_jsonl": True})
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        slot_id = slots[0]
        absent = subprocess.CalledProcessError(125, "docker run")
        with patch.object(run, "docker", return_value=""), patch.object(orchestrate.subprocess, "run") as docker:
            docker.side_effect = [absent, None]
            with self.assertRaises(subprocess.CalledProcessError):
                run.run_slot(slot_id, run.replicas[0], Mock(), suites["s1"], None)
        start = docker.call_args_list[0].args[0]
        self.assertIn("GENTS_EVAL_EXPORT_JSONL=1", start)
        self.assertIn(f"GENTS_EVAL_EXPORT_TIMEOUT_SECS={orchestrate.INLINE_EXPORT_TIMEOUT_SECS}", start)
        expected_sleep = str(self.config["limits"]["trial_secs"] + orchestrate.INLINE_EXPORT_MARGIN_SECS + orchestrate.EXPORT_MARGIN_SECS)
        self.assertEqual(start[-1], expected_sleep)

        (run.dir / "logs" / slot_id).mkdir(parents=True, exist_ok=True)
        export = run.dir / "slots" / slot_id / "attempts" / "1" / "eval"
        write(export / "result.json", {"exit_code": 0, "run_ids": ["run-1"]})
        # Raw U+2028/U+2029 inside JSON strings (as serde_json emits) must not split lines.
        payload = json.dumps({"run_id": "run-1", "case_id": "s1-case", "note": "a\u2028b\u2029c", "stages": []}, ensure_ascii=False) + "\n"
        write(export / "export.jsonl", payload)
        run.settle(slot_id, 1, 0, "exited", export)
        state = run.state(slot_id)
        self.assertEqual(state["state"], "done")
        self.assertEqual(state["export_jsonl"], f"exports/{slot_id}.jsonl")
        self.assertNotIn("export_jsonl_error", state)
        exported_path = run.dir / "exports" / f"{slot_id}.jsonl"
        self.assertEqual(exported_path.read_text(encoding="utf-8"), payload)
        self.assertFalse((run.dir / "exports" / f"{slot_id}.jsonl.tmp").exists())

        # A missing, symlinked, wrong-run-id, or malformed export.jsonl must never invalidate
        # done state, and must clear any stale exported file without manual cleanup.
        for label, setup in (
            ("missing", lambda path: path.unlink(missing_ok=True)),
            ("malformed", lambda path: path.write_text("not-json\n")),
            ("empty", lambda path: path.write_text("\n")),
            ("wrong-run-id", lambda path: path.write_text(json.dumps({"run_id": "other-run"}) + "\n")),
            ("symlink", lambda path: (path.unlink(missing_ok=True), path.symlink_to(self.run_dir / "run.json"))),
        ):
            with self.subTest(case=label):
                setup(export / "export.jsonl")
                run.settle(slot_id, 1, 0, "exited", export)
                state = run.state(slot_id)
                self.assertEqual(state["state"], "done")
                self.assertNotIn("export_jsonl", state)
                self.assertIn("export_jsonl_error", state)
                self.assertFalse(exported_path.exists())

    def test_inline_export_is_disabled_by_default(self):
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        slot_id = slots[0]
        absent = subprocess.CalledProcessError(125, "docker run")
        with patch.object(run, "docker", return_value=""), patch.object(orchestrate.subprocess, "run") as docker:
            docker.side_effect = [absent, None]
            with self.assertRaises(subprocess.CalledProcessError):
                run.run_slot(slot_id, run.replicas[0], Mock(), suites["s1"], None)
        start = docker.call_args_list[0].args[0]
        self.assertNotIn("GENTS_EVAL_EXPORT_JSONL=1", start)

        (run.dir / "logs" / slot_id).mkdir(parents=True, exist_ok=True)
        export = run.dir / "slots" / slot_id / "attempts" / "1" / "eval"
        write(export / "result.json", {"exit_code": 0, "run_ids": ["run-1"]})
        write(export / "export.jsonl", json.dumps({"run_id": "run-1"}) + "\n")
        run.settle(slot_id, 1, 0, "exited", export)
        self.assertEqual(run.state(slot_id)["state"], "done")
        self.assertFalse((run.dir / "exports").exists())

    def test_stage_usage_counts_follow_ups_and_keeps_unreported_usage_unknown(self):
        write(self.run_dir / "run.json", {**self.config, "export_jsonl": True})
        run = orchestrate.Run(self.run_dir)
        (slot_id,), _ = run.plan()
        (run.dir / "logs" / slot_id).mkdir(parents=True)
        export = self.run_dir / "slots" / slot_id / "attempts" / "1" / "eval"
        write(export / "result.json", {"exit_code": 0, "run_ids": ["run-1"]})
        write(export / "home/eval/runs/run-1/report.json", {"report": {"cells": [
            {"counts": {}, "usage": {"input_tokens": 250}, "slots": [
                {"case_id": "s1-case", "class": "pass", "score_bp": 10000}]}
        ]}})

        def request(request_id, calls, input_tokens, output_tokens, children=()):
            return {"request_id": request_id, "tool_calls": {"total": calls},
                    "usage": {"input_tokens": input_tokens, "output_tokens": output_tokens},
                    "child_requests": [{"transcript": child} for child in children]}

        child = request("child", 3, 50, None)
        huge_child = request("huge-child", 1, 2**64 - 1, 1)
        record = {"run_id": "run-1", "case_id": "s1-case", "split": "train", "stages": [
            {"stage_id": "build app", "transcript": request("build", 2, 100, 40, [child, child])},
            {"stage_id": "exercise", "transcript": request("exercise", 0, 0, 0)},
            {"stage_id": "missing", "transcript": request("missing", 2, 100, 40, [None])},
            {"stage_id": "overflow", "transcript": request("overflow", 1, 2, 1, [huge_child])},
            {"stage_id": "   ", "transcript": request("blank", 1, 1, 1)},
        ]}
        expected = [
            {"stage_id": "build app", "tool_calls": 5, "input_tokens": 150, "output_tokens": None},
            {"stage_id": "exercise", "tool_calls": 0, "input_tokens": 0, "output_tokens": 0},
            {"stage_id": "missing", "tool_calls": None, "input_tokens": None, "output_tokens": None},
            {"stage_id": "overflow", "tool_calls": 2, "input_tokens": None, "output_tokens": 2},
        ]
        for case, usage in (("s1-case", expected), ("another-case", None)):
            write(export / "export.jsonl", {**record, "case_id": case})
            run.settle(slot_id, 1, 0, "exited", export)
            slot = orchestrate.summarize(run, [slot_id])["slots"][0]
            self.assertEqual(slot["class"], "pass")
            self.assertEqual(slot["input_tokens"], 250)
            self.assertEqual(slot.get("stage_usage"), usage)
        with self.assertRaises(orchestrate.Untrusted):
            orchestrate.validated_jsonl(json.dumps({"run_id": None}).encode() + b"\n", None)

    def test_start_records_order_export_and_agent_memory(self):
        script = pathlib.Path(__file__).resolve().parents[1] / "run-container.sh"
        repo = pathlib.Path(__file__).resolve().parents[3]
        head = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "HEAD"], text=True).strip()
        bin_dir = self.run_dir.parent / "bin"
        bin_dir.mkdir(exist_ok=True)
        docker = bin_dir / "docker"
        docker.write_text(f"#!/usr/bin/env bash\necho '{IMAGE_ID} {head}'\n")
        docker.chmod(0o755)
        setsid = bin_dir / "setsid"
        setsid.write_text("#!/usr/bin/env bash\nprintf '{}' > summary.json\nexit 0\n")
        setsid.chmod(0o755)
        target = self.run_dir / "targets" / "replica-a.json"
        env = dict(
            os.environ,
            PATH=f"{bin_dir}:{os.environ['PATH']}",
            GENTS_EVAL_CONTAINER_HOST="local",
            GENTS_EVAL_CONTAINER_ROOT=str(self.run_dir.parent),
        )
        bad_order = subprocess.run(
            ["bash", str(script), "start", "--name", "bad-order", "--image", "gents-eval:abc",
             "--target", str(target), "--order", "bogus"],
            env=env, capture_output=True, text=True,
        )
        self.assertEqual(bad_order.returncode, 2)

        started = subprocess.run(
            ["bash", str(script), "start", "--name", "with-flags", "--image", "gents-eval:abc",
             "--target", str(target), "--suite", "workflows", "--order", "lexical", "--export-jsonl", "--agent-memory", "off"],
            env=env, capture_output=True, text=True,
        )
        self.assertEqual(started.returncode, 0, started.stderr)
        staged = self.run_dir.parent / "with-flags" / "run.json"
        self.assertTrue(staged.is_file(), started.stderr)
        cfg = json.loads(staged.read_text())
        self.assertEqual(cfg["order"], "lexical")
        self.assertTrue(cfg["export_jsonl"])
        self.assertEqual(cfg["agent_memory"], "off")

        defaulted = subprocess.run(
            ["bash", str(script), "start", "--name", "default-flags", "--image", "gents-eval:abc",
             "--target", str(target), "--suite", "workflows"],
            env=env, capture_output=True, text=True,
        )
        self.assertEqual(defaulted.returncode, 0, defaulted.stderr)
        staged_default = self.run_dir.parent / "default-flags" / "run.json"
        self.assertTrue(staged_default.is_file(), defaulted.stderr)
        cfg_default = json.loads(staged_default.read_text())
        self.assertEqual(cfg_default["order"], "lpt")
        self.assertFalse(cfg_default["export_jsonl"])
        self.assertEqual(cfg_default["agent_memory"], "default")

    def test_start_accepts_pulled_registry_image_and_hints_pull_when_missing(self):
        script = pathlib.Path(__file__).resolve().parents[1] / "run-container.sh"
        repo = pathlib.Path(__file__).resolve().parents[3]
        head = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "HEAD"], text=True).strip()
        image = "ghcr.io/gents-ai/gents-eval:v1.0.0-rc4"
        bin_dir = self.run_dir.parent / "bin-registry"
        bin_dir.mkdir(exist_ok=True)
        docker = bin_dir / "docker"
        docker.write_text(
            "#!/usr/bin/env bash\n"
            "[ \"${FAKE_DOCKER_MISSING:-0}\" = 1 ] && exit 1\n"
            f"echo '{IMAGE_ID} {head}'\n"
        )
        docker.chmod(0o755)
        setsid = bin_dir / "setsid"
        setsid.write_text("#!/usr/bin/env bash\nprintf '{}' > summary.json\nexit 0\n")
        setsid.chmod(0o755)
        target = self.run_dir / "targets" / "replica-a.json"
        env = dict(
            os.environ,
            PATH=f"{bin_dir}:{os.environ['PATH']}",
            GENTS_EVAL_CONTAINER_HOST="local",
            GENTS_EVAL_CONTAINER_ROOT=str(self.run_dir.parent),
        )
        missing = subprocess.run(
            ["bash", str(script), "start", "--name", "missing-registry", "--image", image,
             "--target", str(target), "--suite", "workflows"],
            env={**env, "FAKE_DOCKER_MISSING": "1"}, capture_output=True, text=True,
        )
        self.assertEqual(missing.returncode, 2)
        self.assertIn(f"docker pull {image}", missing.stderr)

        started = subprocess.run(
            ["bash", str(script), "start", "--name", "registry-image", "--image", image,
             "--target", str(target), "--suite", "workflows"],
            env=env, capture_output=True, text=True,
        )
        self.assertEqual(started.returncode, 0, started.stderr)
        run = orchestrate.Run(self.run_dir.parent / "registry-image")
        self.assertEqual(run.config["image"], image)
        self.assertEqual(run.config["image_commit"], head)

    def test_disk_budget_is_split_across_eval_and_workspace_tmpfs(self):
        eval_disk, workspace_disk = orchestrate.disk_budget_split("2g")
        self.assertEqual(eval_disk + workspace_disk, orchestrate.size_bytes("2g"))
        run = orchestrate.Run(self.run_dir)
        slots, suites = run.plan()
        absent = subprocess.CalledProcessError(125, "docker run")
        with patch.object(run, "docker", return_value=""), patch.object(orchestrate.subprocess, "run") as docker:
            docker.side_effect = [absent, None]
            with self.assertRaises(subprocess.CalledProcessError):
                run.run_slot(slots[0], run.replicas[0], Mock(), suites["s1"], None)
        start = docker.call_args_list[0].args[0]
        tmpfs = [start[i + 1] for i, arg in enumerate(start) if arg == "--tmpfs"]
        eval_mount = next(spec for spec in tmpfs if spec.startswith("/eval:"))
        ws_mount = next(spec for spec in tmpfs if spec.startswith("/workspace:"))
        expected_eval, expected_ws = orchestrate.disk_budget_split(self.config["limits"]["disk"])
        self.assertIn(f"size={expected_eval},", eval_mount)
        self.assertIn(f"size={expected_ws},", ws_mount)

    def test_export_retains_workspace_under_the_retained_trial_directory(self):
        def make_tar(files):
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w") as archive:
                for name, data in files:
                    info = tarfile.TarInfo(name=name)
                    info.size = len(data)
                    archive.addfile(info, io.BytesIO(data))
            buf.seek(0)
            return buf

        run = orchestrate.Run(self.run_dir)
        eval_tar = make_tar([("home/eval/runs/r1/trials/t1/evidence.json", b"{}")])
        ws_tar = make_tar([("output.txt", b"hello workspace")])

        class FakeProc:
            def __init__(self, stream):
                self.stdout = stream
            def kill(self):
                pass
            def wait(self):
                return 0

        logs = self.run_dir / "logs" / "slot-1"
        logs.mkdir(parents=True)
        dest = self.run_dir / "slots" / "slot-1" / "attempts" / "1"
        with patch.object(orchestrate.subprocess, "Popen", side_effect=[FakeProc(eval_tar), FakeProc(ws_tar)]):
            exported = run.export("container-1", dest, logs, self.config["limits"])
        retained_ws = exported / "home/eval/runs/r1/trials/t1/workspace/output.txt"
        self.assertTrue(retained_ws.is_file())
        self.assertEqual(retained_ws.read_bytes(), b"hello workspace")


if __name__ == "__main__":
    unittest.main()

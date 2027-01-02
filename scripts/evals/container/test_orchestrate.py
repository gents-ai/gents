import json
import os
import pathlib
import subprocess
import sys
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


def report(run_id, usage):
    return {"report": {
        "run": {"run_id": run_id, "split": "train", "seed_base": 1000, "trials_per_case": 1,
                "definition": {"definition_id": "s1-definition"}},
        "cells": [{"cell_id": "engineer", "counts": {"pass": 1}, "usage": usage, "slots": [{
            "case_id": "s1-case", "trial_index": 0, "class": "pass", "score_bp": 10000,
            "latest": {"trial_id": "trial-1", "attempt": 1, "stages": [{"stage_id": "build", "request_id": "r1"}]},
        }]}],
    }}


class HostDrivenOrchestrateTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(directory.cleanup)
        self.run_dir = pathlib.Path(directory.name) / "run"
        write(self.run_dir / "targets" / "replica-a.json", TARGET)
        self.fixtures = self.run_dir.parent.resolve() / "suites-checkout"
        write(self.fixtures / "matrix.json", {"default": ["s1"]})
        for suite in ("s1", "s2"):
            write(self.fixtures / f"ladder/{suite}/suite.json", {"id": suite, "title": suite, "coverage": []})
            write(self.fixtures / f"ladder/{suite}/pack_config.json",
                  {"eval_definitions": [{"definition_id": f"{suite}-definition", "cases": ["./cases/a.json"]}]})
            write(self.fixtures / f"ladder/{suite}/cases/a.json", {"case_id": f"{suite}-case", "split": "train"})
        self.fake_gents = self.run_dir.parent / "fake-gents"
        self.fake_gents.write_text("#!/usr/bin/env bash\nexit 0\n")
        self.fake_gents.chmod(0o755)
        self.config = {
            "name": "host-driven", "image": "gents-eval:abc", "image_id": IMAGE_ID,
            "gents_bin": str(self.fake_gents),
            "suites": ["s1"], "cases": [], "splits": ["train"],
            "trials": 1, "per_replica": 1, "per_trial": 1, "seed_base": 1000,
            "command_execution": "off", "require_ux_preview": False, "replicas": ["replica-a"],
            "limits": {"cpus": "4", "memory": "8g", "pids": 4096, "disk": "1g", "trial_secs": 60},
            "suites_dir": str(self.fixtures), "suites_commit": None,
        }
        write(self.run_dir / "run.json", self.config)

    def test_command_execution_off_runs_on_host_without_docker_or_relay(self):
        run = orchestrate.Run(self.run_dir)
        run.gents_bin = self.fake_gents
        slots = run.plan()
        self.assertEqual(slots, ["s1.s1-case.t0"])
        self.assertFalse((self.run_dir / "views").exists(), "no per-suite view staging")
        self.assertFalse((self.run_dir / "stamps").exists(), "no view stamps")
        captured = {}

        class FakeProc:
            pid = 999999

            def wait(self, timeout=None):
                eval_home = pathlib.Path(captured["env"]["GENTS_EVAL_HOME"])
                write(eval_home / "batch-1.json", {"runs": [{"args": ["--run-id", "run-off-1"]}]})
                write(eval_home / "eval/runs/run-off-1/report.json",
                      report("run-off-1", {"input_tokens": 10, "output_tokens": 5}))
                return 0

        def fake_popen(cmd, env=None, **kwargs):
            captured["cmd"] = cmd
            captured["env"] = env
            return FakeProc()

        relays = Mock()
        with patch.dict(os.environ, {"SECRET_HOST_TOKEN": "must-not-leak"}, clear=False):
            with patch.object(orchestrate.subprocess, "Popen", side_effect=fake_popen):
                run.run_slot(slots[0], run.replicas[0], relays)
        relays.start.assert_not_called()
        relays.stop.assert_not_called()
        self.assertEqual(captured["env"]["GENTS_EVAL_COMMAND_EXECUTION"], "off")
        self.assertEqual(captured["env"]["GENTS_EVAL_EXECUTOR"], "child-process")
        self.assertNotIn("GENTS_EVAL_TEMPERATURE", captured["env"])
        self.assertNotIn("SECRET_HOST_TOKEN", captured["env"])
        self.assertNotIn("GENTS_EVAL_ALLOW_HOST_BASH", captured["env"])
        self.assertNotIn("GENTS_EVAL_CONTAINER_SPEC", captured["env"])
        summary = orchestrate.summarize(run, slots)
        self.assertEqual(summary["results"], "grader-written")
        self.assertEqual(summary["totals"]["pass"], 1)
        self.assertEqual(summary["slots"][0]["class"], "pass")

    def test_command_execution_unrestricted_uses_container_spec_and_relay_and_grades_on_host(self):
        write(self.run_dir / "run.json", {**self.config, "command_execution": "unrestricted",
                                          "target_sampling": True, "require_ux_preview": True})
        run = orchestrate.Run(self.run_dir)
        run.gents_bin = self.fake_gents
        slots = run.plan()
        captured = {}

        class FakeProc:
            pid = 999998

            def wait(self, timeout=None):
                eval_home = pathlib.Path(captured["env"]["GENTS_EVAL_HOME"])
                write(eval_home / "batch-1.json", {"runs": [{"args": ["--run-id", "run-bash-1"]}]})
                write(eval_home / "eval/runs/run-bash-1/report.json",
                      report("run-bash-1", {"input_tokens": 42, "output_tokens": 11}))
                return 0

        def fake_popen(cmd, env=None, **kwargs):
            captured["cmd"] = cmd
            captured["env"] = env
            return FakeProc()

        relays = Mock()
        docker_calls = []

        def fake_docker_run(cmd, **kwargs):
            docker_calls.append(cmd)
            if cmd[:2] == ["docker", "ps"]:
                return subprocess.CompletedProcess(cmd, 0, stdout="deadbeef1234\n", stderr="")
            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

        with patch.dict(os.environ, {"OPENAI_API_KEY": "sk-must-not-leak"}, clear=False):
            with patch.object(orchestrate.subprocess, "Popen", side_effect=fake_popen):
                with patch.object(orchestrate.subprocess, "run", side_effect=fake_docker_run):
                    run.run_slot(slots[0], run.replicas[0], relays)
        relays.start.assert_called_once()
        relays.stop.assert_called_once()
        self.assertEqual(captured["env"]["GENTS_EVAL_TEMPERATURE"], "")
        self.assertEqual(captured["env"]["GENTS_EVAL_TOP_P"], "")
        self.assertNotIn("OPENAI_API_KEY", captured["env"])
        self.assertEqual(captured["env"]["GENTS_EVAL_ALLOW_HOST_BASH"], "1")
        self.assertEqual(
            docker_calls,
            [
                ["docker", "ps", "-q", "--filter", "label=gents-eval-run=host-driven",
                 "--filter", f"label=gents-eval-slot={slots[0]}"],
                ["docker", "rm", "-f", "deadbeef1234"],
            ],
        )
        spec_path = pathlib.Path(captured["env"]["GENTS_EVAL_CONTAINER_SPEC"])
        container_spec = json.loads(spec_path.read_text())
        self.assertEqual(container_spec["image_id"], IMAGE_ID)
        self.assertIs(container_spec["require_ux_preview"], True)
        self.assertEqual(container_spec["model_port"], 18781)
        self.assertEqual(container_spec["slot_id"], slots[0])
        summary = orchestrate.summarize(run, slots)
        self.assertEqual(summary["results"], "unauthenticated")
        self.assertIs(summary["require_ux_preview"], True)
        self.assertIn("--network none", summary["results_note"])
        self.assertIn("shares a UID", summary["results_note"])
        self.assertEqual(summary["totals"]["pass"], 1)

    def test_preview_requires_a_container_and_is_pinned_in_the_plan(self):
        write(self.run_dir / "run.json", {**self.config, "require_ux_preview": True})
        with self.assertRaisesRegex(ValueError, "requires command_execution=unrestricted"):
            orchestrate.Run(self.run_dir)
        config = {**self.config, "command_execution": "unrestricted"}
        write(self.run_dir / "run.json", config)
        run = orchestrate.Run(self.run_dir)
        self.assertIs(run.require_ux_preview, False)
        (slot,) = run.plan()
        write(self.run_dir / "slots" / slot / "state.json", {"state": "done"})
        write(self.run_dir / "run.json", {**config, "require_ux_preview": True})
        with self.assertRaisesRegex(SystemExit, "finished slots under the slot plan"):
            orchestrate.Run(self.run_dir).plan()

    def test_missing_preview_choice_is_a_clean_refusal(self):
        self.config.pop("require_ux_preview")
        write(self.run_dir / "run.json", self.config)
        result = subprocess.run(
            [sys.executable, "-B", orchestrate.__file__, "run", str(self.run_dir)],
            text=True, capture_output=True,
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("refused: require_ux_preview must be a boolean", result.stdout)
        self.assertNotIn("Traceback", result.stderr)

    def test_old_image_grader_is_refused_before_planning_a_required_preview(self):
        self.config.pop("gents_bin")
        write(self.run_dir / "run.json", {**self.config, "command_execution": "unrestricted",
                                          "require_ux_preview": True})
        extracted = self.run_dir / "bin" / "gents"
        extracted.parent.mkdir()
        self.fake_gents.rename(extracted)
        result = subprocess.run(
            [sys.executable, "-B", orchestrate.__file__, "run", str(self.run_dir)],
            env={"PATH": os.environ["PATH"]}, text=True, capture_output=True,
        )
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("does not support require_ux_preview", result.stdout)
        self.assertFalse((self.run_dir / "plan.json").exists())
        self.assertFalse((self.run_dir / "summary.json").exists())

    def test_preview_support_checks_the_configured_batch_grader(self):
        write(self.fake_gents, '#!/bin/sh\ntest "$*" = "utils eval batch --help" || exit 2\n'
                                'echo "Set require_ux_preview to true"\n')
        run = orchestrate.Run(self.run_dir)
        run.gents_bin = run.resolve_gents_bin()
        run.require_preview_support()

    def test_preview_probe_requires_assets_and_a_successful_quiet_render(self):
        probe = pathlib.Path(__file__).with_name("preview-probe.sh")
        assets = self.run_dir / "assets"
        chromium = self.run_dir / "chromium"
        env = dict(os.environ, PATH=f"{self.run_dir}:{os.environ['PATH']}", TMPDIR=str(self.run_dir))

        def run_probe():
            return subprocess.run(["bash", str(probe), str(assets)], env=env, text=True, capture_output=True)

        for asset in ("ux-preview.html", "ux-sandbox/runtime.js"):
            result = run_probe()
            self.assertEqual(result.returncode, 1)
            self.assertIn(f"Missing UX preview asset {assets / asset}", result.stderr)
            write(assets / asset, "present")

        write(chromium, "#!/bin/sh\necho '<title>42</title>'\nexit 1\n")
        chromium.chmod(0o755)
        self.assertNotEqual(run_probe().returncode, 0)
        write(chromium, "#!/bin/sh\necho '<title>wrong</title>'\n")
        self.assertNotEqual(run_probe().returncode, 0)
        write(chromium, "#!/bin/sh\necho '<title>42</title>'\n")
        result = run_probe()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertFalse(list(self.run_dir.glob("tmp.*")))

    def test_unrestricted_mode_requires_a_pinned_image_id(self):
        bad = dict(self.config, command_execution="unrestricted")
        bad.pop("image_id")
        write(self.run_dir / "run.json", bad)
        with self.assertRaisesRegex(ValueError, "requires a pinned container image_id"):
            orchestrate.Run(self.run_dir)

    def test_dockerfile_and_release_check_contain_no_suites_or_grader_scripts(self):
        evals = pathlib.Path(__file__).resolve().parents[1]
        self.assertFalse((evals / "container/entrypoint.sh").exists())
        dockerfile = (evals / "container/Dockerfile").read_text()
        self.assertNotIn("COPY scripts/evals", dockerfile)
        self.assertNotIn("/opt/gents/suites", dockerfile)
        release = (evals.parents[1] / ".github/workflows/release-container.yml").read_text()
        self.assertIn("test ! -e /opt/gents/suites", release)
        self.assertIn("test ! -e /opt/gents/src/scripts/evals", release)

    def test_plan_and_resume_refuse_suites_commit_or_plan_drift_after_finished_slot(self):
        recorded = "a" * 40
        write(self.run_dir / "run.json", {**self.config, "suites_commit": recorded})
        with patch.object(orchestrate.registry, "revision", return_value="b" * 40):
            with self.assertRaisesRegex(SystemExit, "start a new run directory"):
                orchestrate.Run(self.run_dir).plan()
        with patch.object(orchestrate.registry, "revision", return_value=recorded):
            slots = orchestrate.Run(self.run_dir).plan()
            self.assertEqual(slots, ["s1.s1-case.t0"])
            write(self.run_dir / "slots" / slots[0] / "state.json", {"state": "done", "attempt": 1})
            write(self.run_dir / "run.json", {**self.config, "suites_commit": recorded, "trials": 2})
            with self.assertRaisesRegex(SystemExit, "finished slots under the slot plan"):
                orchestrate.Run(self.run_dir).plan()

    def test_lpt_orders_heavier_cases_before_lighter_cases(self):
        write(self.fixtures / "ladder/s1/pack_config.json", {"eval_definitions": [{
            "definition_id": "s1-definition",
            "cases": ["./cases/light.json", "./cases/heavy.json"],
        }]})
        write(self.fixtures / "ladder/s1/cases/light.json", {
            "case_id": "light", "split": "train", "stages": [{"prompt": "hi"}],
        })
        write(self.fixtures / "ladder/s1/cases/heavy.json", {
            "case_id": "heavy", "split": "train",
            "stages": [
                {"prompt": "step 1", "continuation": {"max": 3}, "settle": True, "deadline_secs": 300, "checks": [{}]},
                {"prompt": "step 2", "checks": [{}, {}]},
            ],
        })
        self.assertEqual(orchestrate.Run(self.run_dir).plan(), ["s1.heavy.t0", "s1.light.t0"])
        write(self.run_dir / "run.json", {**self.config, "order": "lexical"})
        self.assertEqual(orchestrate.Run(self.run_dir).plan(), ["s1.light.t0", "s1.heavy.t0"])

    def test_mismatched_reports_cannot_supply_a_grade(self):
        run = orchestrate.Run(self.run_dir)
        (slot_id,) = run.plan()
        slot = run.dir / "slots" / slot_id
        export = slot / "attempts/1/eval"
        write(slot / "state.json", {"state": "done", "run_id": "run-1", "export": str(export)})
        path = export / "home/eval/runs/run-1/report.json"
        for field, value in (
            ("run_id", "another-run"), ("split", "held_out"), ("seed_base", 999),
            ("definition", {"definition_id": "s2-definition"}), ("trials_per_case", 2),
        ):
            with self.subTest(field=field):
                view = report("run-1", {})
                view["report"]["run"][field] = value
                write(path, view)
                summary = orchestrate.summarize(run, [slot_id])
                self.assertEqual(summary["totals"]["pass"], 0)
                self.assertEqual(summary["slots"][0]["state"], "unreadable")
        for field, value in (("case_id", "other-case"), ("trial_index", 1)):
            with self.subTest(field=field):
                view = report("run-1", {})
                view["report"]["cells"][0]["slots"][0][field] = value
                write(path, view)
                self.assertEqual(orchestrate.slot_summary(run, slot_id)["state"], "unreadable")
        view = report("run-1", {})
        slots = view["report"]["cells"][0]["slots"]
        slots.append({**slots[0], "class": "fail"})
        write(path, view)
        self.assertEqual(orchestrate.slot_summary(run, slot_id)["state"], "unreadable")

    def test_stage_usage_deduplicates_exact_requests_and_refuses_conflicting_evidence(self):
        child = {"request_id": "child", "tool_calls": {"total": 2},
                 "usage": {"input_tokens": 10, "output_tokens": 0}, "child_requests": []}
        edge = {"request_id": "child", "transcript": child}
        root = {"request_id": "root", "tool_calls": {"total": 1},
                "usage": {"input_tokens": 5, "output_tokens": 3}, "child_requests": [edge, edge]}
        self.assertEqual(orchestrate.request_usage(root), {"tool_calls": 3, "input_tokens": 15, "output_tokens": 3})
        for bad in (dict(edge, request_id="other"), dict(edge, transcript_error="unavailable"),
                    dict(edge, transcript=dict(child, usage={"input_tokens": 30, "output_tokens": 0}))):
            with self.subTest(bad=bad):
                self.assertEqual(orchestrate.request_usage(dict(root, child_requests=[edge, bad])),
                                 {"tool_calls": None, "input_tokens": None, "output_tokens": None})

    def test_stage_usage_and_jsonl_export_on_host(self):
        write(self.run_dir / "run.json", {**self.config, "export_jsonl": True})
        run = orchestrate.Run(self.run_dir)
        run.gents_bin = self.fake_gents
        (slot_id,) = run.plan()
        (run.dir / "logs" / slot_id).mkdir(parents=True)
        attempt_eval = run.dir / "slots" / slot_id / "attempts" / "1" / "eval"
        write(attempt_eval / "home/batch-1.json", {"runs": [{"args": ["--run-id", "run-1"]}]})
        write(attempt_eval / "home/eval/runs/run-1/report.json", report("run-1", {"input_tokens": 250}))
        record = {
            "run_id": "run-1", "case_id": "s1-case", "split": "train",
            "definition_id": "s1-definition", "cell_id": "engineer", "trial_index": 0,
            "trial_id": "trial-1", "attempt": 1, "class": "pass", "score_bp": 10000,
            "stages": [{
                "stage_id": "build", "request_id": "r1",
                "transcript": {
                    "request_id": "r1", "tool_calls": {"total": 2},
                    "usage": {"input_tokens": 100, "output_tokens": 40},
                    "child_requests": [{
                        "request_id": "c1",
                        "transcript": {
                            "request_id": "c1", "tool_calls": {"total": 3},
                            "usage": {"input_tokens": 50, "output_tokens": 10},
                            "child_requests": [],
                        }
                    }],
                },
            }],
        }

        def fake_export(cmd, **kwargs):
            out = pathlib.Path(cmd[cmd.index("--output-file") + 1])
            out.write_text(json.dumps(record, ensure_ascii=False) + "\n", encoding="utf-8")
            return subprocess.CompletedProcess(cmd, 0)

        spec = orchestrate.load(run.dir / "slots" / slot_id / "control" / "slot.json")
        with patch.object(orchestrate.subprocess, "run", side_effect=fake_export):
            run.settle(slot_id, 1, 0, "exited", attempt_eval, spec)
        summary = orchestrate.summarize(run, [slot_id])
        self.assertEqual(summary["totals"]["input_tokens"], 250)
        self.assertIsNone(summary["totals"]["output_tokens"])
        slot = summary["slots"][0]
        self.assertEqual(slot["class"], "pass")
        self.assertEqual(slot["export_jsonl"], f"exports/{slot_id}.jsonl")
        self.assertEqual(slot["stage_usage"], [{
            "stage_id": "build", "tool_calls": 5, "input_tokens": 150, "output_tokens": 50,
        }])

        report_path = attempt_eval / "home/eval/runs/run-1/report.json"
        view = orchestrate.load(report_path)
        trial = view["report"]["cells"][0]["slots"][0]
        for target, key, value in (
            (trial["latest"], "trial_id", "another-trial"),
            (trial["latest"]["stages"][0], "request_id", "another-request"),
            (trial, "score_bp", 9000),
        ):
            with self.subTest(key=key):
                original = target[key]
                target[key] = value
                write(report_path, view)
                slot = orchestrate.slot_summary(run, slot_id)
                self.assertEqual(slot["class"], "pass")
                self.assertIn("export_jsonl_error", slot)
                self.assertNotIn("stage_usage", slot)
                target[key] = original
        write(report_path, view)
        export = run.dir / "exports" / f"{slot_id}.jsonl"
        for replacement in ("", None):
            with self.subTest(replacement=replacement):
                if replacement is None:
                    export.unlink()
                else:
                    write(export, replacement)
                slot = orchestrate.slot_summary(run, slot_id)
                self.assertIn("export_jsonl_error", slot)
                self.assertNotIn("stage_usage", slot)

        for target, key in ((record, "trial_id"), (record["stages"][0], "stage_id"),
                            (record["stages"][0]["transcript"], "request_id")):
            with self.subTest(key=key):
                original = target[key]
                target[key] = "mismatch"
                with patch.object(orchestrate.subprocess, "run", side_effect=fake_export):
                    run.settle(slot_id, 1, 0, "exited", attempt_eval, spec)
                slot = orchestrate.slot_summary(run, slot_id)
                self.assertEqual(slot["class"], "pass")
                self.assertIn("export_jsonl_error", slot)
                self.assertNotIn("stage_usage", slot)
                self.assertFalse(export.exists())
                target[key] = original

    def test_start_script_refuses_host_preview(self):
        script = pathlib.Path(__file__).resolve().parents[1] / "run-container.sh"
        result = subprocess.run(
            ["bash", str(script), "start", "--name", "host-run", "--image", "gents-eval:abc",
             "--target", str(self.run_dir / "targets" / "replica-a.json"), "--require-ux-preview"],
            text=True, capture_output=True,
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("--require-ux-preview requires --command-execution unrestricted", result.stderr)

    def test_start_script_stages_run_ladder_without_entrypoint(self):
        script = pathlib.Path(__file__).resolve().parents[1] / "run-container.sh"
        repo = pathlib.Path(__file__).resolve().parents[3]
        head = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "HEAD"], text=True).strip()
        bin_dir = self.run_dir.parent / "bin"
        bin_dir.mkdir(exist_ok=True)
        for name, body in (("docker", f"echo '{IMAGE_ID} {head}'\n"), ("setsid", "printf '{}' > summary.json\nexit 0\n")):
            (bin_dir / name).write_text("#!/usr/bin/env bash\n" + body)
            (bin_dir / name).chmod(0o755)
        env = dict(
            os.environ,
            PATH=f"{bin_dir}:{os.environ['PATH']}",
            GENTS_EVAL_CONTAINER_HOST="local",
            GENTS_EVAL_CONTAINER_ROOT=str(self.run_dir.parent),
            GENTS_EVAL_SUITES_DIR=str(self.fixtures),
        )
        for name, preview in (
            ("host-run", []),
            ("preview-run", ["--command-execution", "unrestricted", "--require-ux-preview"]),
        ):
            started = subprocess.run(
                ["bash", str(script), "start", "--name", name, "--image", "gents-eval:abc",
                 "--target", str(self.run_dir / "targets" / "replica-a.json"),
                 "--suite", "s1", "--order", "lexical", "--export-jsonl", "--agent-memory", "off",
                 "--target-sampling", "--gents-bin", str(self.fake_gents),
                 *preview],
                env=env, capture_output=True, text=True,
            )
            self.assertEqual(started.returncode, 0, started.stderr)
            staged = self.run_dir.parent / name
            self.assertTrue((staged / "launcher" / "run-ladder.sh").is_file())
            self.assertFalse((staged / "launcher" / "entrypoint.sh").exists())
            cfg = json.loads((staged / "run.json").read_text())
            self.assertEqual(cfg["order"], "lexical")
            self.assertTrue(cfg["export_jsonl"])
            self.assertTrue(cfg["target_sampling"])
            self.assertIs(cfg["require_ux_preview"], bool(preview))
            self.assertEqual(cfg["agent_memory"], "off")
            self.assertEqual(cfg["scope"], "auto")
            self.assertEqual(cfg["gents_bin"], str(self.fake_gents))

    def test_scope_validation_and_unrestricted_refusal(self):
        write(self.run_dir / "run.json", {**self.config, "scope": "pooled"})
        self.assertEqual(orchestrate.Run(self.run_dir).scope, "pooled")

        write(self.run_dir / "run.json", {**self.config, "scope": "invalid"})
        with self.assertRaises(ValueError):
            orchestrate.Run(self.run_dir)

        write(
            self.run_dir / "run.json",
            {**self.config, "command_execution": "unrestricted", "scope": "pooled"},
        )
        with self.assertRaises(ValueError):
            orchestrate.Run(self.run_dir)


if __name__ == "__main__":
    unittest.main()

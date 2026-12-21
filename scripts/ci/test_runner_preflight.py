#!/usr/bin/env python3
"""Unit tests for scripts/ci/runner_preflight.py and PM3 workflow invariants."""

from __future__ import annotations

from collections import namedtuple
import io
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent.parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import runner_preflight  # noqa: E402

DiskUsage = namedtuple("DiskUsage", ["total", "used", "free"])


def _completed(returncode: int = 0, stdout: str = "") -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(args=[], returncode=returncode, stdout=stdout, stderr="")


class RunnerPreflightTests(unittest.TestCase):
    def _write_meminfo(self, directory: Path, total_gib: float, avail_gib: float) -> Path:
        path = directory / "meminfo"
        total_kib = int(total_gib * 1024 * 1024)
        avail_kib = int(avail_gib * 1024 * 1024)
        path.write_text(
            f"MemTotal:       {total_kib} kB\n"
            f"MemFree:        1048576 kB\n"
            f"MemAvailable:   {avail_kib} kB\n",
            encoding="utf-8",
        )
        return path

    def test_linux_healthy_runner_passes_with_single_batched_pkg_config_call(self) -> None:
        calls: list[list[str]] = []

        def fake_run(cmd, **_kwargs):
            calls.append(list(cmd))
            return _completed(0)

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            meminfo = self._write_meminfo(tmp_path, total_gib=32.0, avail_gib=24.0)
            result = runner_preflight.run_preflight(
                workspace=tmp_path,
                min_free_gib=10.0,
                min_total_ram_gib=4.0,
                min_avail_ram_gib=2.0,
                os_name="Linux",
                host="minisforum-3-l",
                role="linux-lint",
                runner_temp="",
                which_fn=lambda _: "/usr/bin/pkg-config",
                run_fn=fake_run,
                disk_usage_fn=lambda _: DiskUsage(200 * runner_preflight.GIB, 50 * runner_preflight.GIB, 150 * runner_preflight.GIB),
                meminfo_path=meminfo,
            )

        self.assertTrue(result.ok)
        self.assertEqual(result.linux_libs_status, "ok")
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0][:2], ["pkg-config", "--exists"])
        summary = runner_preflight.format_summary_line(result)
        self.assertIn("runner-preflight: ok", summary)
        self.assertIn("host=minisforum-3-l", summary)
        self.assertIn("role=linux-lint", summary)
        self.assertIn("linux_libs=ok", summary)

    def test_linux_missing_packages_reports_exact_apt_names(self) -> None:
        missing = {"libxml-2.0", "ncurses"}

        def fake_run(cmd, **_kwargs):
            requested = set(cmd[2:])
            return _completed(1 if requested & missing else 0)

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            meminfo = self._write_meminfo(tmp_path, total_gib=16.0, avail_gib=10.0)
            result = runner_preflight.run_preflight(
                workspace=tmp_path,
                min_free_gib=10.0,
                min_total_ram_gib=4.0,
                min_avail_ram_gib=2.0,
                os_name="Linux",
                host="minisforum-3-d",
                runner_temp="",
                which_fn=lambda _: "/usr/bin/pkg-config",
                run_fn=fake_run,
                disk_usage_fn=lambda _: DiskUsage(100 * runner_preflight.GIB, 20 * runner_preflight.GIB, 80 * runner_preflight.GIB),
                meminfo_path=meminfo,
            )

        self.assertFalse(result.ok)
        self.assertEqual(result.linux_libs_status, "missing")
        self.assertEqual(len(result.failures), 1)
        self.assertIn("libxml2-dev", result.failures[0])
        self.assertIn("libncurses-dev", result.failures[0])
        self.assertIn("provision-ghrunner-root.sh", result.failures[0])

    def test_linux_missing_pkg_config_binary_fails_cleanly(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            meminfo = self._write_meminfo(tmp_path, total_gib=16.0, avail_gib=10.0)
            result = runner_preflight.run_preflight(
                workspace=tmp_path,
                min_free_gib=10.0,
                min_total_ram_gib=4.0,
                min_avail_ram_gib=2.0,
                os_name="Linux",
                host="linux-bare",
                runner_temp="",
                which_fn=lambda _: None,
                disk_usage_fn=lambda _: DiskUsage(100 * runner_preflight.GIB, 20 * runner_preflight.GIB, 80 * runner_preflight.GIB),
                meminfo_path=meminfo,
            )

        self.assertFalse(result.ok)
        self.assertIn("pkg-config is not installed", result.failures[0])

    def test_macos_skips_linux_pkg_config_and_checks_sysctl_ram(self) -> None:
        def fake_run(cmd, **_kwargs):
            self.assertEqual(cmd, ["sysctl", "-n", "hw.memsize"])
            return _completed(0, stdout=str(64 * runner_preflight.GIB))

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            result = runner_preflight.run_preflight(
                workspace=tmp_path,
                min_free_gib=10.0,
                min_total_ram_gib=4.0,
                min_avail_ram_gib=2.0,
                os_name="Darwin",
                host="studio-1",
                runner_temp="",
                which_fn=lambda _: None,
                run_fn=fake_run,
                disk_usage_fn=lambda _: DiskUsage(500 * runner_preflight.GIB, 100 * runner_preflight.GIB, 400 * runner_preflight.GIB),
            )

        self.assertTrue(result.ok)
        self.assertEqual(result.linux_libs_status, "skipped")
        self.assertAlmostEqual(result.ram_total_gib or 0.0, 64.0, places=1)
        self.assertIsNone(result.ram_avail_gib)

    def test_low_disk_and_low_memory_report_both_failures(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            meminfo = self._write_meminfo(tmp_path, total_gib=3.0, avail_gib=0.8)
            result = runner_preflight.run_preflight(
                workspace=tmp_path,
                min_free_gib=10.0,
                min_total_ram_gib=4.0,
                min_avail_ram_gib=2.0,
                os_name="Linux",
                host="workstation-1-p-1",
                runner_temp="",
                which_fn=lambda _: "/usr/bin/pkg-config",
                run_fn=lambda *_args, **_kwargs: _completed(0),
                disk_usage_fn=lambda _: DiskUsage(100 * runner_preflight.GIB, 96 * runner_preflight.GIB, 4 * runner_preflight.GIB),
                meminfo_path=meminfo,
            )

        self.assertFalse(result.ok)
        joined = "\n".join(result.failures)
        self.assertIn("low disk space", joined)
        self.assertIn("insufficient host RAM", joined)
        self.assertIn("low available memory", joined)

    def test_emit_failure_reports_writes_gha_annotation_and_step_summary(self) -> None:
        result = runner_preflight.PreflightResult(
            host="minisforum-3-l",
            os_name="Linux",
            role="linux-lint",
            disk_free_gib=4.2,
            ram_total_gib=32.0,
            ram_avail_gib=12.0,
            linux_libs_status="missing",
            failures=("low disk space on /work: 4.2 GiB free (minimum required: 10.0 GiB)",),
        )
        stdout = io.StringIO()
        stderr = io.StringIO()
        with tempfile.TemporaryDirectory() as tmp:
            summary_file = Path(tmp) / "step_summary.md"
            with mock.patch.object(sys, "stdout", stdout), mock.patch.object(sys, "stderr", stderr):
                runner_preflight.emit_failure_reports(
                    result,
                    github_actions=True,
                    step_summary_path=str(summary_file),
                )
            summary_text = summary_file.read_text(encoding="utf-8")

        self.assertIn("::error title=Runner pre-flight failed on minisforum-3-l::", stdout.getvalue())
        self.assertIn("ERROR: low disk space", stderr.getvalue())
        self.assertIn("### Runner pre-flight failed on `minisforum-3-l` (role `linux-lint`)", summary_text)
        self.assertIn("low disk space", summary_text)

    def test_env_floor_zero_disables_threshold(self) -> None:
        with mock.patch.dict(os.environ, {"GENTS_PREFLIGHT_MIN_FREE_GIB": "0"}, clear=False):
            args = runner_preflight.parse_args([])
        self.assertEqual(args.min_free_gib, 0.0)

    def test_min_free_gib_ignores_post_reclaim_cargo_build_min_free_gib(self) -> None:
        with mock.patch.dict(
            os.environ,
            {"GENTS_PREFLIGHT_MIN_FREE_GIB": "", "CARGO_BUILD_MIN_FREE_GIB": "64"},
            clear=False,
        ):
            args = runner_preflight.parse_args([])
        self.assertEqual(args.min_free_gib, runner_preflight.DEFAULT_MIN_FREE_GIB)

    def test_preflight_min_free_gib_overrides_default(self) -> None:
        with mock.patch.dict(
            os.environ,
            {"GENTS_PREFLIGHT_MIN_FREE_GIB": "12", "CARGO_BUILD_MIN_FREE_GIB": "64"},
            clear=False,
        ):
            args = runner_preflight.parse_args([])
        self.assertEqual(args.min_free_gib, 12.0)


class WorkflowInvariantTests(unittest.TestCase):
    def test_rust_runner_action_runs_preflight_first(self) -> None:
        action = (REPO_ROOT / ".github/actions/rust-runner/action.yml").read_text(encoding="utf-8")
        steps_section = action.split("steps:\n", 1)[1]
        first_step_block = steps_section.split("\n    - ", 2)[0]
        self.assertIn("scripts/ci/runner_preflight.py", first_step_block)

    def test_managed_runtime_update_keeps_starter_sources_out_of_target(self) -> None:
        workflow = (REPO_ROOT / ".github/workflows/managed-runtime-update.yml").read_text(
            encoding="utf-8"
        )
        self.assertIn("STARTER_BUNDLE_SOURCES_DIR: ${{ runner.temp }}/starter-bundle-sources", workflow)
        self.assertIn("target/core-packs/SOURCE", workflow)

    def test_desktop_ui_qa_uses_concurrency_ephemeral_port_and_summary(self) -> None:
        workflow = (REPO_ROOT / ".github/workflows/desktop-ui-qa.yml").read_text(encoding="utf-8")
        self.assertIn("concurrency:", workflow)
        self.assertIn("--port=0", workflow)
        self.assertIn("timeout-minutes: 15", workflow)
        self.assertIn("GITHUB_STEP_SUMMARY", workflow)


if __name__ == "__main__":
    unittest.main()

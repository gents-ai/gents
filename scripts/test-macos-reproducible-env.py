#!/usr/bin/env python3
"""Unit tests for scripts/macos-reproducible-env.sh."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ENV_SCRIPT = ROOT / "scripts" / "macos-reproducible-env.sh"


def _clean_env() -> dict[str, str]:
    drop = {
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS",
        "CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER",
        "CFLAGS",
        "CXXFLAGS",
        "MACOSX_DEPLOYMENT_TARGET",
        "SOURCE_DATE_EPOCH",
        "ZERO_AR_DATE",
    }
    return {k: v for k, v in os.environ.items() if k not in drop}


@unittest.skipUnless(sys.platform == "darwin", "requires macOS toolchain")
class MacosReproducibleEnvTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="gents-repro-env-test-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def test_exports_deterministic_env_and_preserves_armv8_cfgs(self) -> None:
        target_dir = self.tmp / "target-out"
        cargo_home = self.tmp / "cargo-home"
        gh_env = self.tmp / "github_env"
        provenance = self.tmp / "provenance.json"

        env = _clean_env()
        env["GENTS_BUILD_GIT_SHA"] = "a" * 40
        env["GENTS_BUILD_GIT_REF"] = "refs/tags/v1.0.0"
        env["GENTS_BUILD_GIT_TAG"] = "v1.0.0"
        env["GENTS_BUILD_GIT_DIRTY"] = "false"
        env["SOURCE_DATE_EPOCH"] = "1700000000"

        proc = subprocess.run(
            [
                "bash",
                str(ENV_SCRIPT),
                "--workspace-root",
                str(ROOT),
                "--target-dir",
                str(target_dir),
                "--cargo-home",
                str(cargo_home),
                "--github-env",
                str(gh_env),
                "--print-provenance",
                str(provenance),
                "--append-link-args",
                "--exec",
                "python3",
                "-c",
                "import json, os, sys; print(json.dumps({'argv': sys.argv[1:], 'env': {k: os.environ.get(k) for k in ["
                "'CARGO_HOME', 'CARGO_TARGET_DIR', 'CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER', "
                "'CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS', 'CFLAGS', 'CXXFLAGS', "
                "'MACOSX_DEPLOYMENT_TARGET', 'SOURCE_DATE_EPOCH', 'ZERO_AR_DATE']}}))",
            ],
            env=env,
            check=True,
            text=True,
            capture_output=True,
        )

        payload = json.loads(proc.stdout)
        exported = payload["env"]
        self.assertEqual(exported["CARGO_HOME"], str(cargo_home.resolve()))
        self.assertEqual(exported["CARGO_TARGET_DIR"], str(target_dir.resolve()))
        self.assertEqual(exported["CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER"], "/usr/bin/clang")
        self.assertEqual(exported["MACOSX_DEPLOYMENT_TARGET"], "11.0")
        self.assertEqual(exported["SOURCE_DATE_EPOCH"], "1700000000")
        self.assertEqual(exported["ZERO_AR_DATE"], "1")

        self.assertEqual(
            payload["argv"],
            [
                "-C",
                "link-arg=-Wl,-no_exported_symbols",
                "-C",
                "link-arg=-Wl,-reproducible",
            ],
        )

        rustflags = exported["CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS"]
        self.assertIn("--cfg aes_armv8", rustflags)
        self.assertIn("--cfg polyval_armv8", rustflags)
        self.assertIn(f"--remap-path-prefix={cargo_home.resolve()}=/cargo", rustflags)
        self.assertIn(f"--remap-path-prefix={ROOT.resolve()}=/gents", rustflags)
        self.assertIn(f"--remap-path-prefix={target_dir.resolve()}=/target", rustflags)
        self.assertIn("=/rustc", rustflags)

        self.assertIn(f"-ffile-prefix-map={ROOT.resolve()}=/gents", exported["CFLAGS"])
        self.assertEqual(exported["CFLAGS"], exported["CXXFLAGS"])

        gh_lines = gh_env.read_text(encoding="utf-8")
        self.assertIn(f"CARGO_HOME={cargo_home.resolve()}\n", gh_lines)
        self.assertIn("SOURCE_DATE_EPOCH=1700000000\n", gh_lines)
        self.assertIn("ZERO_AR_DATE=1\n", gh_lines)
        self.assertIn("CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER=/usr/bin/clang\n", gh_lines)

        prov = json.loads(provenance.read_text(encoding="utf-8"))
        self.assertEqual(prov["schema_version"], 1)
        self.assertEqual(prov["git_sha"], "a" * 40)
        self.assertEqual(prov["macosx_deployment_target"], "11.0")
        self.assertEqual(prov["source_date_epoch"], "1700000000")
        self.assertEqual(len(prov["cargo_lock_sha256"]), 64)
        self.assertTrue(prov["rustc_version"].startswith("rustc "))

    def test_derives_source_date_epoch_from_git_when_unset(self) -> None:
        env = _clean_env()
        proc = subprocess.run(
            [
                "bash",
                str(ENV_SCRIPT),
                "--workspace-root",
                str(ROOT),
                "--target-dir",
                str(self.tmp / "target"),
                "--exec",
                "python3",
                "-c",
                "import os; print(os.environ['SOURCE_DATE_EPOCH'])",
            ],
            env=env,
            check=True,
            text=True,
            capture_output=True,
        )
        epoch = int(proc.stdout.strip())
        self.assertGreater(epoch, 1_700_000_000)

    def test_fails_cleanly_when_source_date_epoch_unset_and_git_unavailable(self) -> None:
        non_git_workspace = self.tmp / "no-git-workspace"
        non_git_workspace.mkdir()
        proc = subprocess.run(
            [
                "bash",
                str(ENV_SCRIPT),
                "--workspace-root",
                str(non_git_workspace),
                "--target-dir",
                str(self.tmp / "target"),
            ],
            env=_clean_env(),
            text=True,
            capture_output=True,
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("SOURCE_DATE_EPOCH", proc.stderr)

    def test_rejects_inherited_rustflags_and_encoded_rustflags(self) -> None:
        for var_name in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"):
            with self.subTest(var_name=var_name):
                env = _clean_env()
                env[var_name] = "-C opt-level=3"
                proc = subprocess.run(
                    [
                        "bash",
                        str(ENV_SCRIPT),
                        "--workspace-root",
                        str(ROOT),
                        "--target-dir",
                        str(self.tmp / "target"),
                    ],
                    env=env,
                    text=True,
                    capture_output=True,
                )
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("RUSTFLAGS", proc.stderr)

    def test_rejects_append_link_args_without_exec(self) -> None:
        proc = subprocess.run(
            [
                "bash",
                str(ENV_SCRIPT),
                "--workspace-root",
                str(ROOT),
                "--target-dir",
                str(self.tmp / "target"),
                "--append-link-args",
            ],
            env=_clean_env(),
            text=True,
            capture_output=True,
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("--append-link-args requires --exec", proc.stderr)

    def test_rejects_paths_with_whitespace_comma_or_equals(self) -> None:
        for bad_name in ("dir with space", "dir,comma", "dir=equals"):
            with self.subTest(bad_name=bad_name):
                bad_dir = self.tmp / bad_name
                bad_dir.mkdir()
                proc = subprocess.run(
                    [
                        "bash",
                        str(ENV_SCRIPT),
                        "--workspace-root",
                        str(ROOT),
                        "--target-dir",
                        str(bad_dir),
                    ],
                    env=_clean_env(),
                    text=True,
                    capture_output=True,
                )
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("whitespace", proc.stderr)


if __name__ == "__main__":
    unittest.main()

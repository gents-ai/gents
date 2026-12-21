#!/usr/bin/env python3
"""Unit tests for scripts/ci/test_env.py."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import test_env  # noqa: E402


class TestHermeticTestEnv(unittest.TestCase):
    def test_scrubs_ambient_gents_vars_and_keeps_allowlist(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            real_home = Path(tmp) / "real-home"
            real_home.mkdir()
            isolated_home = Path(tmp) / "isolated-home"
            base = {
                "HOME": str(real_home),
                "PATH": "/usr/bin:/bin",
                "GENTS_P2P_TRANSPORT": "quic",
                "GENTS_HOME": str(real_home / ".gents"),
                "GENTS_MODEL": "claude-opus",
                "GENTS_INFERENCE_URL": "local-endpoint",
                "GENTS_VOICE_LOG": "/tmp/voice.log",
                "GENTS_BUILD_GIT_SHA": "ci",
                "GENTS_CI_KEEP_TARGET_TREE": "true",
                "GENTS_CORE_PACKS_DIR": "/var/cache/packs",
                "GENTS_LEAN_CONTRACT_FILE": "/tmp/contract.snapshot",
                "GENTS_TEST_BINARIES_PREBUILT": "1",
                "GENTS_LINKER_CACHE_DIR": "/var/cache/linker",
            }
            result = test_env.build_isolated_env(base, isolated_home, platform="linux")

            for scrubbed in (
                "GENTS_P2P_TRANSPORT",
                "GENTS_HOME",
                "GENTS_MODEL",
                "GENTS_INFERENCE_URL",
                "GENTS_VOICE_LOG",
            ):
                self.assertNotIn(scrubbed, result)

            for kept in (
                "PATH",
                "GENTS_BUILD_GIT_SHA",
                "GENTS_CI_KEEP_TARGET_TREE",
                "GENTS_CORE_PACKS_DIR",
                "GENTS_LEAN_CONTRACT_FILE",
                "GENTS_TEST_BINARIES_PREBUILT",
                "GENTS_LINKER_CACHE_DIR",
            ):
                self.assertEqual(result.get(kept), base[kept])

    def test_preserve_override_allows_explicit_vars_and_strips_itself(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            base = {
                "HOME": tmp,
                "GENTS_P2P_TRANSPORT": "quic",
                "GENTS_VOICE_LOG": "/tmp/voice.log",
                "GENTS_TEST_ENV_PRESERVE": "GENTS_VOICE_LOG, ",
            }
            result = test_env.build_isolated_env(base, Path(tmp) / "iso", platform="linux")
            self.assertNotIn("GENTS_P2P_TRANSPORT", result)
            self.assertNotIn("GENTS_TEST_ENV_PRESERVE", result)
            self.assertEqual(result.get("GENTS_VOICE_LOG"), "/tmp/voice.log")

    def test_pins_toolchain_caches_before_redirecting_home_and_xdg(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            real_home = Path(tmp) / "real-home"
            (real_home / ".cache" / "gents-lean").mkdir(parents=True)
            (real_home / ".cache" / "sccache").mkdir(parents=True)
            (real_home / "go" / "pkg" / "mod").mkdir(parents=True)
            isolated_home = Path(tmp) / "isolated-home"

            base = {
                "HOME": str(real_home),
                "CARGO_HOME": "/custom/cargo",
                "XDG_CONFIG_HOME": str(real_home / ".config"),
                "XDG_DATA_HOME": str(real_home / ".local" / "share"),
                "XDG_CACHE_HOME": str(real_home / ".cache"),
                "XDG_STATE_HOME": str(real_home / ".local" / "state"),
            }
            result = test_env.build_isolated_env(base, isolated_home, platform="linux")

            # Pre-existing explicit CARGO_HOME is preserved.
            self.assertEqual(result["CARGO_HOME"], "/custom/cargo")
            # Unset toolchain homes are pinned to the real host home.
            self.assertEqual(result["RUSTUP_HOME"], str(real_home / ".rustup"))
            self.assertEqual(result["ELAN_HOME"], str(real_home / ".elan"))
            self.assertEqual(result["LEAN_CACHE_ROOT"], str(real_home / ".cache" / "gents-lean"))
            self.assertEqual(result["SCCACHE_DIR"], str(real_home / ".cache" / "sccache"))
            self.assertEqual(result["GOPATH"], str(real_home / "go"))
            self.assertEqual(result["GOMODCACHE"], str(real_home / "go" / "pkg" / "mod"))

            # HOME points to isolated_home, standard XDG subdirectories exist on disk,
            # and ambient XDG_* variables are scrubbed so subprocesses overriding HOME
            # resolve XDG paths relative to their own HOME on Linux.
            self.assertEqual(result["HOME"], str(isolated_home))
            for key in ("XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME"):
                self.assertNotIn(key, result)
            for rel in (".config", ".local/share", ".cache", ".local/state"):
                self.assertTrue((isolated_home / rel).is_dir(), f"expected {rel} under isolated_home")

    def test_macos_ephemeral_home_creates_library_dirs_and_pins_sccache(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            real_home = Path(tmp) / "real-home"
            (real_home / "Library" / "Caches" / "Mozilla.sccache").mkdir(parents=True)
            isolated_home = Path(tmp) / "isolated-home"
            result = test_env.build_isolated_env({"HOME": str(real_home)}, isolated_home, platform="darwin")

            self.assertEqual(
                result["SCCACHE_DIR"],
                str(real_home / "Library" / "Caches" / "Mozilla.sccache"),
            )
            self.assertTrue((isolated_home / "Library" / "Application Support").is_dir())
            self.assertTrue((isolated_home / "Library" / "Caches").is_dir())
            self.assertTrue((isolated_home / "Library" / "Preferences").is_dir())

    def test_cli_wrapper_scrubs_env_isolates_home_and_cleans_up(self) -> None:
        script = Path(__file__).resolve().with_name("test_env.py")
        probe = (
            "import json, os; "
            "print(json.dumps({"
            "'p2p': os.environ.get('GENTS_P2P_TRANSPORT'), "
            "'build_sha': os.environ.get('GENTS_BUILD_GIT_SHA'), "
            "'home': os.environ.get('HOME'), "
            "'xdg_data': os.environ.get('XDG_DATA_HOME'), "
            "'cargo_home': os.environ.get('CARGO_HOME')"
            "}))"
        )
        caller_env = dict(os.environ)
        caller_env["GENTS_P2P_TRANSPORT"] = "quic"
        caller_env["GENTS_BUILD_GIT_SHA"] = "ci"
        caller_env["XDG_DATA_HOME"] = "/host/leaked/xdg/data"
        proc = subprocess.run(
            [sys.executable, str(script), "--", sys.executable, "-c", probe],
            env=caller_env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        observed = json.loads(proc.stdout)
        self.assertIsNone(observed["p2p"])
        self.assertEqual(observed["build_sha"], "ci")
        self.assertNotEqual(observed["home"], caller_env.get("HOME"))
        self.assertIsNone(observed["xdg_data"])
        self.assertTrue(bool(observed["cargo_home"]))
        # The ephemeral temp directory must be removed after the child exits.
        self.assertFalse(Path(observed["home"]).exists())


if __name__ == "__main__":
    unittest.main()

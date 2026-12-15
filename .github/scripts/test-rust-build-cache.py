#!/usr/bin/env python3
"""Tests for setup-rust-build-cache.sh and show-sccache-stats.sh in sccache and kache modes."""

import os
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
SETUP_SCRIPT = SCRIPTS_DIR / "setup-rust-build-cache.sh"
STATS_SCRIPT = SCRIPTS_DIR / "show-sccache-stats.sh"
DIRECT_WRAPPER = SCRIPTS_DIR / "rustc-direct.sh"

STUB_BUILD_SPACE = """#!/usr/bin/env python3
import sys
if "--limits" in sys.argv:
    print("60 150")
"""


def write_executable(path: Path, content: str) -> Path:
    path.write_text(content)
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


def parse_github_env(path: Path) -> dict[str, str]:
    values: dict[str, str] = {}
    if not path.exists():
        return values
    for line in path.read_text().splitlines():
        if "=" in line:
            key, value = line.split("=", 1)
            values[key] = value
    return values


class RustBuildCacheTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.bin_dir = self.root / "bin"
        self.bin_dir.mkdir()
        self.home = self.root / "home"
        self.home.mkdir()
        self.runner_temp = self.root / "runner-temp"
        self.runner_temp.mkdir()
        self.workspace = self.root / "workspace"
        (self.workspace / ".github" / "scripts").mkdir(parents=True)
        shutil.copy2(DIRECT_WRAPPER, self.workspace / ".github" / "scripts" / "rustc-direct.sh")
        self.script_dir = self.root / "scripts"
        self.script_dir.mkdir()
        shutil.copy2(SETUP_SCRIPT, self.script_dir / "setup-rust-build-cache.sh")
        write_executable(self.script_dir / "ensure-rust-build-space.py", STUB_BUILD_SPACE)
        self.github_env = self.root / "github_env"
        self.github_env.write_text("")
        self.calls_log = self.root / "calls.log"
        self.calls_log.write_text("")

    def install_fake_uname(self, system: str):
        write_executable(
            self.bin_dir / "uname",
            f"#!/bin/sh\nif [ \"$1\" = \"-s\" ]; then echo {system}; else /usr/bin/uname \"$@\"; fi\n",
        )

    def install_fake_kache(self, *, version_exit: int = 0, version_output: str = "kache 2.5.1"):
        return write_executable(
            self.bin_dir / "kache",
            f"""#!/bin/sh
echo "kache $*" >> "{self.calls_log}"
if [ "$1" = "--version" ]; then
  printf '%s\\n' "{version_output}"
  exit {version_exit}
fi
if [ "$1" = "stats" ]; then
  echo "kache stats output"
  exit 0
fi
exit 0
""",
        )

    def install_fake_sccache_linux(self):
        sccache_bin = write_executable(
            self.bin_dir / "sccache",
            f"""#!/bin/sh
echo "sccache $*" >> "{self.calls_log}"
if [ "$1" = "--version" ]; then
  echo "sccache 0.10.0"
  exit 0
fi
if [ "$1" = "--show-stats" ]; then
  echo "Compile requests                      0"
  exit 0
fi
exit 0
""",
        )
        socket_path = self.root / "sccache.sock"
        sccache_dir = self.home / ".cache" / "sccache"
        write_executable(
            self.bin_dir / "systemctl",
            f"""#!/bin/sh
echo "systemctl $*" >> "{self.calls_log}"
case "$1" in
  cat|is-active) exit 0 ;;
  show)
    case "$*" in
      *ExecStart*) echo "{{ path={sccache_bin} ; argv[]={sccache_bin} ; }}" ;;
      *Environment*) echo "SCCACHE_SERVER_UDS={socket_path} SCCACHE_DIR={sccache_dir}" ;;
    esac
    exit 0
    ;;
esac
exit 0
""",
        )
        return sccache_bin, socket_path

    def base_env(self, **overrides: str | None) -> dict[str, str]:
        env = {
            "PATH": f"{self.bin_dir}{os.pathsep}/usr/bin{os.pathsep}/bin",
            "HOME": str(self.home),
            "CARGO_BUILD_JOBS": "4",
            "RUNNER_TEMP": str(self.runner_temp),
            "RUNNER_NAME": "test-runner-1",
            "RUNNER_WORKSPACE": str(self.root / "runner" / "_work" / "gents"),
            "GITHUB_WORKSPACE": str(self.workspace),
            "GITHUB_ENV": str(self.github_env),
            "GENTS_CI_KEEP_TARGET_TREE": "true",
            "RUSTC_WRAPPER": "sccache",
            "SCCACHE_DIR": str(self.home / ".cache" / "sccache"),
        }
        for key, value in overrides.items():
            if value is None:
                env.pop(key, None)
            else:
                env[key] = value
        return env

    def run_setup(self, **env_overrides: str | None):
        self.github_env.write_text("")
        self.calls_log.write_text("")
        result = subprocess.run(
            ["bash", str(self.script_dir / "setup-rust-build-cache.sh")],
            env=self.base_env(**env_overrides),
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        return result, parse_github_env(self.github_env), self.calls_log.read_text().splitlines()

    def test_default_sccache_mode_is_unchanged_even_when_kache_is_installed(self):
        self.install_fake_uname("Linux")
        self.install_fake_kache()
        sccache_bin, socket_path = self.install_fake_sccache_linux()

        for value in (None, "sccache"):
            with self.subTest(GENTS_CI_COMPILER_CACHE=value):
                result, gh_env, calls = self.run_setup(GENTS_CI_COMPILER_CACHE=value)
                self.assertEqual(result.returncode, 0, result.stdout)
                self.assertEqual(gh_env["RUSTC_WRAPPER"], str(sccache_bin))
                self.assertEqual(gh_env["SCCACHE_SERVER_UDS"], str(socket_path))
                self.assertFalse(any(key.startswith("KACHE_") for key in gh_env), gh_env)
                self.assertFalse(any(call.startswith("kache ") for call in calls), calls)

    def test_kache_opt_in_configures_wrapper_and_safe_defaults(self):
        self.install_fake_uname("Linux")
        kache_bin = self.install_fake_kache()
        self.install_fake_sccache_linux()

        result, gh_env, calls = self.run_setup(GENTS_CI_COMPILER_CACHE="kache")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(gh_env["RUSTC_WRAPPER"], str(kache_bin))
        self.assertEqual(gh_env["KACHE_ADAPTIVE_INCREMENTAL"], "0")
        self.assertEqual(gh_env["KACHE_PREFETCH_ENABLED"], "0")
        self.assertEqual(gh_env["KACHE_BUILD_SCRIPT_OMIT_CHECKOUT_MTIME"], "1")
        self.assertFalse(any(key.startswith("SCCACHE_") for key in gh_env), gh_env)
        self.assertEqual(calls, ["kache --version"])

    def test_kache_opt_in_honors_host_overrides(self):
        self.install_fake_uname("Linux")
        kache_bin = self.install_fake_kache()
        cache_dir = self.root / "kache-store"
        runtime_dir = self.root / "kache-runtime"
        socket_path = self.root / "kache.sock"

        result, gh_env, _ = self.run_setup(
            GENTS_CI_COMPILER_CACHE="kache",
            KACHE_ADAPTIVE_INCREMENTAL="1",
            KACHE_PREFETCH_ENABLED="1",
            KACHE_BUILD_SCRIPT_OMIT_CHECKOUT_MTIME="0",
            KACHE_CACHE_DIR=str(cache_dir),
            KACHE_RUNTIME_DIR=str(runtime_dir),
            KACHE_SOCKET_PATH=str(socket_path),
            KACHE_TRUST_DOMAIN="github.gents-ai.gents",
        )
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertTrue(cache_dir.is_dir())
        self.assertEqual(gh_env["RUSTC_WRAPPER"], str(kache_bin))
        self.assertEqual(gh_env["KACHE_ADAPTIVE_INCREMENTAL"], "1")
        self.assertEqual(gh_env["KACHE_PREFETCH_ENABLED"], "1")
        self.assertEqual(gh_env["KACHE_BUILD_SCRIPT_OMIT_CHECKOUT_MTIME"], "0")
        self.assertEqual(gh_env["KACHE_CACHE_DIR"], str(cache_dir))
        self.assertEqual(gh_env["KACHE_RUNTIME_DIR"], str(runtime_dir))
        self.assertEqual(gh_env["KACHE_SOCKET_PATH"], str(socket_path))
        self.assertEqual(gh_env["KACHE_TRUST_DOMAIN"], "github.gents-ai.gents")

    def test_kache_is_disabled_on_untrusted_refs(self):
        self.install_fake_uname("Linux")
        self.install_fake_kache()
        self.install_fake_sccache_linux()

        for keep_tree in ("false", None):
            with self.subTest(GENTS_CI_KEEP_TARGET_TREE=keep_tree):
                result, gh_env, calls = self.run_setup(
                    GENTS_CI_COMPILER_CACHE="kache",
                    GENTS_CI_KEEP_TARGET_TREE=keep_tree,
                    KACHE_CACHE_DIR=str(self.root / "shared-kache"),
                    KACHE_TRUST_DOMAIN="github.gents-ai.gents",
                )
                self.assertEqual(result.returncode, 0, result.stdout)
                self.assertIn("::notice title=kache disabled for untrusted ref::", result.stdout)
                self.assertTrue(gh_env["RUSTC_WRAPPER"].endswith("/rustc-direct.sh"), gh_env)
                self.assertEqual(gh_env["KACHE_DISABLED"], "1")
                self.assertNotIn("KACHE_CACHE_DIR", gh_env)
                self.assertNotIn("KACHE_TRUST_DOMAIN", gh_env)
                self.assertEqual(calls, [])

    def test_kache_falls_back_to_sccache_when_binary_is_missing(self):
        self.install_fake_uname("Linux")
        sccache_bin, socket_path = self.install_fake_sccache_linux()

        result, gh_env, calls = self.run_setup(GENTS_CI_COMPILER_CACHE="kache")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("::warning title=kache unavailable; falling back to sccache::", result.stdout)
        self.assertEqual(gh_env["RUSTC_WRAPPER"], str(sccache_bin))
        self.assertEqual(gh_env["SCCACHE_SERVER_UDS"], str(socket_path))
        self.assertFalse(any(key.startswith("KACHE_") for key in gh_env), gh_env)
        self.assertTrue(any(call.startswith("sccache ") for call in calls), calls)

    def test_kache_falls_back_to_sccache_when_engine_check_fails(self):
        self.install_fake_uname("Linux")
        self.install_fake_kache(
            version_exit=1,
            version_output="Kache frontend and engine releases differ",
        )
        sccache_bin, _ = self.install_fake_sccache_linux()

        result, gh_env, calls = self.run_setup(GENTS_CI_COMPILER_CACHE="kache")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("::warning title=kache unavailable; falling back to sccache::", result.stdout)
        self.assertIn("Kache frontend and engine releases differ", result.stdout)
        self.assertEqual(gh_env["RUSTC_WRAPPER"], str(sccache_bin))
        self.assertFalse(any(key.startswith("KACHE_") for key in gh_env), gh_env)
        self.assertIn("kache --version", calls)
        self.assertTrue(any(call.startswith("sccache ") for call in calls), calls)

    def test_explicit_empty_rustc_wrapper_stays_direct_even_with_kache_opted_in(self):
        self.install_fake_uname("Linux")
        self.install_fake_kache()
        self.install_fake_sccache_linux()

        result, gh_env, calls = self.run_setup(
            GENTS_CI_COMPILER_CACHE="kache",
            RUSTC_WRAPPER="",
        )
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertTrue(gh_env["RUSTC_WRAPPER"].endswith("/rustc-direct.sh"), gh_env)
        self.assertEqual(calls, [])

    def test_unknown_compiler_cache_warns_and_falls_back_to_sccache(self):
        self.install_fake_uname("Linux")
        sccache_bin, _ = self.install_fake_sccache_linux()

        result, gh_env, _ = self.run_setup(GENTS_CI_COMPILER_CACHE="mystery-cache")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("::warning title=Unknown compiler cache::", result.stdout)
        self.assertEqual(gh_env["RUSTC_WRAPPER"], str(sccache_bin))

    def run_stats(self, **env_overrides: str | None):
        self.calls_log.write_text("")
        env = {
            "PATH": f"{self.bin_dir}{os.pathsep}/usr/bin{os.pathsep}/bin",
            "HOME": str(self.home),
        }
        for key, value in env_overrides.items():
            if value is not None:
                env[key] = value
        result = subprocess.run(
            ["bash", str(STATS_SCRIPT)],
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        return result, self.calls_log.read_text().splitlines()

    def test_show_stats_dispatches_to_kache_when_rustc_wrapper_is_kache(self):
        kache_bin = self.install_fake_kache()
        self.install_fake_sccache_linux()
        error_log = self.root / "sccache-error.log"
        error_log.write_text("should not be printed")

        for wrapper in (str(kache_bin), "kache"):
            with self.subTest(RUSTC_WRAPPER=wrapper):
                result, calls = self.run_stats(
                    RUSTC_WRAPPER=wrapper,
                    SCCACHE_ERROR_LOG=str(error_log),
                )
                self.assertEqual(result.returncode, 0, result.stdout)
                self.assertIn("kache stats output", result.stdout)
                self.assertNotIn("should not be printed", result.stdout)
                self.assertEqual(calls, ["kache stats"])

    def test_show_stats_dispatches_to_sccache_on_default_and_fallback(self):
        self.install_fake_kache()
        sccache_bin, _ = self.install_fake_sccache_linux()
        error_log = self.root / "sccache-error.log"
        error_log.write_text("sample sccache error")

        for compiler_cache in (None, "sccache", "kache"):
            with self.subTest(GENTS_CI_COMPILER_CACHE=compiler_cache):
                result, calls = self.run_stats(
                    GENTS_CI_COMPILER_CACHE=compiler_cache,
                    RUSTC_WRAPPER=str(sccache_bin),
                    SCCACHE_ERROR_LOG=str(error_log),
                )
                self.assertEqual(result.returncode, 0, result.stdout)
                self.assertIn("Compile requests", result.stdout)
                self.assertIn("sample sccache error", result.stdout)
                self.assertEqual(calls, ["sccache --show-stats"])

    def test_show_stats_handles_direct_wrapper_on_kache_host_without_touching_caches(self):
        self.install_fake_kache()
        self.install_fake_sccache_linux()

        result, calls = self.run_stats(
            GENTS_CI_COMPILER_CACHE="kache",
            RUSTC_WRAPPER=str(self.root / "rustc-direct.sh"),
        )
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("Compiler cache disabled for this job", result.stdout)
        self.assertEqual(calls, [])


if __name__ == "__main__":
    unittest.main()

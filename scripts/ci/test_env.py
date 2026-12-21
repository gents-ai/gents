#!/usr/bin/env python3
"""Hermetic test environment isolation for Rust test suites.

Prevents developer shell configuration and live host state from leaking into
unit and integration tests:
  - Scrubs ambient ``GENTS_*`` environment variables except an explicit
    allowlist of build-script, linker-cache, and CI harness controls.
  - Pins toolchain and compiler cache locations (``CARGO_HOME``,
    ``RUSTUP_HOME``, ``ELAN_HOME``, ``SCCACHE_DIR``, ``LEAN_CACHE_ROOT``,
    ``GOPATH``, ``GOCACHE``, ``GOMODCACHE``) from the real host home before
    redirecting ``HOME`` and scrubbing ``XDG_*``.
  - Redirects ``HOME`` to a fresh per-invocation temporary directory (pre-creating
    standard XDG/macOS subdirectories) and unsets ``XDG_CONFIG_HOME``,
    ``XDG_DATA_HOME``, ``XDG_CACHE_HOME``, and ``XDG_STATE_HOME`` so top-level
    tests resolve into the ephemeral ``HOME`` while child processes that
    override ``HOME`` stay isolated on Linux as well as macOS.

Can be imported by ``scripts/ci/gate.py`` via ``hermetic_test_env()`` or run
as a CLI wrapper:

    python3 scripts/ci/test_env.py -- cargo test -p gents-host
"""

from __future__ import annotations

import contextlib
import os
import signal
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Iterator, Mapping

# Build-script, linker-cache, and CI harness GENTS_* variables that must
# survive into test invocations. Everything else starting with GENTS_ is
# treated as runtime/operator configuration and stripped.
ALLOWED_GENTS_EXACT: frozenset[str] = frozenset(
    {
        "GENTS_CORE_PACKS_DIR",
        "GENTS_ENABLE_CORE_PACKS",
        "GENTS_LEAN_CONTRACT_FILE",
        "GENTS_LINKER_CACHE_DIR",
        "GENTS_NATIVE_TEST_BIN_DIR",
        "GENTS_REQUIRE_CORE_PACKS",
        "GENTS_SKIP_CALLBACK_WASM_BUILD",
        "GENTS_SKIP_CARGO_PROBE",
        "GENTS_SKIP_TAURI_XCODE_SCRIPT",
        "GENTS_STARTER_BUNDLE_MANIFEST",
        "GENTS_TEST_BINARIES_PREBUILT",
    }
)

ALLOWED_GENTS_PREFIXES: tuple[str, ...] = (
    "GENTS_BUILD_",
    "GENTS_CI_",
)

# Optional comma-separated list of additional GENTS_* variable names to
# preserve for targeted local debugging; stripped from the child environment.
PRESERVE_OVERRIDE_VAR = "GENTS_TEST_ENV_PRESERVE"

# Scrubbed (unset) rather than exported so Linux processes resolve XDG paths
# relative to HOME; tests that spawn child processes with a custom HOME then
# isolate XDG paths automatically instead of inheriting a shared XDG_DATA_HOME.
SCRUBBED_XDG_VARS: tuple[str, ...] = (
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
)


def is_allowed_gents_var(name: str, extra_preserve: frozenset[str] = frozenset()) -> bool:
    """Return True if a GENTS_* variable is allowlisted for hermetic tests."""
    if not name.startswith("GENTS_"):
        return True
    if name in ALLOWED_GENTS_EXACT or name in extra_preserve:
        return True
    return any(name.startswith(prefix) for prefix in ALLOWED_GENTS_PREFIXES)


def _parse_preserve_override(raw: str | None) -> frozenset[str]:
    if not raw:
        return frozenset()
    return frozenset(item.strip() for item in raw.split(",") if item.strip())


def _pin_toolchain_caches(env: dict[str, str], real_home: Path, platform: str) -> None:
    """Pin Cargo, Rustup, Lean, Go, and sccache paths to the real host home."""
    real_xdg_cache = Path(env.get("XDG_CACHE_HOME") or (real_home / ".cache"))

    # Always pin core Rust/Lean toolchain homes so redirecting HOME never
    # forces re-downloads into an ephemeral directory.
    env.setdefault("CARGO_HOME", str(real_home / ".cargo"))
    env.setdefault("RUSTUP_HOME", str(real_home / ".rustup"))
    env.setdefault("ELAN_HOME", str(real_home / ".elan"))

    # Pin optional caches when they already exist on the host so warm caches
    # remain usable without creating new directories under the real home.
    optional_paths: list[tuple[str, Path]] = [
        ("LEAN_CACHE_ROOT", real_home / ".cache" / "gents-lean"),
    ]
    if not env.get("GOPATH"):
        optional_paths.append(("GOPATH", real_home / "go"))
        optional_paths.append(("GOMODCACHE", real_home / "go" / "pkg" / "mod"))
    if platform == "darwin":
        optional_paths.append(("SCCACHE_DIR", real_home / "Library" / "Caches" / "Mozilla.sccache"))
        optional_paths.append(("GOCACHE", real_home / "Library" / "Caches" / "go-build"))
    else:
        optional_paths.append(("SCCACHE_DIR", real_xdg_cache / "sccache"))
        optional_paths.append(("GOCACHE", real_xdg_cache / "go-build"))

    for key, candidate in optional_paths:
        if not env.get(key) and candidate.exists():
            env[key] = str(candidate)


def _prepare_ephemeral_home(home_dir: Path, platform: str) -> dict[str, str]:
    """Create standard XDG/platform directories beneath an ephemeral HOME."""
    xdg_config = home_dir / ".config"
    xdg_data = home_dir / ".local" / "share"
    xdg_cache = home_dir / ".cache"
    xdg_state = home_dir / ".local" / "state"
    dirs_to_create = [home_dir, xdg_config, xdg_data, xdg_cache, xdg_state]
    if platform == "darwin":
        dirs_to_create.extend(
            [
                home_dir / "Library" / "Application Support",
                home_dir / "Library" / "Caches",
                home_dir / "Library" / "Preferences",
            ]
        )
    for directory in dirs_to_create:
        directory.mkdir(parents=True, exist_ok=True)
    return {
        "HOME": str(home_dir),
    }


def build_isolated_env(
    base_env: Mapping[str, str],
    isolated_home: Path,
    *,
    platform: str | None = None,
) -> dict[str, str]:
    """Return a scrubbed copy of ``base_env`` isolated to ``isolated_home``."""
    target_platform = platform or sys.platform
    extra_preserve = _parse_preserve_override(base_env.get(PRESERVE_OVERRIDE_VAR))
    env = {
        key: value
        for key, value in base_env.items()
        if key != PRESERVE_OVERRIDE_VAR and is_allowed_gents_var(key, extra_preserve)
    }

    real_home_raw = base_env.get("HOME")
    if real_home_raw:
        _pin_toolchain_caches(env, Path(real_home_raw), target_platform)

    for xdg_var in SCRUBBED_XDG_VARS:
        env.pop(xdg_var, None)

    env.update(_prepare_ephemeral_home(isolated_home, target_platform))
    return env


@contextlib.contextmanager
def hermetic_test_env(
    base_env: Mapping[str, str] | None = None,
    *,
    platform: str | None = None,
) -> Iterator[dict[str, str]]:
    """Context manager yielding a scrubbed, HOME/XDG-isolated test environment."""
    source = os.environ if base_env is None else base_env
    with tempfile.TemporaryDirectory(
        prefix="gents-test-home-",
        ignore_cleanup_errors=True,
    ) as scratch:
        home_dir = Path(scratch) / "home"
        yield build_isolated_env(source, home_dir, platform=platform)


def _parse_cli_args(argv: list[str]) -> list[str]:
    if argv and argv[0] == "--":
        argv = argv[1:]
    if not argv:
        raise SystemExit("usage: test_env.py -- <command> [args...]")
    return argv


def main(argv: list[str] | None = None) -> int:
    command = _parse_cli_args(list(sys.argv[1:] if argv is None else argv))
    with hermetic_test_env() as env:
        use_process_group = os.name == "posix"
        process: subprocess.Popen[bytes] | None = None
        pending_signals: list[int] = []

        def _forward_signal(signum: int, _frame: object) -> None:
            if process is None:
                pending_signals.append(signum)
                return
            if process.poll() is None:
                try:
                    if use_process_group:
                        os.killpg(process.pid, signum)
                    else:
                        process.send_signal(signum)
                except ProcessLookupError:
                    pass

        forwarded = [signal.SIGINT, signal.SIGTERM]
        if use_process_group:
            for sig_name in ("SIGHUP", "SIGQUIT"):
                sig = getattr(signal, sig_name, None)
                if sig is not None:
                    forwarded.append(sig)
        previous = {sig: signal.signal(sig, _forward_signal) for sig in forwarded}
        try:
            process = subprocess.Popen(command, env=env, start_new_session=use_process_group)
            for sig in pending_signals:
                _forward_signal(sig, None)
            rc = process.wait()
            return 128 + (-rc) if rc < 0 else rc
        finally:
            for sig, handler in previous.items():
                signal.signal(sig, handler)


if __name__ == "__main__":
    raise SystemExit(main())

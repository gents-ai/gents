#!/usr/bin/env python3
"""Fast (<5s) runner health pre-flight check before heavy CI setup and builds.

Verifies that a self-hosted (or hosted) runner has:
  1. Required Linux native system libraries (from scripts/ci/gate.py's
     LINUX_SYSTEM_LIBRARIES via pkg-config) so missing apt packages fail in
     seconds instead of after Rust/Lean toolchain setup and compilation.
  2. Minimum free disk space on the workspace (and RUNNER_TEMP, if on a
     separate filesystem).
  3. Minimum total RAM (and on Linux, minimum MemAvailable) so starved hosts
     are surfaced immediately instead of dropping offline mid-build.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import os
from pathlib import Path
import platform
import shutil
import socket
import subprocess
import sys

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from gate import LINUX_SYSTEM_LIBRARIES  # noqa: E402

GIB = 1024 ** 3
DEFAULT_MIN_FREE_GIB = 10.0
DEFAULT_MIN_TOTAL_RAM_GIB = 4.0
DEFAULT_MIN_AVAIL_RAM_GIB = 2.0
PROVISIONING_HINT = (
    "install them on every host of the runner's role "
    "(amygdala infra/services/github-runners/provision-ghrunner-root.sh)"
)


@dataclass(frozen=True)
class PreflightResult:
    host: str
    os_name: str
    role: str
    disk_free_gib: float
    ram_total_gib: float | None
    ram_avail_gib: float | None
    linux_libs_status: str
    failures: tuple[str, ...]

    @property
    def ok(self) -> bool:
        return not self.failures


def _env_float(name: str, default: float) -> float:
    raw = os.environ.get(name, "").strip()
    if not raw:
        return default
    try:
        value = float(raw)
    except ValueError as exc:
        raise ValueError(f"{name}={raw!r} is not a valid number") from exc
    if value < 0:
        raise ValueError(f"{name}={raw!r} must be >= 0")
    return value


def check_linux_system_libraries(
    *,
    which_fn=shutil.which,
    run_fn=subprocess.run,
) -> list[str]:
    """Return failure messages for missing pkg-config or Linux system libraries."""
    if not which_fn("pkg-config"):
        packages = " ".join(dict.fromkeys(LINUX_SYSTEM_LIBRARIES.values()))
        return [
            f"pkg-config is not installed on this Linux runner (required to verify "
            f"system packages: {packages}); {PROVISIONING_HINT}"
        ]

    modules = list(LINUX_SYSTEM_LIBRARIES.keys())
    fast = run_fn(
        ["pkg-config", "--exists", *modules],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    if fast.returncode == 0:
        return []

    missing_packages: list[str] = []
    missing_modules: list[str] = []
    for module, package in LINUX_SYSTEM_LIBRARIES.items():
        probe = run_fn(
            ["pkg-config", "--exists", module],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        if probe.returncode != 0:
            missing_modules.append(module)
            if package not in missing_packages:
                missing_packages.append(package)

    if not missing_packages:
        return []
    return [
        f"this runner lacks the system packages {' '.join(missing_packages)} "
        f"(missing pkg-config modules: {', '.join(missing_modules)}); {PROVISIONING_HINT}"
    ]


def read_linux_meminfo(meminfo_path: Path = Path("/proc/meminfo")) -> tuple[float | None, float | None]:
    """Return (total_gib, available_gib) from /proc/meminfo."""
    try:
        text = meminfo_path.read_text(encoding="utf-8")
    except OSError:
        return None, None

    values_kib: dict[str, int] = {}
    for line in text.splitlines():
        if ":" not in line:
            continue
        key, rest = line.split(":", 1)
        parts = rest.strip().split()
        if parts and parts[0].isdigit():
            values_kib[key.strip()] = int(parts[0])

    total = values_kib.get("MemTotal")
    avail = values_kib.get("MemAvailable")
    total_gib = (total * 1024) / GIB if total is not None else None
    avail_gib = (avail * 1024) / GIB if avail is not None else None
    return total_gib, avail_gib


def read_macos_total_ram_gib(*, run_fn=subprocess.run) -> float | None:
    """Return total RAM in GiB on macOS via sysctl."""
    try:
        completed = run_fn(
            ["sysctl", "-n", "hw.memsize"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            check=False,
        )
    except OSError:
        return None
    if completed.returncode != 0:
        return None
    raw = (completed.stdout or "").strip()
    if not raw.isdigit():
        return None
    return int(raw) / GIB


def check_disk_paths(
    paths: list[Path],
    min_free_gib: float,
    *,
    disk_usage_fn=shutil.disk_usage,
) -> tuple[float, list[str]]:
    """Check free disk space on each unique filesystem in paths."""
    failures: list[str] = []
    seen_devs: set[int] = set()
    lowest_free_gib: float | None = None

    for path in paths:
        target = path
        while not target.exists() and target != target.parent:
            target = target.parent
        try:
            dev = target.stat().st_dev
        except OSError:
            dev = -1
        if dev != -1 and dev in seen_devs:
            continue
        if dev != -1:
            seen_devs.add(dev)

        usage = disk_usage_fn(target)
        free_gib = usage.free / GIB
        if lowest_free_gib is None or free_gib < lowest_free_gib:
            lowest_free_gib = free_gib
        if min_free_gib > 0 and free_gib < min_free_gib:
            failures.append(
                f"low disk space on {target}: {free_gib:.1f} GiB free "
                f"(minimum required: {min_free_gib:.1f} GiB)"
            )

    return (lowest_free_gib if lowest_free_gib is not None else 0.0), failures


def run_preflight(
    *,
    workspace: Path,
    min_free_gib: float,
    min_total_ram_gib: float,
    min_avail_ram_gib: float,
    os_name: str | None = None,
    host: str | None = None,
    role: str | None = None,
    runner_temp: str | None = None,
    which_fn=shutil.which,
    run_fn=subprocess.run,
    disk_usage_fn=shutil.disk_usage,
    meminfo_path: Path = Path("/proc/meminfo"),
) -> PreflightResult:
    resolved_os = os_name or platform.system()
    resolved_host = host or os.environ.get("RUNNER_NAME") or socket.gethostname()
    resolved_role = role if role is not None else os.environ.get("GENTS_CI_RUNNER_ROLE", "")
    failures: list[str] = []

    if resolved_os == "Linux":
        lib_failures = check_linux_system_libraries(which_fn=which_fn, run_fn=run_fn)
        failures.extend(lib_failures)
        linux_libs_status = "ok" if not lib_failures else "missing"
    else:
        linux_libs_status = "skipped"

    disk_paths = [workspace]
    temp_dir = runner_temp if runner_temp is not None else os.environ.get("RUNNER_TEMP", "")
    if temp_dir:
        disk_paths.append(Path(temp_dir))
    disk_free_gib, disk_failures = check_disk_paths(
        disk_paths, min_free_gib, disk_usage_fn=disk_usage_fn
    )
    failures.extend(disk_failures)

    ram_total_gib: float | None = None
    ram_avail_gib: float | None = None
    if resolved_os == "Linux":
        ram_total_gib, ram_avail_gib = read_linux_meminfo(meminfo_path)
    elif resolved_os == "Darwin":
        ram_total_gib = read_macos_total_ram_gib(run_fn=run_fn)

    if min_total_ram_gib > 0 and ram_total_gib is not None and ram_total_gib < min_total_ram_gib:
        failures.append(
            f"insufficient host RAM: {ram_total_gib:.1f} GiB total "
            f"(minimum required: {min_total_ram_gib:.1f} GiB)"
        )
    if (
        resolved_os == "Linux"
        and min_avail_ram_gib > 0
        and ram_avail_gib is not None
        and ram_avail_gib < min_avail_ram_gib
    ):
        failures.append(
            f"low available memory on Linux runner: {ram_avail_gib:.1f} GiB MemAvailable "
            f"(minimum required: {min_avail_ram_gib:.1f} GiB)"
        )

    return PreflightResult(
        host=resolved_host,
        os_name=resolved_os,
        role=resolved_role,
        disk_free_gib=disk_free_gib,
        ram_total_gib=ram_total_gib,
        ram_avail_gib=ram_avail_gib,
        linux_libs_status=linux_libs_status,
        failures=tuple(failures),
    )


def format_summary_line(result: PreflightResult) -> str:
    status = "ok" if result.ok else "FAILED"
    parts = [
        f"runner-preflight: {status}",
        f"host={result.host}",
        f"os={result.os_name}",
    ]
    if result.role:
        parts.append(f"role={result.role}")
    parts.append(f"disk_free={result.disk_free_gib:.1f}GiB")
    if result.ram_total_gib is not None:
        parts.append(f"ram_total={result.ram_total_gib:.1f}GiB")
    if result.ram_avail_gib is not None:
        parts.append(f"ram_avail={result.ram_avail_gib:.1f}GiB")
    parts.append(f"linux_libs={result.linux_libs_status}")
    return " ".join(parts)


def emit_failure_reports(
    result: PreflightResult,
    *,
    github_actions: bool,
    step_summary_path: str | None,
) -> None:
    for failure in result.failures:
        sys.stderr.write(f"runner-preflight: ERROR: {failure}\n")
        if github_actions:
            sys.stdout.write(
                f"::error title=Runner pre-flight failed on {result.host}::{failure}\n"
            )

    if step_summary_path:
        role_note = f" (role `{result.role}`)" if result.role else ""
        lines = [
            f"### Runner pre-flight failed on `{result.host}`{role_note}",
            "",
            f"- Host telemetry: `{format_summary_line(result)}`",
            *[f"- {failure}" for failure in result.failures],
            "",
        ]
        try:
            with open(step_summary_path, "a", encoding="utf-8") as handle:
                handle.write("\n".join(lines))
        except OSError as exc:
            sys.stderr.write(f"runner-preflight: warning: could not write step summary: {exc}\n")


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Fast CI runner pre-flight check (Linux system packages, disk, RAM)."
    )
    parser.add_argument(
        "--workspace",
        type=Path,
        default=Path.cwd(),
        help="Workspace directory whose filesystem free space is checked (default: cwd).",
    )
    parser.add_argument(
        "--min-free-gib",
        type=float,
        default=_env_float("GENTS_PREFLIGHT_MIN_FREE_GIB", DEFAULT_MIN_FREE_GIB),
        help="Minimum required free disk space in GiB (0 disables).",
    )
    parser.add_argument(
        "--min-total-ram-gib",
        type=float,
        default=_env_float("GENTS_PREFLIGHT_MIN_TOTAL_RAM_GIB", DEFAULT_MIN_TOTAL_RAM_GIB),
        help="Minimum required total host RAM in GiB (0 disables).",
    )
    parser.add_argument(
        "--min-avail-ram-gib",
        type=float,
        default=_env_float("GENTS_PREFLIGHT_MIN_AVAIL_RAM_GIB", DEFAULT_MIN_AVAIL_RAM_GIB),
        help="Minimum required Linux MemAvailable in GiB (0 disables).",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    try:
        args = parse_args(sys.argv[1:] if argv is None else argv)
    except ValueError as exc:
        sys.stderr.write(f"runner-preflight: invalid configuration: {exc}\n")
        return 2

    result = run_preflight(
        workspace=args.workspace,
        min_free_gib=args.min_free_gib,
        min_total_ram_gib=args.min_total_ram_gib,
        min_avail_ram_gib=args.min_avail_ram_gib,
    )
    sys.stdout.write(f"{format_summary_line(result)}\n")
    if not result.ok:
        emit_failure_reports(
            result,
            github_actions=os.environ.get("GITHUB_ACTIONS") == "true",
            step_summary_path=os.environ.get("GITHUB_STEP_SUMMARY") or None,
        )
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

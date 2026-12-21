#!/usr/bin/env python3
"""Repo-wide mechanical linter for tracked shell (*.sh) and Python (*.py) scripts.

Replaces hardcoded script lists in CI so newly added scripts are checked automatically:
  1. Syntax check (`sh -n` or `bash -n` based on shebang) for every tracked `*.sh`.
  2. `shellcheck` (with `-s sh` for POSIX `/bin/sh` scripts) for every tracked `*.sh`.
  3. Masked process-substitution guard (`shellcheck -o check-extra-masked-returns`,
     flagging SC2312 on lines containing `<(` or `>(` so `set -euo pipefail` scripts
     cannot silently swallow producer exit codes).
  4. `python3 -m py_compile` for every tracked `*.py`.
  5. `ruff check --no-cache --select <correctness-rules>` across all tracked `*.py`
     (required in CI via `--require-ruff`; optional with warning when run locally
     without `ruff` installed).
"""

from __future__ import annotations

import argparse
import json
import py_compile
import shutil
import subprocess
import sys
from pathlib import Path

RUFF_CORRECTNESS_RULES = (
    "F821,F822,F823,"
    "F601,F631,F632,F633,F811,"
    "E711,E712,E713,E714,E721,E722,"
    "B006,B015,B018,B023,B033"
)


def git_ls_files(repo_root: Path, pattern: str) -> list[str]:
    proc = subprocess.run(
        ["git", "-C", str(repo_root), "ls-files", pattern],
        capture_output=True,
        text=True,
        check=True,
    )
    return sorted(line for line in proc.stdout.splitlines() if line.strip())


def detect_shell_dialect(script_path: Path) -> str:
    try:
        first_line = script_path.read_text(encoding="utf-8", errors="replace").splitlines()[0].strip()
    except (OSError, IndexError):
        return "bash"
    if first_line.startswith("#!"):
        shebang = first_line[2:].strip()
        tokens = shebang.split()
        if tokens:
            interp = Path(tokens[0]).name
            if interp == "env" and len(tokens) >= 2:
                interp = Path(tokens[1]).name
            if interp == "sh":
                return "sh"
    return "bash"


def check_shell_scripts(
    repo_root: Path,
    rel_paths: list[str],
    shellcheck_bin: str | None,
    require_shellcheck: bool,
) -> list[str]:
    errors: list[str] = []

    for rel in rel_paths:
        full = repo_root / rel
        dialect = detect_shell_dialect(full)
        syn = subprocess.run([dialect, "-n", str(full)], capture_output=True, text=True)
        if syn.returncode != 0:
            errors.append(f"[syntax:{dialect}] {rel}: {syn.stderr.strip()}")

    if not shellcheck_bin:
        msg = "shellcheck is not installed; install shellcheck to run full shell lint."
        if require_shellcheck:
            errors.append(msg)
        else:
            print(f"warning: {msg}", file=sys.stderr)
        return errors

    for rel in rel_paths:
        full = repo_root / rel
        dialect = detect_shell_dialect(full)
        sc_cmd = [shellcheck_bin, "-f", "gcc"]
        if dialect == "sh":
            sc_cmd.extend(["-s", "sh"])
        sc_cmd.append(str(full))
        sc = subprocess.run(sc_cmd, capture_output=True, text=True)
        if sc.returncode != 0:
            lines = [line for line in sc.stdout.splitlines() if line.strip()]
            if lines:
                for line in lines:
                    errors.append(f"[shellcheck] {line}")
            else:
                detail = sc.stderr.strip() or f"exit {sc.returncode}"
                errors.append(f"[shellcheck-error] {rel}: {detail}")

        # Guard against masked producer exit codes in process substitutions (<(...) / >(...)).
        sc_json_cmd = [shellcheck_bin, "-o", "check-extra-masked-returns", "-f", "json1"]
        if dialect == "sh":
            sc_json_cmd.extend(["-s", "sh"])
        sc_json_cmd.append(str(full))
        scj = subprocess.run(sc_json_cmd, capture_output=True, text=True)
        # shellcheck exits 0 (clean) or 1 (findings in JSON); any other exit code
        # or non-JSON output means shellcheck itself failed (e.g. unsupported -o flag).
        if scj.returncode not in (0, 1):
            detail = (scj.stderr or scj.stdout).strip() or f"exit {scj.returncode}"
            errors.append(
                f"[shellcheck-error] {rel}: shellcheck -o check-extra-masked-returns failed: {detail}"
            )
            continue
        if scj.stdout.strip():
            try:
                payload = json.loads(scj.stdout)
            except json.JSONDecodeError as exc:
                detail = scj.stderr.strip() or exc.msg
                errors.append(
                    f"[shellcheck-error] {rel}: invalid shellcheck JSON output: {detail}"
                )
                continue
            if not isinstance(payload, dict) or not isinstance(payload.get("comments", []), list):
                errors.append(
                    f"[shellcheck-error] {rel}: unexpected shellcheck JSON payload shape"
                )
                continue
            comments = payload.get("comments", [])
            if comments:
                source_lines = full.read_text(encoding="utf-8", errors="replace").splitlines()
                for item in comments:
                    if item.get("code") != 2312:
                        continue
                    line_no = int(item.get("line") or 0)
                    if 1 <= line_no <= len(source_lines):
                        src_line = source_lines[line_no - 1]
                        if "<(" in src_line or ">(" in src_line:
                            errors.append(
                                f"[procsub-masked-exit] {rel}:{line_no}: "
                                f"process substitution masks producer exit code under set -e "
                                f"(SC2312): {src_line.strip()}"
                            )
        elif scj.returncode != 0:
            detail = scj.stderr.strip() or f"exit {scj.returncode}"
            errors.append(
                f"[shellcheck-error] {rel}: shellcheck -o check-extra-masked-returns failed without JSON output: {detail}"
            )

    return errors


def check_python_scripts(
    repo_root: Path,
    rel_paths: list[str],
    ruff_bin: str | None,
    require_ruff: bool,
) -> list[str]:
    errors: list[str] = []

    for rel in rel_paths:
        full = repo_root / rel
        try:
            py_compile.compile(str(full), doraise=True)
        except py_compile.PyCompileError as exc:
            errors.append(f"[py_compile] {rel}: {exc}")

    if not ruff_bin:
        msg = "ruff is not installed; install ruff to run repo-wide Python correctness checks."
        if require_ruff:
            errors.append(msg)
        else:
            print(f"warning: {msg}", file=sys.stderr)
        return errors

    if rel_paths:
        proc = subprocess.run(
            [
                ruff_bin,
                "check",
                "--no-cache",
                "--select",
                RUFF_CORRECTNESS_RULES,
                *rel_paths,
            ],
            cwd=repo_root,
            capture_output=True,
            text=True,
        )
        if proc.returncode != 0:
            for line in (proc.stdout + "\n" + proc.stderr).splitlines():
                if line.strip():
                    errors.append(f"[ruff] {line}")

    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Lint all tracked shell (*.sh) and Python (*.py) scripts in the repository."
    )
    parser.add_argument(
        "--repo-root",
        default=str(Path(__file__).resolve().parents[2]),
        help="Repository root directory (default: detected from script location).",
    )
    parser.add_argument(
        "--require-shellcheck",
        action="store_true",
        help="Fail if shellcheck is not installed.",
    )
    parser.add_argument(
        "--require-ruff",
        action="store_true",
        help="Fail if ruff is not installed.",
    )
    args = parser.parse_args(argv)

    repo_root = Path(args.repo_root).resolve()
    sh_files = git_ls_files(repo_root, "*.sh")
    py_files = git_ls_files(repo_root, "*.py")

    shellcheck_bin = shutil.which("shellcheck")
    ruff_bin = shutil.which("ruff")

    errors: list[str] = []
    errors.extend(check_shell_scripts(repo_root, sh_files, shellcheck_bin, args.require_shellcheck))
    errors.extend(check_python_scripts(repo_root, py_files, ruff_bin, args.require_ruff))

    if errors:
        print(f"check-repo-scripts: {len(errors)} issue(s) found:", file=sys.stderr)
        for err in errors:
            print(f"  {err}", file=sys.stderr)
        return 1

    print(
        f"check-repo-scripts: OK ({len(sh_files)} shell script(s), {len(py_files)} Python script(s); "
        f"shellcheck={'on' if shellcheck_bin else 'skipped'}, ruff={'on' if ruff_bin else 'skipped'})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

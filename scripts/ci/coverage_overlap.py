#!/usr/bin/env python3
"""Report observed Rust production coverage and cheaper coverage supersets."""

from __future__ import annotations

import argparse
import json
import math
import os
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from functools import cache
from pathlib import Path


@dataclass
class Coverage:
    functions: set[tuple[str, int, int, int, int]]
    lines: set[tuple[str, int]]

    def intersect(self, other):
        return Coverage(self.functions & other.functions, self.lines & other.lines)

    def as_json(self):
        return {"functions": sorted(self.functions), "lines": sorted(self.lines)}


@dataclass
class Run:
    binary: str
    test: str | None
    seconds: float
    coverage: Coverage

    def as_json(self):
        return {
            "binary": self.binary,
            "test": self.test,
            "seconds": self.seconds,
            "coverage": self.coverage.as_json(),
        }


@cache
def source_path(root, filename):
    path = (root / filename).resolve()
    if path.suffix == ".rs" and path.is_relative_to(root):
        return path.relative_to(root).as_posix()
    return None


def function_spans(root, exported, *, inventory):
    for data in exported["data"]:
        for function in data["functions"]:
            if not inventory and function["count"] <= 0:
                continue
            start_line, start_col, end_line, end_col, _, file_id, _, _ = function["regions"][0]
            source = source_path(root, function["filenames"][file_id])
            if source is not None:
                yield source, start_line, start_col, end_line, end_col


def source_lines(root, exported, *, inventory):
    source = None
    for line in exported.splitlines():
        if line.startswith("SF:"):
            source = source_path(root, line[3:])
        elif line == "end_of_record":
            source = None
        elif source is not None and line.startswith("DA:"):
            number, count, *_ = line[3:].split(",")
            if inventory or int(count) > 0:
                yield source, int(number)


def export(llvm_cov, manifest_dir, root, objects, profile):
    if not objects:
        raise ValueError("each coverage entry needs at least one instrumented object")
    object_args = [str(manifest_dir / item) for item in objects]
    profile_args = ["-empty-profile"] if profile is None else [
        f"-instr-profile={manifest_dir / profile}"
    ]
    command = [llvm_cov, "export", *profile_args, object_args[0]]
    command.extend(f"-object={item}" for item in object_args[1:])

    def read(format_name, *options):
        result = subprocess.run(
            [*command, f"-format={format_name}", *options],
            check=False, capture_output=True, text=True,
        )
        if result.returncode or result.stderr:
            raise ValueError(f"LLVM export for {objects[0]} failed: {result.stderr.strip()}")
        return result.stdout

    inventory = profile is None
    functions = json.loads(read("text", "-skip-expansions"))
    lines = read("lcov", "-skip-functions")
    return Coverage(
        set(function_spans(root, functions, inventory=inventory)),
        set(source_lines(root, lines, inventory=inventory)),
    )


def measure(manifest, manifest_dir, root, llvm_cov):
    inventory = export(llvm_cov, manifest_dir, root, manifest["inventory"], None)
    if not inventory.functions or not inventory.lines:
        raise ValueError("production inventory has no workspace Rust functions or lines")
    runs = []
    names = set()
    for item in manifest["runs"]:
        binary, test, seconds = item["binary"], item.get("test"), item["seconds"]
        if not isinstance(binary, str) or not binary:
            raise ValueError("runs need a binary name")
        if test is not None and (not isinstance(test, str) or not test):
            raise ValueError("individual runs need a test name")
        if not math.isfinite(seconds) or seconds <= 0:
            raise ValueError("runs need positive elapsed seconds")
        if (binary, test) in names:
            raise ValueError(f"duplicate run: {(binary, test)}")
        names.add((binary, test))
        if not item["profile"]:
            raise ValueError(f"missing profile for {(binary, test)}")
        observed = export(llvm_cov, manifest_dir, root, item["objects"], item["profile"])
        runs.append(Run(binary, test, seconds, observed.intersect(inventory)))
    if not runs:
        raise ValueError("provide at least one measured run")
    return report(inventory, runs)


def report(inventory, runs):
    ordered = sorted(runs, key=lambda run: (run.seconds, run.binary, run.test or ""))
    uncovered = Coverage(inventory.functions.copy(), inventory.lines.copy())
    candidates = []
    for index, run in enumerate(ordered):
        uncovered.functions.difference_update(run.coverage.functions)
        uncovered.lines.difference_update(run.coverage.lines)
        if not run.coverage.functions and not run.coverage.lines:
            continue
        cheaper = next(
            (
                other for other in ordered[:index]
                if other.seconds < run.seconds
                and not (other.binary == run.binary and other.test is None)
                and run.coverage.functions <= other.coverage.functions
                and run.coverage.lines <= other.coverage.lines
            ),
            None,
        )
        if cheaper is not None:
            candidates.append({
                "binary": run.binary,
                "test": run.test,
                "seconds": run.seconds,
                "covered_by": {
                    "binary": cheaper.binary,
                    "test": cheaper.test,
                    "seconds": cheaper.seconds,
                },
            })
    return {
        "runs": [run.as_json() for run in ordered],
        "candidates": list(reversed(candidates)),
        "uncovered_in_measured_runs": uncovered.as_json(),
    }


def find_llvm_bin():
    result = subprocess.run(
        ["rustc", "--print", "target-libdir"], check=True, capture_output=True, text=True,
    )
    return Path(result.stdout.strip()).parent / "bin"


def collect(manifest, manifest_dir, root, profiles, llvm_profdata):
    runs = []
    binaries = set()
    for entry in manifest["binaries"]:
        binary, objects = entry["binary"], entry["objects"]
        tests = entry.get("tests", [])
        if binary in binaries or len(set(tests)) != len(tests):
            raise ValueError(f"duplicate coverage collection for {binary}")
        binaries.add(binary)
        if not objects:
            raise ValueError(f"missing instrumented executable for {binary}")
        executable = str(manifest_dir / objects[0])
        cwd = root / entry.get("cwd", ".")
        if tests:
            listing = subprocess.run(
                [executable, "--list", "--format=terse"], cwd=cwd,
                env={**os.environ, "LLVM_PROFILE_FILE": os.devnull},
                check=True, capture_output=True, text=True,
            )
            available = {line.removesuffix(": test") for line in listing.stdout.splitlines()
                         if line.endswith(": test")}
            if unknown := set(tests) - available:
                raise ValueError(f"unknown tests in {binary}: {', '.join(sorted(unknown))}")
        for test in (None, *tests):
            directory = profiles / str(len(runs))
            directory.mkdir()
            env = {**os.environ, "LLVM_PROFILE_FILE": str(directory / "run-%p-%m.profraw")}
            args = ["--test-threads=1"]
            if test is not None:
                args.extend(("--exact", "--include-ignored", "--", test))
            started = time.monotonic()
            subprocess.run([executable, *args], env=env, cwd=cwd, stdout=sys.stderr, check=True)
            seconds = time.monotonic() - started
            raw = sorted(directory.glob("*.profraw"))
            if not raw:
                raise ValueError(f"no raw profiles from {binary} {test or '(whole binary)'}")
            merged = directory / "run.profdata"
            result = subprocess.run(
                [llvm_profdata, "merge", "-sparse", "-o", merged, *raw],
                check=True, capture_output=True, text=True,
            )
            if result.stderr:
                raise ValueError(f"LLVM profile merge for {binary} failed: {result.stderr.strip()}")
            runs.append(dict(binary=binary, test=test, seconds=seconds, objects=objects, profile=str(merged)))
    return {"inventory": manifest["inventory"], "runs": runs}


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""Manifest JSON:
  {"inventory": ["production-binary"], "runs": [
    {"binary": "crate/target", "objects": ["test-binary"],
     "profile": "suite.profdata", "seconds": 12.5},
    {"binary": "crate/target", "test": "module::conformance_test",
     "objects": ["test-binary"], "profile": "single.profdata", "seconds": 0.5}
  ]}

With --collect, supply "binaries" in place of "runs":
  {"inventory": ["production-binary"], "binaries": [
    {"binary": "crate/target", "objects": ["test-binary"],
     "cwd": "crates/example", "tests": ["module::conformance_test"]}
  ]}

Build production and test objects from the same revision with
-C instrument-coverage. The collector runs the first object in each entry
as a libtest binary, then runs each named test individually (including an
ignored test only when named). The working directory is relative to
--source-root. Set the runtime environment your test binaries expect, such
as the RUST_MIN_STACK from the Makefile for Gents tests.

For profiles collected separately, use a fresh LLVM_PROFILE_FILE pattern per run
(e.g. run-%p-%m.profraw), merge that run's profiles with llvm-profdata merge
-sparse, and record its elapsed time. List instrumented child executables in
objects when their profiles contributed. Use the matching rustup llvm-tools
llvm-cov. Object and profile paths are relative to the manifest.

Functions are represented by their first source region (file, start line and
column, end line and column), shared across Rust symbol hashes and generic
instantiations. Only Rust source in the instrumented production inventory is
reported. A subset is a review candidate. A measured hit says nothing about
the assertions, branch behavior, or value of exercising a complete flow.
""",
    )
    parser.add_argument("manifest", type=Path)
    parser.add_argument("--collect", action="store_true", help="run the selected instrumented libtest binaries")
    parser.add_argument("--llvm-profdata", type=Path, help="override the merge tool used by --collect")
    parser.add_argument("--llvm-cov", type=Path, help="override the tool from the Rust toolchain")
    parser.add_argument("--source-root", type=Path, default=Path.cwd())
    args = parser.parse_args()
    try:
        manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
        manifest_dir, root = args.manifest.resolve().parent, args.source_root.resolve()
        llvm_cov = args.llvm_cov.resolve() if args.llvm_cov else find_llvm_bin() / "llvm-cov"
        if args.collect:
            llvm_profdata = args.llvm_profdata.resolve() if args.llvm_profdata else find_llvm_bin() / "llvm-profdata"
            with tempfile.TemporaryDirectory(prefix="gents-coverage-") as profiles:
                measured = collect(manifest, manifest_dir, root, Path(profiles), llvm_profdata)
                result = measure(measured, manifest_dir, root, llvm_cov)
        else:
            result = measure(manifest, manifest_dir, root, llvm_cov)
    except (
        OSError, ValueError, KeyError, TypeError, IndexError, subprocess.CalledProcessError,
    ) as error:
        parser.error(str(error))
    json.dump(result, sys.stdout, indent=2)
    print()


if __name__ == "__main__":
    main()

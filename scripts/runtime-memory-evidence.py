#!/usr/bin/env python3
"""Collect comparable anonymous resident memory samples from a Linux runtime."""

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import sys
import time


IDENTITY = ("boot_id", "pid", "start_ticks", "revision")
METRIC = "linux-proc-status-rss-anon"


def process_start_ticks(stat):
    # The parenthesized command name may contain spaces and closing parentheses.
    _, end, fields = stat.rpartition(") ")
    if not end:
        raise ValueError("malformed process stat")
    return int(fields.split()[19])


def memory_fields(status):
    memory = {}
    for line in status.splitlines():
        key, _, value = line.partition(":")
        if key in ("VmRSS", "RssAnon"):
            amount, unit = value.split()
            if unit != "kB" or int(amount) < 0:
                raise ValueError(f"invalid unit or amount for {key}")
            memory[key] = int(amount) * 1024
    return memory["VmRSS"], memory["RssAnon"]


def snapshot(pid, revision, proc=Path("/proc")):
    if pid <= 0 or not revision.strip():
        raise ValueError("a positive PID and nonempty build revision are required")

    boot_id = (proc / "sys/kernel/random/boot_id").read_text().strip()
    process = proc / str(pid)
    start_ticks = process_start_ticks((process / "stat").read_text())
    rss, anonymous = memory_fields((process / "status").read_text())
    elapsed = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
    if process_start_ticks((process / "stat").read_text()) != start_ticks:
        raise ValueError("process changed while sampling")

    return {
        "boot_id": boot_id,
        "pid": pid,
        "start_ticks": start_ticks,
        "revision": revision,
        "utc": datetime.now(timezone.utc).isoformat(),
        "boot_ns": elapsed,
        "metric": METRIC,
        "rss_bytes": rss,
        "anonymous_bytes": anonymous,
    }


def growth(first, last):
    if any(first[key] != last[key] for key in IDENTITY):
        raise ValueError("samples must come from the same process, boot and revision")
    if first["metric"] != METRIC or last["metric"] != METRIC:
        raise ValueError("samples must both measure Linux process RssAnon")
    for sample in (first, last):
        for field in ("boot_ns", "anonymous_bytes"):
            value = sample[field]
            if type(value) is not int or value < 0:
                raise ValueError(f"{field} must be a nonnegative integer")

    duration = (last["boot_ns"] - first["boot_ns"]) / 1_000_000_000
    if duration <= 0:
        raise ValueError("the last sample must follow the first")
    change = last["anonymous_bytes"] - first["anonymous_bytes"]
    return {
        "metric": METRIC,
        "revision": first["revision"],
        "elapsed_seconds": duration,
        "first_anonymous_bytes": first["anonymous_bytes"],
        "last_anonymous_bytes": last["anonymous_bytes"],
        "change_bytes": change,
        "change_bytes_per_hour": round(change * 3600 / duration),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    sample = commands.add_parser("snapshot", help="read /proc for one already-running runtime")
    sample.add_argument("pid", type=int)
    sample.add_argument("--revision", required=True, help="build revision reported by this runtime")
    compare = commands.add_parser("compare", help="measure growth between two snapshots")
    compare.add_argument("first", type=Path)
    compare.add_argument("last", type=Path)
    args = parser.parse_args()

    try:
        if args.command == "snapshot":
            if not sys.platform.startswith("linux"):
                raise ValueError("snapshot requires Linux /proc")
            result = snapshot(args.pid, args.revision)
        else:
            with args.first.open() as first, args.last.open() as last:
                result = growth(json.load(first), json.load(last))
    except (IndexError, KeyError, OSError, TypeError, ValueError) as error:
        parser.exit(2, f"{error}\n")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()

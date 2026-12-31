#!/usr/bin/env python3
"""Append a directory of gate latency artifacts to a local latency.jsonl."""

import argparse
from datetime import datetime, timezone
import json
import math
from pathlib import Path
import sys


GATE = "PR workflow start-to-gate"


def duration(value):
    number = float(value)
    if isinstance(value, bool) or not math.isfinite(number) or number < 0:
        raise ValueError("invalid duration")
    return number


def sample(record_path, timestamp):
    record = json.loads(record_path.read_text())
    latency = json.loads(record_path.with_name("latency.json").read_text())
    run_id, unit = record["run_id"], record["unit"]
    if not isinstance(run_id, str) or not run_id.isascii() or not run_id.isdecimal():
        raise ValueError("invalid run ID")
    if not isinstance(unit, str) or not unit or unit == GATE:
        raise ValueError("invalid unit")
    steps = []
    for entry in latency["steps"]:
        if not isinstance(entry["step"], str):
            raise ValueError("invalid step name")
        steps.append({"step": entry["step"], "seconds": duration(entry["seconds"])})
    total = duration(latency["total_seconds"])
    # gate.py rounds each step and the total independently to tenths of a second.
    if abs(math.fsum(step["seconds"] for step in steps) - total) > (len(steps) + 1) * 0.05:
        raise ValueError("step durations disagree with total")
    return {"timestamp": timestamp, "run_id": run_id, "job": unit, "steps": steps,
            "total_seconds": total}


def gate_timing(path, created):
    arrival = datetime.fromisoformat(created.replace("Z", "+00:00"))
    delays = []
    finishes = []
    for line in path.read_text().splitlines():
        name, queued, started, completed = line.split("\t")
        ready, start, end = (datetime.fromisoformat(t.replace("Z", "+00:00"))
                             for t in (queued, started, completed))
        if not arrival <= ready <= start <= end:
            raise ValueError("invalid job timestamps")
        if name == "gate":
            finishes.append(end)
        delays.append({"job": name, "seconds": (start - ready).total_seconds()})
    finish, = finishes
    return (finish - arrival).total_seconds(), delays


def append(root, data):
    previous = data.read_text() if data.exists() else ""
    seen = set()
    for line in previous.splitlines():
        try:
            entry = json.loads(line)
            seen.add((str(entry["run_id"]), entry["job"]))
        except (KeyError, TypeError, ValueError):
            continue
    timestamp = datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")
    dates_file = root / "run-dates.tsv"
    dates = None
    if dates_file.is_file():
        dates = {}
        for line in dates_file.read_text().splitlines():
            run_id, created_at = line.split("\t")
            if datetime.fromisoformat(created_at.replace("Z", "+00:00")).tzinfo is None:
                raise ValueError(f"missing time zone for run {run_id}")
            dates[run_id] = created_at
    added = []
    for record in sorted(root.rglob("record.json")):
        try:
            entry = sample(record, timestamp)
            if dates is not None:
                if record.relative_to(root).parts[0] != entry["run_id"]:
                    raise ValueError("artifact belongs to another run")
                entry["timestamp"] = dates[entry["run_id"]]
        except (OSError, KeyError, TypeError, ValueError, OverflowError) as error:
            print(f"ci-latency: skipping {record.parent.relative_to(root)} ({type(error).__name__})",
                  file=sys.stderr)
            continue
        key = (entry["run_id"], entry["job"])
        if key not in seen:
            added.append(json.dumps(entry) + "\n")
            seen.add(key)
    for gate in sorted(root.glob("*.gate")):
        key = (gate.stem, GATE)
        if key in seen or not dates or gate.stem not in dates:
            continue
        created = dates[gate.stem]
        try:
            seconds, delays = gate_timing(gate, created)
        except (ValueError, TypeError):
            print(f"ci-latency: skipping invalid timing for {gate.name}", file=sys.stderr)
            continue
        added.append(json.dumps({"timestamp": created, "run_id": gate.stem, "job": key[1],
                                 "steps": [], "total_seconds": seconds, "start_delays": delays}) + "\n")
    if added:
        with data.open("a") as output:
            if previous and not previous.endswith("\n"):
                output.write("\n")
            output.writelines(added)
    elif not data.exists():
        data.touch()
    return len(added)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("samples", type=Path)
    parser.add_argument("data", type=Path)
    args = parser.parse_args()
    print(f"Appended {append(args.samples, args.data)} new latency samples")


if __name__ == "__main__":
    main()

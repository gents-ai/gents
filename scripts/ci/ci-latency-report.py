#!/usr/bin/env python3
"""Render the `ci-latency-data` branch's samples into a Markdown trend (W53).

Reads `latency.jsonl` (one sample per gate job: timestamp, run_id, job, steps,
total_seconds), prints a Markdown table of recent runs per job with an inline
sparkline of total seconds, and writes the table to $GITHUB_STEP_SUMMARY when
set. Read-only: it never writes the branch; the caller commits the file it
prints when asked.

Usage: ci-latency-report.py [--since-days N] [--last M] [--out PATH]
"""

import argparse
import json
import os
import subprocess
import sys
from collections import defaultdict
from datetime import datetime, timedelta, timezone
from pathlib import Path

REPO_ROOT = subprocess.run(["git", "rev-parse", "--show-toplevel"], check=True,
                           capture_output=True, text=True).stdout.strip()
DATA_BRANCH = "origin/ci-latency-data"
DATA_FILE = "latency.jsonl"
TARGET_SECONDS = 45 * 60


def samples(since_days, input_file=None):
    raw = input_file.read_text() if input_file else subprocess.run(
        ["git", "show", f"{DATA_BRANCH}:{DATA_FILE}"], cwd=REPO_ROOT,
        check=True, capture_output=True, text=True).stdout
    cutoff = datetime.now(timezone.utc) - timedelta(days=since_days)
    parsed = []
    for line in raw.splitlines():
        try:
            sample = json.loads(line)
            sample["_ts"] = datetime.fromisoformat(sample["timestamp"].replace("Z", "+00:00"))
        except (ValueError, KeyError, AttributeError, TypeError):
            continue
        if sample["_ts"].tzinfo is not None and sample["_ts"] >= cutoff:
            parsed.append(sample)
    return parsed


def sparkline(values):
    blocks = "▁▂▃▄▅▆▇█"
    if not values:
        return ""
    low, high = min(values), max(values)
    if high == low:
        return blocks[0] * len(values)
    return "".join(blocks[min(7, int((v - low) / (high - low) * 7))] for v in values)


def late_runs(gates):
    rows = []
    for gate in gates:
        if gate["total_seconds"] <= TARGET_SECONDS:
            continue
        for job in gate.get("last_jobs", []):
            rows.append(
                f"| {gate['run_id']} | `{job['job']}` | {job['before_creation']:.0f}s | "
                f"{job['wait']:.0f}s | {job['execution']:.0f}s | "
                f"{gate['after_jobs']:.0f}s | {gate['total_seconds']:.0f}s |"
            )
    if not rows:
        return []
    return [
        "", "## Recent PR runs over 45 minutes", "",
        "Last successful jobs before the gate, including ties. Each row spans workflow creation "
        "to gate completion. Before creation includes upstream work and scheduling.",
        "", "| Run | Job | Before creation | Creation to start | Execution | After job | Total |",
        "|---|---|---|---|---|---|---|", *rows,
    ]


def table(samples, last):
    by_job = defaultdict(list)
    for sample in samples:
        by_job[sample["job"]].append(sample)
    lines = ["# CI latency trend", "",
             f"{sum(len(v) for v in by_job.values())} samples, "
             f"newest {max(s['_ts'] for s in samples).isoformat() if samples else '-'}", "",
             "| job | samples | last | mean | max | trend |", "|---|---|---|---|---|---|"]
    for job in sorted(by_job):
        recent = sorted(by_job[job], key=lambda s: s["_ts"])[-last:]
        totals = [s["total_seconds"] for s in recent]
        lines.append(f"| `{job}` | {len(totals)} | {totals[-1]:.0f}s | "
                     f"{sum(totals) / len(totals):.0f}s | {max(totals):.0f}s | "
                     f"`{sparkline(totals)}` |")
    gates = by_job.get("PR workflow start-to-gate", [])
    if gates:
        within = sum(row["total_seconds"] <= TARGET_SECONDS for row in gates)
        lines += ["", f"Successful first-attempt PR workflows reaching the gate within 45 minutes "
                  f"of workflow creation (including queue time): {within}/{len(gates)} in this window."]
        delays = defaultdict(list)
        recent_gates = sorted(gates, key=lambda s: s["_ts"])[-last:]
        lines.extend(late_runs(recent_gates))
        for row in recent_gates:
            for delay in row.get("start_delays", []):
                delays[delay["job"]].append(delay["seconds"])
        if delays:
            lines += ["", "## Slowest job starts", "",
                      "Job creation to start in recent successful PR runs. Parallel waits overlap.",
                      "", "| job | samples | mean | max |", "|---|---|---|---|"]
            for name in sorted(delays, key=lambda job: max(delays[job]), reverse=True)[:10]:
                values = delays[name]
                lines.append(f"| `{name}` | {len(values)} | {sum(values)/len(values):.0f}s | "
                             f"{max(values):.0f}s |")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--since-days", type=int, default=30)
    parser.add_argument("--last", type=int, default=40)
    parser.add_argument("--input", type=Path, help="Read a local latency.jsonl instead of the data branch")
    parser.add_argument("--out", help="Also write the report to PATH")
    arguments = parser.parse_args()
    recent = samples(arguments.since_days, arguments.input)
    report = (table(recent, arguments.last) if recent else
              "No latency samples yet; the collector populates the branch on its first runs.")
    print(report)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
            summary.write("\n" + report + "\n")
    if arguments.out:
        # e.g. --out trend.md, committed to ci-latency-data by the collector,
        # so the trend has a stable URL with history instead of living only
        # in each workflow run's summary.
        with open(arguments.out, "w") as out:
            out.write(report + "\n")


if __name__ == "__main__":
    sys.exit(main())

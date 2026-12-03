#!/usr/bin/env python3
"""Summarize renewal observations from one Gents eval stderr log per process."""

import argparse
from collections import Counter, defaultdict
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import sys

ANSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
TARGET = "gents_session::request::lifecycle::execution_renewal"
LINE = re.compile(rf"^(\S+)\s+WARN\s+(?:.*?: )?{re.escape(TARGET)}: ([^:]+?)(?:\s+(?=\w+=)|$)(.*)$")
FIELD = re.compile(r'\b(\w+)=(?:"([^"]*)"|(\S+))')
NUMBERS = {
    "execution lease renewal wake was delayed": ("poll_delay_ms", "lease_duration_ms"),
    "execution lease renewal attempt was slow": ("elapsed_ms", "lease_duration_ms"),
    "execution lease renewal observed an expired lease": (
        "snapshot_read_ms", "expired_by_ms", "lease_duration_ms",
    ),
}
EXPIRY = "execution lease renewal observed an expired lease"


def read_events(path):
    with path.open(errors="replace") as source:
        for lineno, line in enumerate(source, 1):
            match = LINE.match(ANSI.sub("", line).rstrip())
            if not match or match[2] not in NUMBERS:
                continue
            stamp, message, payload = match.groups()
            fields = {key: quoted if quoted else value for key, quoted, value in FIELD.findall(payload)}
            try:
                timestamp = datetime.fromisoformat(stamp.replace("Z", "+00:00"))
                if timestamp.utcoffset() is None:
                    raise ValueError("missing timestamp offset")
                metrics = {name: int(fields[name]) for name in NUMBERS[message]}
                key = (fields["request_doc_id"], fields["generation"])
            except (KeyError, ValueError) as error:
                raise ValueError(f"{path}:{lineno}: malformed renewal observation: {error}") from error
            yield timestamp.astimezone(timezone.utc), lineno, key, message, metrics


def summarize(paths):
    files = []
    expiries_by_second = defaultdict(set)
    for path in paths:
        latest = defaultdict(dict)
        counts = Counter()
        expiries = []
        for timestamp, _, key, message, metrics in sorted(read_events(path)):
            counts[message] += 1
            observation = {"at": timestamp.isoformat(), **metrics}
            if message != EXPIRY:
                latest[key][message] = (timestamp, observation)
                continue
            expiry = {"request_doc_id": key[0], "generation": key[1], **observation}
            expiry["prior_observations"] = {
                event: {**prior, "before_ms": round((timestamp - posted).total_seconds() * 1000, 3)}
                for event, (posted, prior) in latest.pop(key, {}).items()
            }
            expiries.append(expiry)
            expiries_by_second[timestamp.replace(microsecond=0)].add(str(path))
        files.append({"log": str(path), "counts": dict(counts), "expiry_observations": expiries})

    return {
        "logs": files,
        "same_second_across_logs": [
            {"utc_second": second.isoformat(), "logs": sorted(logs)}
            for second, logs in sorted(expiries_by_second.items())
            if len(logs) > 1
        ],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("logs", type=Path, nargs="+", help="distinct stderr logs from one comparable run")
    args = parser.parse_args()
    paths = [path.resolve() for path in args.logs]
    if len(set(paths)) != len(paths):
        parser.error("pass each process log once")
    try:
        report = summarize(paths)
    except (OSError, ValueError) as error:
        parser.exit(2, f"{error}\n")
    json.dump(report, sys.stdout, indent=2)
    print()


if __name__ == "__main__":
    main()

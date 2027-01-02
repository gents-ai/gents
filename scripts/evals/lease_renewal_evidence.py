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
EXECUTOR = "gents_eval::runner::embedded::executor"
LINE = re.compile(
    rf"^(\S+)\s+(?:WARN|DEBUG)\s+(?:.*?: )?(?:{TARGET}|{EXECUTOR}): "
    r"([^:]+?)(?:\s+(?=\w+=)|$)(.*)$"
)
FIELD = re.compile(r'\b(\w+)=(?:"([^"]*)"|(\S+))')
EXPIRY = "execution lease renewal observed an expired lease"
START = "execution lease renewal started"
POLL = "execution lease renewal poll started"
GATE = "execution lease renewal gate acquired"
FINISH = "execution lease renewal poll finished"
SHUTDOWN = "eval trial runtime shutdown started"
STOPPED = "eval trial runtime shutdown finished"
CANCEL_TIMEOUT = "eval trial cluster shutdown exceeded cancel budget; dropping cluster to force cleanup"
DEADLINES = {
    EXPIRY: ("snapshot_read_ms", "expired_by_ms", "lease_duration_ms"),
    "execution lease confirmed deadline already passed before renewal attempt; revoking owner": (
        "expired_by_ms", "lease_duration_ms",
    ),
    "execution lease renewal did not finish before confirmed deadline passed; revoking owner": (
        "elapsed_ms", "lease_duration_ms",
    ),
    "execution lease renewal failed after confirmed deadline passed": (),
    "execution lease expired during renewal commit admission": (
        "snapshot_read_ms", "expired_by_ms", "elapsed_ms",
    ),
}
WAKE = "execution lease renewal wake was delayed"
NUMBERS = {
    WAKE: ("poll_delay_ms", "lease_duration_ms"),
    "execution lease renewal attempt was slow": ("elapsed_ms", "lease_duration_ms"),
    START: ("process_id", "lease_duration_ms", "deadline_at_ms"),
    POLL: ("deadline_at_ms",),
    GATE: ("gate_wait_ms",),
    FINISH: ("deadline_at_ms", "elapsed_ms"),
    SHUTDOWN: ("process_id",),
    STOPPED: ("process_id",),
    CANCEL_TIMEOUT: (),
    **DEADLINES,
}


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
                if message in (SHUTDOWN, STOPPED, CANCEL_TIMEOUT):
                    key = fields["trial_id"]
                    metrics["trial_id"] = key
                    if message != CANCEL_TIMEOUT:
                        metrics["node_did"] = fields["node_did"]
                else:
                    key = (fields["request_doc_id"], fields["generation"])
                if message == START:
                    metrics.update(request_id=fields["request_id"], node_did=fields["node_did"])
                    if "execution_origin" in fields:
                        metrics["execution_origin"] = fields["execution_origin"]
                if message == POLL:
                    metrics["trigger"] = fields["trigger"]
                    for name in ("due_at_ms", "poll_delay_ms"):
                        if name in fields:
                            metrics[name] = int(fields[name])
                if message == FINISH:
                    metrics["outcome"] = fields["outcome"]
            except (KeyError, ValueError) as error:
                raise ValueError(f"{path}:{lineno}: malformed renewal observation: {error}") from error
            yield timestamp.astimezone(timezone.utc), lineno, key, message, metrics


def summarize(paths):
    files = []
    expiries_by_second = defaultdict(set)
    for path in paths:
        latest = defaultdict(dict)
        wakes = {}
        counts = Counter()
        expiries = []
        renewals = {}
        shutdowns = []
        pending = defaultdict(list)
        by_node = defaultdict(list)
        started = {}
        ended = {}
        for timestamp, lineno, key, message, metrics in sorted(read_events(path)):
            counts[message] += 1
            observation = {"at": timestamp.isoformat(), **metrics}
            if message == SHUTDOWN:
                interval = {SHUTDOWN: observation}
                shutdowns.append(interval)
                pending[key].append(interval)
                by_node[metrics["process_id"], metrics["node_did"]].append(((timestamp, lineno), interval))
                continue
            if message in (STOPPED, CANCEL_TIMEOUT):
                candidates = [
                    item for item in pending[key]
                    if message == CANCEL_TIMEOUT or all(
                        metrics[field] == item[SHUTDOWN][field] for field in ("process_id", "node_did")
                    )
                ]
                if len(candidates) == 1:
                    interval = candidates[0]
                    pending[key].remove(interval)
                    interval[message] = observation
                    origin = interval[SHUTDOWN]
                    ended[origin["process_id"], origin["node_did"]] = (timestamp, lineno)
                else:
                    shutdowns.append({message: observation})
                continue
            identity = {"request_doc_id": key[0], "generation": key[1]}
            if message == START:
                started[key] = (timestamp, lineno)
                renewals[key] = {**identity, **observation, "polls": []}
                continue
            if message in (POLL, GATE, FINISH):
                polls = renewals.setdefault(key, {**identity, "polls": []})["polls"]
                if message == POLL or not polls or "finished" in polls[-1]:
                    polls.append({"gate_acquisitions": []})
                if message == POLL:
                    polls[-1]["started"] = observation
                    if key in wakes:
                        polls[-1]["warnings"] = {WAKE: wakes.pop(key)}
                elif message == GATE:
                    polls[-1]["gate_acquisitions"].append(observation)
                else:
                    polls[-1]["finished"] = observation
                    if metrics["outcome"] == "Committed":
                        latest.pop(key, None)
                continue
            if message not in DEADLINES:
                latest[key][message] = (timestamp, observation)
                if message == WAKE:
                    wakes[key] = observation
                elif key in renewals:
                    polls = renewals[key]["polls"]
                    if polls and "finished" not in polls[-1]:
                        polls[-1].setdefault("warnings", {})[message] = observation
                continue
            wakes.pop(key, None)
            expiry = {**identity, "message": message, **observation}
            expiry["prior_observations"] = {
                event: {**prior, "before_ms": round((timestamp - posted).total_seconds() * 1000, 3)}
                for event, (posted, prior) in latest.pop(key, {}).items()
            }
            expiries.append(expiry)
            expiries_by_second[timestamp.replace(microsecond=0)].add(str(path))
        for key, start in started.items():
            renewal = renewals[key]
            node = (renewal["process_id"], renewal["node_did"])
            intervals = by_node.get(node, [])
            if len(intervals) != 1:
                continue
            begin, interval = intervals[0]
            if start <= ended.get(node, begin):
                renewal["shutdown"] = interval
                if start > begin:
                    renewal["started_during_shutdown"] = True
        files.append({
            "log": str(path), "counts": dict(counts), "expiry_observations": expiries,
            "renewals": list(renewals.values()), "trial_shutdowns": shutdowns,
        })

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

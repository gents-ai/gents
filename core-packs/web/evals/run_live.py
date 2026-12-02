"""Run isolated real-model browser trials concurrently, preserving every result."""

import argparse
import concurrent.futures
import hashlib
import json
import os
import socket
import subprocess
import sys
import time
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gents", default="gents")
    parser.add_argument("--endpoint", action="append", required=True)
    parser.add_argument("--concurrency-per-server", type=int, default=32)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--timeout-secs", type=int, default=900)
    args = parser.parse_args()
    if args.concurrency_per_server < 1:
        parser.error("concurrency must be positive")
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    pack = Path(__file__).resolve().parents[1]
    base_archive = root / "base.pack"
    with (root / "build.log").open("w") as log:
        subprocess.run(
            [args.gents, "config", "pack", "build", str(pack), "--out", str(base_archive)],
            stdout=log,
            stderr=log,
            check=True,
            timeout=600,
        )
    base_archive_sha256 = hashlib.sha256(base_archive.read_bytes()).hexdigest()
    reservations = []
    trials = []
    for server, endpoint in enumerate(args.endpoint, 1):
        for index in range(args.concurrency_per_server):
            name = f"server-{server}-trial-{index + 1:02d}"
            reservation = socket.socket()
            for port in range(20000, 30000):
                try:
                    reservation.bind(("127.0.0.1", port))
                    break
                except OSError:
                    continue
            else:
                raise RuntimeError("No free worker port in 20000..29999")
            reservations.append(reservation)
            port = reservation.getsockname()[1]
            trials.append(
                {
                    "name": name,
                    "endpoint": endpoint,
                    "mode": "suite" if index % 2 == 0 else "submit_recovery",
                    "worker_port": port,
                    "archive_sha256": base_archive_sha256,
                }
            )
    (root / "plan.json").write_text(
        json.dumps(
            {
                "comparability_version": 2,
                "concurrency_per_server": args.concurrency_per_server,
                "base_archive_sha256": base_archive_sha256,
                "trials": trials,
            },
            indent=2,
        )
    )
    for reservation in reservations:
        reservation.close()

    def run(trial):
        output = root / trial["name"]
        command = [
            sys.executable,
            str(pack / "worker/tests/live_model.py"),
            "--gents",
            args.gents,
            "--endpoint",
            trial["endpoint"],
            "--managed",
            "--pack-archive",
            str(base_archive),
            "--worker-port",
            str(trial["worker_port"]),
            "--output",
            str(output),
            "--timeout-secs",
            str(args.timeout_secs),
        ]
        if trial["mode"] == "submit_recovery":
            command.append("--submit-recovery")
        started = time.time()
        with (
            (root / (trial["name"] + ".log")).open("w") as log,
            subprocess.Popen(
                command,
                stdout=log,
                stderr=log,
                env={**os.environ, "TOKIO_WORKER_THREADS": "2"},
            ) as process,
        ):
            try:
                returncode = process.wait(timeout=6 * (args.timeout_secs + 30) + 900)
            except subprocess.TimeoutExpired:
                process.terminate()
                try:
                    returncode = process.wait(timeout=60)
                except subprocess.TimeoutExpired:
                    process.kill()
                    returncode = process.wait()
        report_path = output / "report.json"
        report = (
            json.loads(report_path.read_text())
            if report_path.exists()
            else {
                "passed": False,
                "error": "Trial exited before producing a report; inspect trial log",
            }
        )
        report.update(
            trial,
            exit_code=returncode,
            started_at=started,
            finished_at=time.time(),
        )
        report["passed"] = returncode == 0 and report.get("passed", False)
        print(
            f"{trial['name']}: {'PASS' if report['passed'] else 'FAIL'} {report.get('error', '')}",
            flush=True,
        )
        return report

    results = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(trials)) as pool:
        futures = {pool.submit(run, trial): trial for trial in trials}
        for future in concurrent.futures.as_completed(futures):
            try:
                results.append(future.result())
            except (OSError, ValueError, subprocess.SubprocessError) as error:
                results.append(
                    {
                        **futures[future],
                        "passed": False,
                        "error": str(error),
                        "failure_phase": "harness",
                    }
                )
            pending = root / "results.tmp"
            pending.write_text(json.dumps(results, indent=2))
            pending.replace(root / "results.json")
    summary = {
        "trials": len(results),
        "passed": sum(r["passed"] for r in results),
        "tasks": sum(len(r.get("tasks", [])) for r in results),
        "browser_calls": sum(
            t["browser_calls"] for r in results for t in r.get("tasks", [])
        ),
        "concurrency_per_server": args.concurrency_per_server,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2))
    print(json.dumps(summary, indent=2))
    return 0 if all(r["passed"] for r in results) else 1


if __name__ == "__main__":
    raise SystemExit(main())

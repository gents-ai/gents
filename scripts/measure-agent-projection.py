#!/usr/bin/env python3
"""Measure sequential Agent creates in a fresh protected local home."""

import argparse
from contextlib import contextmanager
import hashlib
import json
import os
import pathlib
import platform
import select
import socket
import statistics
import subprocess
import tempfile
import time


def invoke(binary, directory, *args):
    started = time.perf_counter_ns()
    completed = subprocess.run(
        [str(binary), *args], cwd=directory, capture_output=True, text=True, check=False,
    )
    elapsed_ms = (time.perf_counter_ns() - started) / 1_000_000
    if completed.returncode != 0:
        command = " ".join(args[:3])
        raise RuntimeError(f"{command} exited {completed.returncode}: {completed.stderr.strip()}")
    return completed.stdout, round(elapsed_ms, 3)


@contextmanager
def running_node(binary, directory, home):
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]

    log_path = directory / "server.stderr"
    with log_path.open("wb") as log, subprocess.Popen(
        [str(binary), "runtime", "server", "--home", home, "--http-addr", "127.0.0.1",
         "--http-port", str(port), "--p2p-transport", "none", "--tool-ceiling", "readonly",
         "--no-keychain-prompts"],
        cwd=directory, stdout=subprocess.PIPE, stderr=log,
    ) as server:
        try:
            decoder = json.JSONDecoder()
            deadline = time.monotonic() + 120
            payload = bytearray()
            while time.monotonic() < deadline and len(payload) < 1_048_576:
                ready, _, _ = select.select([server.stdout], [], [], max(0, deadline - time.monotonic()))
                if not ready:
                    break
                chunk = os.read(server.stdout.fileno(), 4096)
                if not chunk:
                    break
                payload.extend(chunk)
                try:
                    message, _ = decoder.raw_decode(payload.decode().lstrip())
                except (UnicodeDecodeError, json.JSONDecodeError):
                    continue
                if message.get("status") == "serving":
                    yield
                    return
                break
            raise RuntimeError(f"server did not announce readiness: {log_path.read_text()[-4000:]}")
        finally:
            if server.poll() is None:
                server.terminate()
                try:
                    server.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait()


def measure(binary, directory, count):
    home = str(directory / "node")
    invoke(
        binary, directory, "init", "--home", home, "--desktop-home", str(directory / "client"),
        "--document-acp", "local", "--tool-package", "readonly",
        "--inference-url", "http://127.0.0.1:1/v1", "--model-name", "projection-benchmark",
    )
    output, _ = invoke(binary, directory, "config", "profile", "list", "--home", home, "--output", "json")
    profiles = json.loads(output)["items"]
    if len(profiles) != 1:
        raise RuntimeError(f"expected one initialized inference profile, found {len(profiles)}")
    profile_id = profiles[0]["profile_id"]
    samples = []
    with running_node(binary, directory, home):
        for index in range(1, count + 1):
            _, elapsed_ms = invoke(
                binary, directory, "config", "agent", "create", "--home", home,
                "--display-name", f"Projection benchmark {index}", "--profile-id", profile_id,
                "--preset", "readonly", "--root", str(directory),
                "--system-prompt", "This Agent is used to measure configuration writes.",
            )
            samples.append(elapsed_ms)
        output, _ = invoke(binary, directory, "config", "agent", "list", "--home", home, "--output", "json")
        agent_count = len(json.loads(output)["items"])
    if agent_count != count + 1:
        raise RuntimeError(f"expected {count + 1} Agents including the default, found {agent_count}")
    return samples


def bands(samples):
    start_indices = sorted({max(0, boundary - 10) for boundary in (10, 100, len(samples)) if boundary <= len(samples)}
                           | {0})
    return [
        {"first_create": start + 1, "last_create": start + len(window),
         "median_ms": round(statistics.median(window), 3)}
        for start in start_indices
        for window in [samples[start:start + 10]]
    ]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=pathlib.Path, required=True, help="Built Gents CLI to measure")
    parser.add_argument("--revision", required=True, help="Source revision of the supplied binary")
    parser.add_argument("--count", type=int, default=300, help="Number of creates after the default Agent")
    args = parser.parse_args()
    if args.count < 1:
        parser.error("--count must be positive")
    binary = args.binary.resolve(strict=True)
    with binary.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    with tempfile.TemporaryDirectory(prefix="gents-agent-projection-") as directory:
        samples = measure(binary, pathlib.Path(directory), args.count)
    print(json.dumps({
        "revision": args.revision,
        "binary_sha256": digest,
        "system": platform.system(),
        "machine": platform.machine(),
        "logical_cpus": os.cpu_count(),
        "acp": "local",
        "tool_preset": "readonly",
        "timing": "end-to-end CLI create, including CLI process startup, excluding node startup",
        "created_agents": args.count,
        "samples_ms": samples,
        "bands": bands(samples),
    }, indent=2))


if __name__ == "__main__":
    main()

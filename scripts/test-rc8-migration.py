"""Rehearse a release upgrade and rollback with two local CLI binaries."""

import argparse
import hashlib
import json
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import time


def run(binary, *args):
    return subprocess.check_output([binary, *args], timeout=180)


def agents(binary, home):
    result = run(binary, "config", "agent", "list", "--home", home, "--output", "json")
    rows = json.loads(result)["items"]
    if not rows:
        raise RuntimeError("the source release did not seed agents")
    return sorted((row["agent_did"], row["enabled"]) for row in rows)


def snapshot(directory):
    return {
        path.relative_to(directory): hashlib.sha256(path.read_bytes()).digest()
        for path in directory.rglob("*")
        if path.is_file()
    }


def check_signed_send(binary, home):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = str(sock.getsockname()[1])
    server = subprocess.Popen(
        [
            binary, "runtime", "server", "--home", home, "--http-addr", "127.0.0.1",
            "--http-port", port, "--p2p-transport", "none", "--tool-ceiling",
            "meta-only", "--bash-mode", "off",
        ],
        stdout=subprocess.DEVNULL,
    )
    try:
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline:
            if server.poll() is not None:
                raise RuntimeError("the test runtime exited before accepting requests")
            if (home / "runtime.json").exists():
                status = json.loads(run(binary, "runtime", "diagnose", "--home", home))
                if status["graphql_reachable"]:
                    break
            time.sleep(0.2)
        else:
            raise TimeoutError("the test runtime did not become ready")
        request = (binary, "utils", "debug", "request")
        receipt = json.loads(run(
            *request, "submit", "--home", home, "--no-wait", "--max-turns", "1",
            "--content", "Reply OK only, take no action.",
        ))
        row = json.loads(run(
            *request, "show", receipt["request_id"], "--home", home, "--output", "json",
        ))["request"]
        if any(row[key] != receipt[key] for key in ("session_id", "request_id", "agent_did")):
            raise RuntimeError("the runtime stored a different signed request")
    finally:
        if server.poll() is None:
            server.send_signal(signal.SIGINT)
            try:
                server.wait(timeout=30)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()
                raise


def check(old, new, root):
    home = root / "runtime"
    run(
        old, "init", "--home", home, "--desktop-home", root / "client",
        "--node-name", "migration-test", "--engineer", "--store-key-custody", "file",
    )
    expected = agents(old, home)
    data = home / "data"
    before = snapshot(data)
    migrate = (new, "runtime", "migrate", "--home", home)
    run(*migrate)
    if snapshot(data) != before or (home / "data.migration.json").exists():
        raise RuntimeError("rehearsal changed the source store")
    run(*migrate, "--apply")
    retired = home / "data.migration-source"
    if snapshot(retired) != before:
        raise RuntimeError("the retained RC8 store differs from its source")
    if agents(new, home) != expected:
        raise RuntimeError("the upgraded runtime lost agent identities or activation state")
    check_signed_send(new, home)
    data.rename(home / "upgraded")
    retired.rename(data)
    (home / "data.migration.json").rename(home / "upgraded.migration.json")
    if agents(old, home) != expected:
        raise RuntimeError("RC8 could not reopen the retained original")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rc8", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        check(args.rc8.resolve(), args.candidate.resolve(), Path(directory))

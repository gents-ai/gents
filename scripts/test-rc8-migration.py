"""Rehearse a release upgrade and rollback with two local CLI binaries."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile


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

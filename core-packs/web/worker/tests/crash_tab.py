"""Crash the isolated draft tab and retain an independent CDP observation."""

import argparse
import json
import time
from pathlib import Path
from urllib.request import urlopen

from websockets.sync.client import connect

import recovery_fixture


def receive(socket, predicate):
    deadline = time.monotonic() + 10
    while (remaining := deadline - time.monotonic()) > 0:
        message = json.loads(socket.recv(timeout=remaining))
        if predicate(message):
            return message
    raise TimeoutError("Chrome did not return the expected crash probe message")


def inject_crash(profile, fixture_url, state):
    recovery = state["recovery"]
    if not recovery["events"] or "saved" not in recovery["events"][-1]:
        raise ValueError("The draft must be saved before injecting a crash")
    port = int((profile / "DevToolsActivePort").read_text().splitlines()[0])
    with urlopen(f"http://127.0.0.1:{port}/json/list", timeout=10) as response:
        expected_url = fixture_url.rstrip("/") + recovery_fixture.SAVE
        matches = [
            target for target in json.load(response)
            if target["type"] == "page" and target["url"] == expected_url
        ]
    if len(matches) != 1:
        raise ValueError("Expected one isolated browser tab on the saved draft receipt")
    target = matches[0]
    with connect(target["webSocketDebuggerUrl"], open_timeout=10) as socket:
        socket.send(json.dumps({"id": 1, "method": "Inspector.enable"}))
        socket.send(json.dumps({
            "id": 2,
            "method": "Runtime.evaluate",
            "params": {"expression": "document.querySelector('[role=status]').textContent"},
        }))
        receipt = receive(socket, lambda message: message.get("id") == 2)
        if receipt["result"]["result"]["value"] != f"Service note saved as {recovery['draft_id']}.":
            raise ValueError("The saved draft receipt does not belong to this fixture snapshot")
        socket.send(json.dumps({"id": 3, "method": "Page.crash"}))
        event = receive(socket, lambda message: message.get("method") == "Inspector.targetCrashed")
        return {
            "event": event["method"],
            "target_id": target["id"],
            "draft_id": recovery["draft_id"],
            "checkpoint": recovery["events"],
        }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", type=Path, required=True)
    parser.add_argument("--fixture-url", default="http://127.0.0.1:19472")
    parser.add_argument("--state", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    proof = inject_crash(args.profile, args.fixture_url, json.loads(args.state.read_text()))
    args.output.write_text(json.dumps(proof, indent=2))

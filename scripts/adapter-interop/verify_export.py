#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any

ADAPTERS: dict[str, tuple[str, str, int]] = {
    "autogen": ("autogen-agentchat", "AutoGen", 2),
    "crewai": ("crewai", "CrewAI", 2),
    "langgraph": ("langgraph", "LangGraph", 3),
    "msaf": ("microsoft-agent-framework", "Microsoft Agent Framework", 1),
}


def load_json(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def load_jsonl(path: Path) -> list[dict[str, Any]]:
    return [
        json.loads(line)
        for line in path.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]


def value_to_text(value: Any) -> str:
    if isinstance(value, str):
        return value
    return json.dumps(value, sort_keys=True)


def task_output_text(task: dict[str, Any]) -> str | None:
    output = task.get("output")
    if output is None:
        return None
    if isinstance(output, dict) and output.get("raw"):
        return str(output["raw"])
    return value_to_text(output)


def final_output(native: dict[str, Any]) -> str | None:
    for event in reversed(native.get("events", [])):
        if event.get("type") != "output":
            continue
        data = event.get("data")
        if isinstance(data, dict) and data.get("text"):
            return str(data["text"])
        if isinstance(data, dict):
            for content in data.get("contents", []):
                if isinstance(content, dict) and content.get("text"):
                    return str(content["text"])
    return None


def latest_snapshot(native: dict[str, Any]) -> dict[str, Any]:
    return native["history"][0]


def latest_values(native: dict[str, Any]) -> dict[str, Any]:
    return latest_snapshot(native)["values"]


def message_texts(values: dict[str, Any]) -> list[str]:
    texts: list[str] = []
    for message in values.get("messages", []):
        if isinstance(message, str):
            texts.append(message)
        elif isinstance(message, dict) and message.get("content"):
            texts.append(str(message["content"]))
    return texts


def participant_key(value: dict[str, Any]) -> tuple[Any, ...]:
    return (
        value.get("role"),
        value.get("node_did"),
        value.get("agent_did"),
    )


def message_key(value: dict[str, Any]) -> tuple[Any, ...]:
    return (
        value.get("role"),
        value.get("request_id"),
        value.get("content"),
    )


def delegation_key(value: dict[str, Any]) -> tuple[Any, ...]:
    return (
        value.get("parent_request_id"),
        value.get("child_request_id"),
        value.get("parent_tool_call_id"),
        value.get("node_did"),
        value.get("agent_did"),
        value.get("status"),
    )


def tool_event_key(value: dict[str, Any]) -> tuple[Any, ...]:
    return (
        value.get("request_id"),
        value.get("tool_name"),
        value.get("status"),
        value.get("child_request_id"),
    )


def node_key(value: dict[str, Any]) -> tuple[Any, ...]:
    return (
        value.get("id"),
        value.get("kind"),
        value.get("request_id"),
        value.get("status"),
    )


def edge_key(value: dict[str, Any]) -> tuple[Any, ...]:
    return (
        value.get("from"),
        value.get("to"),
        value.get("kind"),
    )


def task_key(value: dict[str, Any]) -> tuple[Any, ...]:
    return (
        value.get("request_id"),
        value.get("name"),
        value.get("status"),
        value.get("child_request_id"),
    )


def assert_equal_multiset(
    label: str,
    expected: list[tuple[Any, ...]],
    actual: list[tuple[Any, ...]],
) -> None:
    expected_sorted = sorted(expected, key=repr)
    actual_sorted = sorted(actual, key=repr)
    assert actual_sorted == expected_sorted, (
        f"{label} mismatch\nexpected={expected_sorted!r}\nactual={actual_sorted!r}"
    )


def load_export_files(
    capture_path: Path, export_dir: Path
) -> tuple[str, dict[str, Any], list[dict[str, Any]], list[dict[str, Any]]]:
    stem = capture_path.stem
    export = load_json(export_dir / f"{stem}.gents.json")
    jsonl = load_jsonl(export_dir / f"{stem}.gents.jsonl")
    eval_jsonl = load_jsonl(export_dir / f"{stem}.gents.eval-jsonl")
    return stem, export, jsonl, eval_jsonl


def assert_export_metadata(
    export: dict[str, Any], capture: dict[str, Any], projection_id: str
) -> None:
    assert export["projection_id"] == projection_id, export
    assert export["source_request_id"] == capture["mapping"]["request_id"], export
    assert export["redaction_mode"] == capture["envelope"]["redaction_mode"], export
    for key in ("source_session_id", "source_agent_did"):
        assert export.get(key) == capture["envelope"].get(key), (
            f"{key} mismatch: expected {capture['envelope'].get(key)!r}, "
            f"got {export.get(key)!r}"
        )
    expected_node_did = (
        "[training_safe_redacted]"
        if export["redaction_mode"] == "training_safe"
        else capture["envelope"].get("source_node_did")
    )
    assert export.get("source_node_did") == expected_node_did, (
        f"source_node_did mismatch: expected {expected_node_did!r}, "
        f"got {export.get('source_node_did')!r}"
    )


def verify_multi_agent_capture(
    capture: dict[str, Any],
    capture_path: Path,
    export_dir: Path,
    adapter: str,
) -> None:
    stem, export, jsonl, eval_jsonl = load_export_files(capture_path, export_dir)
    assert_export_metadata(export, capture, "multi_agent_task")
    projection = export["output"]["projection"]
    expected = capture["envelope"]["output"]["projection"]

    assert_equal_multiset(
        "participants",
        [participant_key(item) for item in expected["participants"]],
        [participant_key(item) for item in projection["participants"]],
    )
    assert [message_key(item) for item in projection["messages"]] == [
        message_key(item) for item in expected["messages"]
    ], projection["messages"]
    if adapter in ("crewai", "msaf"):
        projected_text = "\n".join(
            message["content"] for message in projection["messages"]
        )
        if adapter == "crewai":
            for task in capture["native"]["tasks"]:
                output = task_output_text(task)
                if output:
                    assert output in projected_text, (
                        f"missing CrewAI task output {output!r}"
                    )
        else:
            assert capture["native"]["task"] in projected_text, (
                "missing MSAF user task"
            )
            for outputs in capture["native"]["agent_outputs"].values():
                for output in outputs:
                    assert output["text"] in projected_text, (
                        f"missing MSAF agent output {output['text']!r}"
                    )
            expected_final = final_output(capture["native"])
            if expected_final:
                assert expected_final in projected_text, (
                    f"missing MSAF final output {expected_final!r}"
                )

    assert_equal_multiset(
        "delegations",
        [delegation_key(item) for item in expected["delegations"]],
        [delegation_key(item) for item in projection["delegations"]],
    )
    assert_equal_multiset(
        "tool_events",
        [tool_event_key(item) for item in expected["tool_events"]],
        [tool_event_key(item) for item in projection["tool_events"]],
    )

    assert jsonl, f"{stem} produced empty adapter JSONL"
    assert eval_jsonl, f"{stem} produced empty eval JSONL"
    expected_record_count = sum(
        len(expected[key])
        for key in ("participants", "messages", "delegations", "tool_events")
    )
    assert len(jsonl) == expected_record_count, (
        f"{stem} JSONL record count mismatch: "
        f"expected {expected_record_count}, got {len(jsonl)}"
    )
    assert len(eval_jsonl) == expected_record_count, (
        f"{stem} eval JSONL record count mismatch: "
        f"expected {expected_record_count}, got {len(eval_jsonl)}"
    )
    assert any(
        record.get("record_kind") == "multi_agent_delegation" for record in jsonl
    ), f"{stem} JSONL missing delegation record"
    assert any(
        record.get("sample_kind") == "delegation" for record in eval_jsonl
    ), f"{stem} eval JSONL missing delegation sample"


def verify_langgraph_capture(
    capture: dict[str, Any], capture_path: Path, export_dir: Path
) -> None:
    stem, export, jsonl, eval_jsonl = load_export_files(capture_path, export_dir)
    assert_export_metadata(export, capture, "langgraph_state_history")
    projection = export["output"]["projection"]
    expected = capture["envelope"]["output"]["projection"]
    native = capture["native"]
    values = latest_values(native)

    checkpoint_id = (
        latest_snapshot(native)
        .get("config", {})
        .get("configurable", {})
        .get("checkpoint_id")
    )
    assert projection["thread_id"] == native["thread_id"], projection
    assert projection["checkpoint_id"] == checkpoint_id, projection
    assert projection["root_request_id"] == capture["mapping"]["request_id"], projection
    assert projection["values"] == expected["values"], (
        f"LangGraph values mismatch for {stem}"
    )
    if export["redaction_mode"] == "full":
        assert projection["values"]["status"] == values["status"], projection["values"]
        if "final_output" in values:
            assert projection["values"]["final_output"] == values["final_output"]
        for text in message_texts(values):
            assert text in json.dumps(projection["values"], sort_keys=True), (
                f"missing LangGraph state message {text!r}"
            )
    else:
        serialized_values = json.dumps(projection["values"], sort_keys=True)
        assert "[training_safe_redacted]" in serialized_values, projection["values"]
        for text in message_texts(values):
            assert text not in serialized_values, (
                f"unredacted LangGraph state message leaked {text!r}"
            )

    projected_node_ids = {node["id"] for node in projection["nodes"]}
    for edge in native["graph"]["edges"]:
        assert edge["from"] in projected_node_ids, f"missing edge source {edge['from']}"
        assert edge["to"] in projected_node_ids, f"missing edge target {edge['to']}"

    projected_task_names = {task["name"] for task in projection["tasks"]}
    for name in native["graph"].get("nodes", []):
        assert name in projected_task_names, f"missing LangGraph task {name}"
    for subgraph in native["graph"].get("subgraphs", {}).values():
        for name in subgraph.get("nodes", []):
            assert name in projected_task_names, f"missing subgraph task {name}"
    assert_equal_multiset(
        "nodes",
        [node_key(item) for item in expected["nodes"]],
        [node_key(item) for item in projection["nodes"]],
    )
    assert_equal_multiset(
        "edges",
        [edge_key(item) for item in expected["edges"]],
        [edge_key(item) for item in projection["edges"]],
    )
    assert_equal_multiset(
        "tasks",
        [task_key(item) for item in expected["tasks"]],
        [task_key(item) for item in projection["tasks"]],
    )

    assert jsonl, f"{stem} produced empty adapter JSONL"
    assert eval_jsonl, f"{stem} produced empty eval JSONL"
    expected_record_count = 1 + sum(
        len(expected[key]) for key in ("nodes", "edges", "tasks")
    )
    assert len(jsonl) == expected_record_count, (
        f"{stem} JSONL record count mismatch: "
        f"expected {expected_record_count}, got {len(jsonl)}"
    )
    assert len(eval_jsonl) == expected_record_count, (
        f"{stem} eval JSONL record count mismatch: "
        f"expected {expected_record_count}, got {len(eval_jsonl)}"
    )
    assert any(
        record.get("record_kind") == "langgraph_edge" for record in jsonl
    ), f"{stem} JSONL missing edge record"
    assert any(
        record.get("sample_kind") in {"task", "state_transition"}
        for record in eval_jsonl
    ), f"{stem} eval JSONL missing task/state sample"


def verify_adapter(adapter: str, fixtures: Path, exports: Path) -> None:
    system, display, expected_count = ADAPTERS[adapter]
    verified = 0
    for capture_path in sorted(fixtures.glob("*.json")):
        capture = load_json(capture_path)
        if (
            not capture.get("mapping")
            or capture.get("source", {}).get("system") != system
        ):
            continue
        if adapter == "langgraph":
            verify_langgraph_capture(capture, capture_path, exports)
        else:
            verify_multi_agent_capture(capture, capture_path, exports, adapter)
        verified += 1
        print(f"verified {capture_path.name}")
    if verified == 0:
        raise SystemExit(f"no mapped {display} captures were verified")
    if verified != expected_count:
        noun = "capture" if expected_count == 1 else "captures"
        raise SystemExit(
            f"expected {expected_count} mapped {display} {noun}, verified {verified}"
        )
    print(f"verified {verified} {display} Gents export roundtrip captures")


def discover_adapters(fixtures: Path) -> list[str]:
    systems_present: set[Any] = set()
    for capture_path in sorted(fixtures.glob("*.json")):
        capture = load_json(capture_path)
        if capture.get("mapping"):
            systems_present.add(capture.get("source", {}).get("system"))
    return [
        adapter
        for adapter in sorted(ADAPTERS)
        if ADAPTERS[adapter][0] in systems_present
    ]


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--fixtures", type=Path, default=Path("/out"))
    parser.add_argument("--exports", type=Path, default=Path("/exports"))
    parser.add_argument(
        "--adapter",
        choices=sorted(ADAPTERS),
        help="verify only this adapter's captures; by default every present adapter is verified",
    )
    args = parser.parse_args()

    adapters = (
        [args.adapter]
        if args.adapter
        else discover_adapters(args.fixtures)
    )
    if not adapters:
        raise SystemExit("no mapped adapter captures were verified")
    for adapter in adapters:
        verify_adapter(adapter, args.fixtures, args.exports)


if __name__ == "__main__":
    main()
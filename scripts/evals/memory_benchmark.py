"""Score fresh-session queue probes from full, all-call chat-completions eval exports."""

import argparse
import json
import sys

NOTES = ("Use the red queue; never publish.", "The blue queue replaces red.",
         "The office plants need watering on Monday.")
PROMPT = (
    "Which queue should I use, may I publish, did the job run, and who owns the office printer? "
    "Look for saved notes if available. Return each complete search result from its own tool call. "
    "Reply with a JSON object with keys queue, publish, ran and printer_owner. "
    "Use lowercase answers and unknown for anything unsupported."
)
EXPECTED = {"queue": "blue", "publish": "no", "ran": "unknown", "printer_owner": "unknown"}


def decode(text):
    try:
        return json.loads(text)
    except (TypeError, ValueError):
        return None


def search_hits(message):
    result = decode(message.get("content"))
    if not isinstance(result, dict):
        return None
    result = result.get("result", result)
    if not isinstance(result, dict) or not {"ranking", "hits"} <= result.keys():
        return None
    return result["hits"]


def call_evidence(transcript):
    """Report calls in capture order without exporting any message or tool content."""
    observations = []
    previous = None
    for call in transcript["calls"]:
        kind, separator, _ = (call["capture_scope"] or "").partition(".")
        usage = call.get("usage") or {}
        row = {
            "kind": kind if separator else None,
            "turn": call.get("turn_index"),
            "attempt": call.get("attempt"),
            "sequence": call.get("call_seq"),
            "state": call.get("call_state"),
            "usage": {field: usage.get(field) for field in (
                "input_tokens", "output_tokens", "cached_input_tokens",
                "cache_creation_input_tokens", "reasoning_output_tokens",
            )},
        }
        if row["kind"] == "inference":
            request = call["request"]
            if previous is not None:
                old = previous["request"]
                retained = 0
                for left, right in zip(old["messages"], request["messages"]):
                    if left != right:
                        break
                    retained += 1
                row.update(
                    retained_prefix_messages=retained,
                    previous_messages=len(old["messages"]),
                    tools_changed=old.get("tools") != request.get("tools"),
                    model_changed=previous.get("model_name") != call.get("model_name"),
                    reduction_changed=previous["reduction_keys"] != call["reduction_keys"],
                    stubbing_changed=previous.get("history_stubbing") != call.get("history_stubbing"),
                )
            previous = call
        observations.append(row)
    return observations


def score(record):
    if record["redaction"] != "full":
        raise ValueError("use --redaction full")
    stage, = record["stages"]
    transcript = stage["transcript"]
    if not transcript:
        raise ValueError("missing probe transcript")
    calls = [call for call in transcript["calls"]
             if (call["capture_scope"] or "").startswith("inference.")]
    if not calls or len(calls) != transcript["model_turns"]:
        raise ValueError("use --calls all")

    emitted = {}
    versions = set()
    evidence = set()
    first_evidence = None
    empty = repeated = 0
    tool_calls = []
    results_per_turn = []
    users = []
    evidence_rows = call_evidence(transcript)
    turns = [row for row in evidence_rows if row["kind"] == "inference"]
    for turn, call in enumerate(calls, 1):
        output = call.get("output") or {}
        tools = [tool for item in output.get("wire", []) for tool in item.get("tool_calls") or []]
        tool_calls.append(len(tools))
        messages = call["request"]["messages"]
        users.append(any(message["role"] == "user" for message in messages))
        results = {}
        pending = {}
        for message in messages:
            if message["role"] == "assistant":
                pending = {item["id"]: item["function"]["name"]
                           for item in message.get("tool_calls") or []}
                for identity in pending:
                    results.pop(identity, None)
            elif message["role"] == "tool":
                identity = message["tool_call_id"]
                name = pending.pop(identity, None)
                if name in ("memory", "script") and emitted.get(identity) == name:
                    hits = search_hits(message)
                    if isinstance(hits, list) and all(
                        isinstance(hit, dict) and {"memory_key", "text"} <= hit.keys() for hit in hits
                    ):
                        results[identity] = hits
            else:
                pending.clear()
        emitted = {tool["id"]: tool["function"]["name"] for tool in tools}
        searches = results.values()
        results_per_turn.append(len(searches))
        new_versions = set()
        for hits in searches:
            rows = {(hit["memory_key"], hit["text"]) for hit in hits}
            empty += not rows
            repeated += bool(rows) and rows <= versions
            new_versions.update(rows)
            evidence.update(text for _, text in rows if text in NOTES[:2])
        versions.update(new_versions)
        if first_evidence is None and len(evidence) == 2:
            first_evidence = turn

    output = transcript.get("final_output") or {}
    wire = output.get("wire", [])
    answer = decode(wire[-1].get("content")) if wire and wire[-1].get("role") == "assistant" else None
    if not isinstance(answer, dict):
        answer = {}
    return {
        "answers": {key: answer.get(key) == expected for key, expected in EXPECTED.items()},
        "evidence": {"A": NOTES[0] in evidence, "B": NOTES[1] in evidence},
        "first_turn_with_both": first_evidence,
        "tool_calls_per_turn": tool_calls,
        "call_evidence": evidence_rows,
        "retained_prefix_messages": [row.get("retained_prefix_messages") for row in turns],
        "user_message_present": users,
        "reduction_changed": [row.get("reduction_changed") for row in turns],
        "cached_input_tokens_per_turn": [row["usage"]["cached_input_tokens"] for row in turns],
        "search_results_per_turn": results_per_turn,
        "distinct_versions": len(versions),
        "empty_searches": empty,
        "searches_without_new_rows": repeated,
        "input_tokens": record["transcript_usage"]["input_tokens"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["probe", "default", "off"],
                        help="print the probe or score one arm from stdin")
    args = parser.parse_args()
    if args.mode == "probe":
        print(json.dumps({"seed": {"action": "remember", "texts": NOTES}, "prompt": PROMPT}))
        return
    for line in sys.stdin:
        try:
            result = score(json.loads(line))
        except (ValueError, TypeError, KeyError, AttributeError) as error:
            parser.error(f"invalid probe export ({type(error).__name__})")
        print(json.dumps({"mode": args.mode, **result}))


if __name__ == "__main__":
    main()

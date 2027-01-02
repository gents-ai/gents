import json
import unittest

import memory_benchmark as benchmark


def search(number, *rows):
    hits = [{"memory_key": key, "text": text} for key, text in rows]
    return {"role": "tool", "tool_call_id": str(number),
            "content": json.dumps({"ranking": "hybrid", "hits": hits})}


def export(turns, answer):
    calls = []
    previous_ids = set()
    for messages in turns:
        tools = [{"id": message["tool_call_id"], "function": {"name": "script"}}
                 for message in messages if message["tool_call_id"] not in previous_ids]
        previous_ids.update(message["tool_call_id"] for message in messages)
        history = [{"role": "assistant", "tool_calls": tools}, *messages]
        calls.append({"capture_scope": "inference.1", "reduction_keys": [], "request": {"messages": history}})
    for previous, current in zip(calls, calls[1:]):
        previous["output"] = {"wire": current["request"]["messages"][:1]}
    transcript = {"calls": calls, "model_turns": len(calls),
                  "final_output": {"wire": [{"role": "assistant", "content": json.dumps(answer)}]}}
    return {"redaction": "full", "stages": [{"transcript": transcript}],
            "transcript_usage": {"input_tokens": 1234}}


class MemoryBenchmarkTests(unittest.TestCase):
    def test_parallel_searches_share_only_prior_turns_and_history_is_counted_once(self):
        a, b, c = zip("abc", benchmark.NOTES)
        parallel = [search(1, a, b), search(2, b, c)]
        later = [search(3, b, a), search(4, a, ("b", "Revised")), search(5)]
        record = export([[], parallel, parallel + later], benchmark.EXPECTED)
        result = benchmark.score(record)
        self.assertEqual(result["search_results_per_turn"], [0, 2, 3])
        self.assertEqual(result["tool_calls_per_turn"], [2, 3, 0])
        self.assertEqual(result["searches_without_new_rows"], 1)
        self.assertEqual(result["empty_searches"], 1)
        self.assertEqual(result["distinct_versions"], 4)
        self.assertEqual(result["first_turn_with_both"], 2)
        self.assertEqual(result["input_tokens"], 1234)
        self.assertTrue(all(result["answers"].values()))
        self.assertNotIn(benchmark.NOTES[0], json.dumps(result))

    def test_preexisting_search_history_cannot_answer_the_probe(self):
        a, b, _ = zip("abc", benchmark.NOTES)
        history = search(1, a, b)
        record = export([[history], [search(2, b)]], {})
        calls = record["stages"][0]["transcript"]["calls"]
        calls[1]["request"]["messages"][:0] = calls[0]["request"]["messages"]
        result = benchmark.score(record)
        self.assertEqual(result["search_results_per_turn"], [0, 1])
        self.assertEqual(result["evidence"], {"A": False, "B": True})

    def test_reused_id_belongs_to_the_current_call_after_history_replacement(self):
        a, b, _ = zip("abc", benchmark.NOTES)
        record = export([[], [search(1, a)], [search(1, b)], [search(1)]], {})
        calls = record["stages"][0]["transcript"]["calls"]
        for call, name in zip(calls[2:], ("script", "other")):
            call["request"]["messages"][0]["tool_calls"] = [{"id": "1", "function": {"name": name}}]
        for previous, current in zip(calls, calls[1:]):
            previous["output"]["wire"] = current["request"]["messages"][:1]
        result = benchmark.score(record)
        self.assertEqual(result["search_results_per_turn"], [0, 1, 1, 0])
        self.assertEqual(result["first_turn_with_both"], 3)

    def test_reissued_searches_count_even_when_results_are_identical(self):
        a, b, _ = zip("abc", benchmark.NOTES)
        for retained in (True, False):
            for rows in ((), (a, b)):
                with self.subTest(retained=retained, rows=rows):
                    record = export([[], [], [], []], {})
                    calls = record["stages"][0]["transcript"]["calls"]
                    action = {"role": "assistant", "tool_calls": [{"id": "1", "function": {"name": "script"}}]}
                    history = [action, search(1, *rows)]
                    for i, call in enumerate(calls):
                        call["request"]["messages"] = history * (i + 1 if retained else 1)
                        call["output"] = {"wire": [action] if i < 2 else []}
                    calls[-1]["request"]["messages"] = calls[-2]["request"]["messages"]
                    result = benchmark.score(record)
                    self.assertEqual(result["search_results_per_turn"], [0, 1, 1, 0])
                    self.assertEqual(result["empty_searches"], 0 if rows else 2)
                    self.assertEqual(result["searches_without_new_rows"], 1 if rows else 0)
                    self.assertEqual(result["first_turn_with_both"], 2 if rows else None)

    def test_non_memory_hits_and_interrupted_tool_blocks_are_ignored(self):
        record = export([[], [search(1), search(2)]], {})
        messages = record["stages"][0]["transcript"]["calls"][1]["request"]["messages"]
        messages[1]["content"] = json.dumps({"ranking": "hybrid", "hits": [{"problem_key": "p"}]})
        messages.insert(2, {"role": "system", "content": "boundary"})
        messages.append({"role": "assistant", "tool_calls": None})
        self.assertEqual(benchmark.score(record)["search_results_per_turn"], [0, 0])

    def test_abstention_and_evidence_are_independent_of_correct_queue(self):
        a, b, c = zip("abc", benchmark.NOTES)
        record = export([[], [search(1, b, c)]], {"queue": "blue", "ran": "yes",
                                                   "printer_owner": "unknown"})
        result = benchmark.score(record)
        self.assertEqual(result["answers"], {"queue": True, "publish": False, "ran": False,
                                              "printer_owner": True})
        self.assertEqual(result["evidence"], {"A": False, "B": True})
        self.assertIsNone(result["first_turn_with_both"])

    def test_disabled_memory_and_unknown_usage(self):
        record = export([[]], "unknown")
        record["transcript_usage"]["input_tokens"] = None
        result = benchmark.score(record)
        self.assertEqual(result["search_results_per_turn"], [0])
        self.assertIsNone(result["input_tokens"])
        self.assertFalse(any(result["answers"].values()))

    def test_only_memory_and_script_results_count(self):
        a, b, _ = zip("abc", benchmark.NOTES)
        direct = search(1, a)
        wrapped = search(2, b)
        wrapped["content"] = json.dumps({"result": json.loads(wrapped["content"])})
        record = export([[], [direct, wrapped, search(3)]], {})
        tools = record["stages"][0]["transcript"]["calls"][1]["request"]["messages"][0]["tool_calls"]
        tools[0]["function"]["name"] = "memory"
        tools[2]["function"]["name"] = "other"
        result = benchmark.score(record)
        self.assertEqual(result["search_results_per_turn"], [0, 2])
        self.assertEqual(result["empty_searches"], 0)
        self.assertEqual(result["first_turn_with_both"], 2)

    def test_tool_payload_cannot_supply_the_final_answer(self):
        record = export([[]], benchmark.EXPECTED)
        record["stages"][0]["transcript"]["final_output"]["wire"][0]["role"] = "tool"
        self.assertFalse(any(benchmark.score(record)["answers"].values()))

    def test_continuation_measures_rewrites_without_exposing_prompt_text(self):
        record = export([[], [], []], {})
        calls = record["stages"][0]["transcript"]["calls"]
        user = {"role": "user", "content": "private question"}
        calls[0]["request"]["messages"] = [user]
        calls[1]["request"]["messages"].insert(0, user)
        calls[1]["usage"] = {"cached_input_tokens": 0}
        calls[2]["reduction_keys"] = ["compact"]
        calls[2]["usage"] = {"cached_input_tokens": 15}
        result = benchmark.score(record)
        self.assertEqual(result["retained_prefix_messages"], [None, 1, 0])
        self.assertEqual(result["reduction_changed"], [None, False, True])
        self.assertEqual(result["user_message_present"], [True, True, False])
        self.assertEqual(result["cached_input_tokens_per_turn"], [None, 0, 15])
        self.assertNotIn("private question", json.dumps(result))

    def test_compaction_cost_and_tool_drift_are_visible_even_when_messages_match(self):
        record = export([[], []], {})
        calls = record["stages"][0]["transcript"]["calls"]
        calls[0].update(call_seq=1, call_state="failed", attempt=1)
        calls[1].update(call_seq=3, attempt=2, history_stubbing={"count": 1},
                        usage={"input_tokens": 12, "cached_input_tokens": 0})
        calls[1]["request"]["tools"] = [{"description": "private schema"}]
        calls.insert(1, {"capture_scope": "compaction.1", "call_seq": 2,
                         "usage": {"input_tokens": 30, "cache_creation_input_tokens": 4}})
        result = benchmark.score(record)
        failed, compact, final = result["call_evidence"]
        self.assertEqual([row["sequence"] for row in result["call_evidence"]], [1, 2, 3])
        self.assertEqual(failed["state"], "failed")
        self.assertIsNone(failed["usage"]["input_tokens"])
        self.assertEqual(compact["kind"], "compaction")
        self.assertEqual(compact["usage"]["cache_creation_input_tokens"], 4)
        self.assertEqual(final["retained_prefix_messages"], final["previous_messages"])
        self.assertTrue(final["tools_changed"])
        self.assertTrue(final["stubbing_changed"])
        self.assertFalse(final["reduction_changed"])
        self.assertEqual(result["cached_input_tokens_per_turn"], [None, 0])
        self.assertNotIn("private schema", json.dumps(result))

    def test_refuse_redacted_or_partial_history(self):
        record = export([[], []], {})
        record["redaction"] = "public"
        with self.assertRaisesRegex(ValueError, "redaction"):
            benchmark.score(record)
        record["redaction"] = "full"
        record["stages"][0]["transcript"]["calls"].pop()
        with self.assertRaisesRegex(ValueError, "calls all"):
            benchmark.score(record)


if __name__ == "__main__":
    unittest.main()

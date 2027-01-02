import http.server
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest import mock

SOURCE = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(SOURCE / "scripts/evals"))
from test_suites import commit  # noqa: E402

LADDER = ["inference-config", "agent-config", "datastore-and-acp", "agent-delegation"]
CONTAINED = {
    "hygiene-smoke": [("core_data_tables_totals", "core-data-tables-totals", "train"),
                      ("add_chart_keep_css", "add-chart-keep-css", "train")],
    "workflows": [("nightly", "nightly", "validation")],
}
LADDER_CASES = [(case, case, "train") for case in ("case-a", "case-b")]
SUITES = {
    "inference-config": [("val_minimal_limits", "val-minimal-limits", "validation")],
    "agent-config": [("cursor_grants_list_only", "cursor-no-host-tools", "validation")],
    "datastore-and-acp": [], "agent-delegation": [], **CONTAINED,
}
SECRET_URL = "http://127.0.0.1:{port}/v1"
MODEL = "inkling-2-mini"

FAKE_LADDER = r'''#!/usr/bin/env python3
import json, os, pathlib, sys
env = os.environ
home = pathlib.Path(env["GENTS_EVAL_HOME"])
home.mkdir(parents=True, exist_ok=True)
print("ladder sees", json.load(open(env["GENTS_EVAL_TARGET_FILE"]))["inference_backends"][0]["endpoint"])
selection = sys.argv[1]
record = {key: env.get(key) for key in ["GENTS_EVAL_SUITES_DIR", "GENTS_EVAL_TEMPERATURE", "GENTS_EVAL_TOP_P", "GENTS_EVAL_SPLITS", "GENTS_EVAL_TARGET", "GENTS_EVAL_SHARD", "GENTS_EVAL_PORT", "GENTS_EVAL_COMMAND_EXECUTION", "GENTS_EVAL_SEED_BASE", "GENTS_EVAL_AGENT_MEMORY"]}
record["argv"] = sys.argv[1:]
with open(env["RECORD"], "a") as stream:
    stream.write(json.dumps(record) + "\n")
if env.get("STOP_ENDPOINT"):
    pathlib.Path(env["STOP_ENDPOINT"]).write_text("stop")
(home / "server.log").write_text("backend " + env["ENDPOINT_FOR_LOG"] + "\n")
if env.get("LINGER_PID"):
    import subprocess
    subprocess.Popen([sys.executable, "-c", "import os, signal, sys, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); open(sys.argv[1], 'w').write(str(os.getpid())); time.sleep(600)", env["LINGER_PID"]])
    import time
    while not pathlib.Path(env["LINGER_PID"]).exists():
        time.sleep(0.05)
sys.path.insert(0, str(pathlib.Path(__file__).parent))
import suites as registry
root = pathlib.Path(__file__).resolve().parents[2]
matrix = registry.matrix(root, registry.located())
index, total = map(int, env["GENTS_EVAL_SHARD"].split("/"))
plan = json.loads(env.get("LADDER_CLASSES", "{}"))
suites = {s["id"]: s for s in matrix["suites"]}
runs = [(suite, plan.get(suite, {"case-a": "pass,pass,pass", "case-b": "pass,fail,pass"})) for suite in matrix["default"][index - 1::total]]
if env.get("HANG_SUITE") in [suite for suite, _ in runs]:
    import time
    time.sleep(60)
for suite, cases in runs:
    run = home / f"eval/runs/ladder-{suite}-abc-live-ci-train-1"
    run.mkdir(parents=True)
    slots, trials = [], {}
    for case_id, classes in cases.items():
        for index, cls in enumerate(classes.split(",")):
            trial_id = f"{case_id}-t{index}"
            slots.append({"case_id": case_id, "trial_index": index, "class": cls,
                          "score_bp": 10000 if cls == "pass" else 0,
                          "verdicts": [] if cls == "pass" else [{"stage_id": "configure", "check": "crew_spec_match", "kind": "failed", "detail": "27 of 28 requirements met"}],
                          "latest": {"trial_id": trial_id, "stages": [{"stage_id": "configure", "terminal_state": "completed"}, {"stage_id": "reentry", "terminal_state": "completed"}],
                                     "usage": {"database_ms": 42 + index}, "subject_usage": {"wall_ms": 1000 + index, "model_ms": 700, "tool_ms": 0}}})
            trials[trial_id] = {"live": {"observed_at": "2026-12-02T00:00:00Z", "elapsed_secs": 100 + index, "model_turns": 12, "tool_calls": 14, "failed_tool_calls": 1,
                                         "documents": {"Agent": 2}, "tools": {"config": {"calls": 14, "failed": 1}},
                                         "stages": {"configure": {"checks": [{"raw": {"unmet": [] if cls == "pass" else ["scout tools host.files.mode"]}}]}}}}
    if env.get("DUPLICATE_LADDER_CASE") == suite:
        slots = slots[:3] * 2
    definition_id = suites[suite]["definition_id"]
    view = {"report": {"run": {"run_id": run.name, "split": "train", "seed_base": int(env["GENTS_EVAL_SEED_BASE"]), "definition": {"definition_id": definition_id}},
                       "cells": [{"cell_id": "engineer", "slots": slots, "usage": {"input_tokens": 1000, "output_tokens": 50}}]}, "trials": trials}
    if env.get("PARTIAL_USAGE") and suite == "agent-config":
        del view["report"]["cells"][0]["usage"]["output_tokens"]
    (run / "report.json").write_text(json.dumps(view))
if env.get("HANG_AFTER_GRADES"):
    import signal
    signal.pause()
sys.exit(int(env.get("LADDER_EXIT", "0")))
'''

FAKE_CONTAINER = r'''#!/usr/bin/env python3
import json, os, pathlib, sys
env = os.environ
command, args = sys.argv[1], sys.argv[2:]
options = {}
if "--target-sampling" in args:
    options["--target-sampling"] = True
    args.remove("--target-sampling")
for flag, value in zip(args[::2], args[1::2]):
    options.setdefault(flag, []).append(value)
run_dir = pathlib.Path(env["GENTS_EVAL_CONTAINER_ROOT"]) / options["--name"][0]


def summarize(states):
    slots = []
    for suite, case_id, split, index, cls in json.loads((run_dir / "plan.json").read_text()):
        state = states.get(cls, "done")
        slot = f"{suite}.{case_id}.t{index}"
        entry = {"slot": slot, "suite": suite, "case_id": case_id, "split": split, "trial_index": index,
                 "state": state, "attempts": 1}
        if state == "done":
            usage = {} if env.get("NO_USAGE") else {"input_tokens": 1000, "output_tokens": 50}
            entry.update({"class": cls, "score_bp": 10000 if cls == "pass" else 0, **usage,
                          "verdicts": [] if cls == "pass" else [{"stage_id": "both", "check": "crew_spec_match", "kind": "failed", "detail": "1 of 2 requirements met"}]})
            if suite == "agent-config" and case_id == "cursor-no-host-tools" and cls == "fail":
                entry["verdicts"][0]["stage_id"] = "configure"
            export = run_dir / "slots" / slot / "attempts/1/eval"
            report = export / "home/eval/runs/run-1/report.json"
            report.parent.mkdir(parents=True, exist_ok=True)
            latest = {"trial_id": "t", "usage": {"database_ms": 82}, "subject_usage": {"wall_ms": 8000, "model_ms": 5500, "tool_ms": None}}
            run = {"seed_base": int((run_dir / "seed-base").read_text()) + index,
                   "run_id": "run-1", "trials_per_case": 1, "split": split}
            trial = {"case_id": case_id, "trial_index": 0, "latest": latest, "class": cls, "score_bp": entry["score_bp"]}
            live = {"observed_at": "2026-12-02T00:00:00Z", "tool_calls": 7, "model_turns": 4,
                    "elapsed_secs": 11, "input_tokens": 900, "output_tokens": 40,
                    "tools": {"config": {"calls": 2, "failed": 1}}, "failed_tool_calls": 1}
            if index == 0 and env.get("MISMATCH_GRADE"):
                trial["class"] = "fail"
            if index == 0 and env.get("STALE_REPORT"):
                run["run_id"] = "other-run"
            if index == 0 and env.get("OTHER_SPLIT"):
                run["split"] = "other"
            if index != 0 or not env.get("MISSING_REPORT"):
                report.write_text(json.dumps({"report": {"run": run, "cells": [{"cell_id": "engineer", "slots": [trial]}]},
                                              "trials": {"t": {"live": live}}}))
            (run_dir / "slots" / slot / "state.json").write_text(json.dumps({"state": "done", "run_id": "run-1", "export": str(export)}))
        if env.get("WRONG_SPLIT"):
            entry["split"] = "held_out"
        if env.get("PARTIAL_USAGE") and index == 0:
            entry.pop("output_tokens")
            entry["input_tokens"] = 0
        if env.get("REPEAT_INDEX"):
            entry["trial_index"] = 0
        slots.append(entry)
        if env.get("DUPLICATE_CASE") == case_id:
            slots.append(entry)
    totals = {"slots": len(slots), "unfinished": sum(s["state"] != "done" for s in slots),
              "input_tokens": sum(s.get("input_tokens", 0) for s in slots), "output_tokens": sum(s.get("output_tokens", 0) for s in slots)}
    mode = env.get("FAKE_MODE") or (run_dir / "mode").read_text()
    suites_commit = json.loads(env.get("CASE_SUITES_COMMITS", "{}")).get(slots[0]["case_id"] if slots else None, env.get("SUITES_REVISION", "def"))
    (run_dir / "summary.json").write_text(json.dumps({"command_execution": mode, "results": "unauthenticated",
                                                      "target_sampling": "--target-sampling" in (run_dir / "flags").read_text() and not env.get("IGNORE_SAMPLING"),
                                                      "image_commit": env.get("IMAGE_COMMIT", "abc"),
                                                      "suites_commit": suites_commit, "divergences": [],
                                                      "totals": totals, "slots": slots}))
    (run_dir / "orchestrator.pid").unlink(missing_ok=True)


if command == "start":
    if env.get("FAIL_START"):
        sys.exit(2)
    run_dir.mkdir(parents=True)
    target = json.load(open(options["--target"][0]))
    record = {"argv": sys.argv[1:], "host": env.get("GENTS_EVAL_CONTAINER_HOST"), "endpoint": target["inference_backends"][0]["endpoint"],
              "provider_kind": target["inference_backends"][0]["provider_kind"]}
    plan = []
    classes = json.loads(env.get("SUITE_CLASSES", "{}"))
    if "--case" in options:
        import suites
        suite_id = options["--suite"][0]
        definition = pathlib.Path(suites.suite(options["--suites-dir"][0], suite_id)["directory"])
        cases = json.loads((definition / "pack_config.json").read_text())["eval_definitions"][0]["cases"]
        selected = []
        for path in cases:
            case = json.loads((definition / path).read_text())
            if case["case_id"] in options["--case"] and case["split"] in options["--splits"][0].split():
                selected.append((path, case))
        record["cases"] = [path for path, _ in selected]
        _, case = selected[0]
        grades = json.loads(env.get("CASE_CLASSES", "{}")).get(case["case_id"], env.get("CLASSES", ""))
        for index, cls in enumerate(c for c in grades.split(",") if c):
            plan.append([suite_id, case["case_id"], case["split"], index, cls])
    else:
        import suites
        for case in suites.cases(options["--suites-dir"][0]):
            suite = case["suite"]
            if suite not in options["--suite"] or suite == env.get("OMIT_SUITE") or case["split"] == "held_out":
                continue
            if case["case_id"] == env.get("OMIT_CASE"):
                continue
            for index in range(int(options["--trials"][0])):
                plan.append([suite, case["case_id"], case["split"], index, classes.get(suite, "pass")])
    with open(env["RECORD"], "a") as stream:
        stream.write(json.dumps(record) + "\n")
    (run_dir / "plan.json").write_text(json.dumps(plan))
    (run_dir / "mode").write_text(options["--command-execution"][0])
    (run_dir / "flags").write_text(" ".join(options))
    (run_dir / "seed-base").write_text(options["--seed-base"][0])
    (run_dir / "logs/slot").mkdir(parents=True)
    (run_dir / "logs/slot/attempt-1.log").write_text("relay to " + env["ENDPOINT_FOR_LOG"] + "\n")
    if env.get("STOP_ENDPOINT"):
        pathlib.Path(env["STOP_ENDPOINT"]).write_text("stop")
    (run_dir / "orchestrator.pid").write_text("1")
    if not env.get("HANG"):
        summarize({"hang": "timed out"})
elif command == "stop":
    with open(env["RECORD"], "a") as stream:
        stream.write(json.dumps({"argv": sys.argv[1:]}) + "\n")
    summarize({"hang": "stopped"})
'''

FAKE_GENTS = r'''#!/usr/bin/env python3
import json, os, sys
print(json.dumps({"argv": sys.argv[1:], "requests": [{"prompt": "uses " + os.environ["ENDPOINT_FOR_LOG"]}]}))
'''


class Models(http.server.BaseHTTPRequestHandler):
    served = [MODEL]
    stop_file = None

    def do_GET(self):
        if self.stop_file and pathlib.Path(self.stop_file).exists():
            self.send_error(503)
            return
        body = json.dumps({"data": [{"id": name} for name in self.served]}).encode()
        self.send_response(200 if self.path == "/v1/models" else 404)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


class LiveEngineerEvalTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = pathlib.Path(temporary.name)
        scripts = self.root / "repo/scripts/evals"
        scripts.mkdir(parents=True)
        for name in ("live_engineer_eval.py", "suites.py", "release_evidence.py"):
            shutil.copy(SOURCE / "scripts/evals" / name, scripts)
        self.suites = self.root.resolve() / "suites"
        self.write_suites(self.suites, SUITES)
        self.ladder = self.root.resolve() / "ladder"
        self.write_suites(self.ladder, {suite: LADDER_CASES for suite in LADDER})
        (self.ladder / "matrix.json").write_text(json.dumps({"default": LADDER}))
        (self.suites / "matrix.json").write_text(json.dumps({"default": LADDER}))
        (scripts / "fake_ladder.py").write_text(FAKE_LADDER)
        (scripts / "run-ladder.sh").write_text('exec "$PYTHON" "$(dirname "$0")/fake_ladder.py" "$@"\n')
        (scripts / "fake_container.py").write_text(FAKE_CONTAINER)
        (scripts / "run-container.sh").write_text('exec "$PYTHON" "$(dirname "$0")/fake_container.py" "$@"\n')
        self.gents = self.root / "gents"
        self.gents.write_text(FAKE_GENTS)
        self.gents.chmod(0o755)
        self.out = self.root / "work/out"
        self.runs = self.root / "runs"
        self.record = self.root / "record.json"
        self.stop = self.root / "stop"
        handler = type("Handler", (Models,), {"stop_file": str(self.stop)})
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.url = SECRET_URL.format(port=self.server.server_address[1])

    def write_suites(self, directory, registered):
        for suite_id, cases in registered.items():
            suite = directory / suite_id.replace("-", "_")
            (suite / "cases").mkdir(parents=True)
            (suite / "suite.json").write_text(json.dumps({"id": suite_id, "title": suite_id, "coverage": []}))
            (suite / "pack_config.json").write_text(json.dumps({"eval_definitions": [{
                "definition_id": f"{suite_id}-definition", "cases": [f"./cases/{stem}.json" for stem, _, _ in cases]}]}))
            for stem, case_id, split in cases:
                (suite / f"cases/{stem}.json").write_text(json.dumps({"case_id": case_id, "split": split, "stages": []}))

    def drive(self, *arguments, **environment):
        env = dict(os.environ, GENTS_CI_LIVE_MODEL_BASE_URL=self.url, GENTS_CI_LIVE_MODEL_NAME=MODEL,
                   RECORD=str(self.record), ENDPOINT_FOR_LOG=self.url, PYTHON=sys.executable, LIVE_EVAL_POLL_SECS="0.1",
                   GENTS_EVAL_SUITES_DIR=str(self.suites), GITHUB_SHA="abc")
        env.update(environment)
        env = {key: value for key, value in env.items() if value is not None}
        script = self.root / "repo/scripts/evals/live_engineer_eval.py"
        return subprocess.run([sys.executable, str(script), *arguments], env=env, capture_output=True, text=True)

    def contained(self, scope, *arguments, **environment):
        return self.drive("run", "--scope", scope, "--out", str(self.out), "--image", "gents-eval:abc",
                          "--container-root", str(self.runs), *arguments, **environment)

    def run_eval(self, classes, *arguments, **environment):
        return self.contained("case", *arguments, CLASSES=classes, **environment)

    def records(self):
        return [json.loads(line) for line in self.record.read_text().splitlines()]

    def result(self):
        return json.loads((self.out / "result.json").read_text())

    def test_the_flag_names_the_suites_directory_each_launcher_reads_over_the_environment(self):
        other = self.root.resolve() / "other-suites"
        self.write_suites(other, {
            **SUITES,
            "agent-config": LADDER_CASES,
            "datastore-and-acp": [("data", "data", "train")],
            "agent-delegation": [("delegate", "delegate", "train")],
            "only-here": [("extra", "extra", "train")],
        })
        (other / "matrix.json").write_text(json.dumps({"default": ["agent-config"]}))
        result = self.contained("suites", "--trials", "1", "--suites-dir", str(other))
        self.assertEqual(result.returncode, 0, result.stderr)
        argv = self.records()[0]["argv"]
        self.assertEqual(argv[argv.index("--suites-dir") + 1], str(other))
        self.assertIn("only-here", [argv[i + 1] for i, flag in enumerate(argv) if flag == "--suite"])
        self.record.unlink()
        shutil.rmtree(self.out.parent)
        result = self.run_full("--shards", "1", "--suites-dir", str(other))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual({record["GENTS_EVAL_SUITES_DIR"] for record in self.records()}, {str(other)})
        self.assertEqual([row["rung"] for row in self.result()["rungs"]], ["agent-config"])

    def test_the_environment_names_the_suites_directory_handed_to_each_launcher(self):
        result = self.run_eval("pass,pass,pass")
        self.assertEqual(result.returncode, 0, result.stderr)
        argv = self.records()[0]["argv"]
        self.assertEqual(argv[argv.index("--suites-dir") + 1], str(self.suites))
        self.record.unlink()
        shutil.rmtree(self.out.parent)
        self.assertEqual(self.run_full().returncode, 0)
        self.assertEqual({record["GENTS_EVAL_SUITES_DIR"] for record in self.records()}, {str(self.ladder)})

    def test_a_run_without_a_suites_directory_is_a_harness_error_and_starts_nothing(self):
        for scope in (self.run_full, lambda **environment: self.contained("suites", **environment)):
            result = scope(GENTS_EVAL_SUITES_DIR=None)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertEqual(self.result()["outcome"], "error")
            self.assertIn("pass --suites-dir DIR or set GENTS_EVAL_SUITES_DIR", self.result()["reason"])
            self.assertFalse(self.record.exists())
        self.assertEqual(self.drive("probe", "--out", str(self.out), GENTS_EVAL_SUITES_DIR=None).returncode, 0)

    def test_smoke_runs_only_its_fixed_cases_and_keeps_evidence(self):
        result = self.contained("smoke", CLASSES="pass,fail,pass")
        self.assertEqual(result.returncode, 0, result.stderr)
        report = self.result()
        self.assertEqual((report["gents_revision"], report["suites_revision"]), ("abc", "def"))
        self.assertEqual({run["suites_revision"] for run in report["smoke_runs"]}, {"def"})
        self.assertEqual(report["smoke_evidence"], "graded_pass")
        self.assertEqual(report["sampling"], "target defaults (no override)")
        self.assertEqual(len(report["trials_detail"]), 9)
        self.assertEqual(report["trials_detail"][0]["tools"]["config"]["failed"], 1)
        expected = {
            "inference-config/val-minimal-limits",
            "agent-config/cursor-no-host-tools",
            "hygiene-smoke/core-data-tables-totals",
        }
        self.assertEqual(set(report["cases"]), expected)
        for record in self.records():
            self.assertIn("--target-sampling", record["argv"])
            self.assertIn("--case", record["argv"])
            self.assertNotIn("--definition", record["argv"])
        self.assertEqual([record["cases"] for record in self.records()], [
            ["./cases/val_minimal_limits.json"],
            ["./cases/cursor_grants_list_only.json"],
            ["./cases/core_data_tables_totals.json"],
        ])
        self.assertTrue(all(case["verdict"] == "pass" for case in report["cases"].values()))

    def test_smoke_qualification_needs_a_week_and_a_separate_failed_agent_case(self):
        agent_failure = json.dumps({"cursor-no-host-tools": "fail,pass,fail"})
        result = self.contained("smoke", "--job-started", "1767225600", CLASSES="pass,pass,pass",
                                GITHUB_EVENT_NAME="schedule", GITHUB_REF="refs/heads/main",
                                GITHUB_RUN_ID="1", GITHUB_RUN_ATTEMPT="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        week = []
        for day in range(1, 8):
            report = self.result()
            source = report["smoke_source"]
            self.assertEqual(source["started_utc"], "2026-01-01")
            source.update(run_id=str(day), started_utc=f"2026-01-0{day}")
            path = self.root / f"{day}.json"
            path.write_text(json.dumps(report))
            week.append(str(path))
        shutil.rmtree(self.out)
        result = self.contained("smoke", CLASSES="pass,pass,pass", CASE_CLASSES=agent_failure,
                                GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_RUN_ID="8", GITHUB_RUN_ATTEMPT="1")
        self.assertEqual(result.returncode, 1, result.stderr)
        control = self.out / "result.json"

        def qualify(*args):
            return self.drive("qualify-smoke", *week, "--denied-control", str(control), *args)

        self.assertIn("separate Gents revision", qualify().stderr)
        shutil.rmtree(self.out)
        result = self.contained("smoke", CLASSES="pass,pass,pass", CASE_CLASSES=agent_failure,
                                GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_RUN_ID="9", GITHUB_RUN_ATTEMPT="1",
                                GITHUB_SHA="def", IMAGE_COMMIT="def")
        self.assertEqual(result.returncode, 1, result.stderr)
        result = qualify()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["false_failure_rate"], 0)
        original = control.read_text()
        for missing in ("configure", "config"):
            with self.subTest(missing=missing):
                rejected = json.loads(original)
                for row in rejected["trials_detail"]:
                    if row["case_id"] == "cursor-no-host-tools" and row["trial_index"] == 0:
                        if missing == "configure":
                            row["failed_verdicts"] = ["exercise/final_message_matches: missing numbered steps"]
                        else:
                            row["tools"]["config"]["failed"] = 0
                            row["failed_tool_calls"] = 0
                control.write_text(json.dumps(rejected))
                self.assertIn("denied control", qualify().stderr)
        control.write_text(original)
        daily = json.loads(path.read_text())
        for field, value in (("reasoning_effort", "low"), ("command_execution", "off"),
                             ("isolation", "shared"), ("smoke_runs", daily["smoke_runs"][:-1]),
                             ("smoke_runs", daily["smoke_runs"][:2] + daily["smoke_runs"][:1]),
                             ("smoke_runs", [{**run, "stopped_at_deadline": True} for run in daily["smoke_runs"]]),
                             ("smoke_runs", [{**run, "target_sampling": False} for run in daily["smoke_runs"]]),
                             ("smoke_source", {**daily["smoke_source"], "sha": "def"})):
            with self.subTest(field=field, value=value):
                path.write_text(json.dumps({**daily, field: value}))
                self.assertNotEqual(qualify().returncode, 0)
        path.write_text(json.dumps(daily))
        failure = self.result()
        failure["smoke_source"] = json.loads(path.read_text())["smoke_source"]
        failure["gents_revision"] = "abc"
        for run in failure["smoke_runs"]:
            run["gents_revision"] = "abc"
        path.write_text(json.dumps(failure))
        self.assertIn("classify each failed run", qualify().stderr)
        result = qualify("--false-failure", "7")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["false_failure_rate"], 1 / 7)
        self.assertIn("classify each failed run", qualify("--false-failure", "7", "--regression", "7").stderr)
        self.assertIn("classify each failed run", qualify("--regression", "7", "--regression", "7").stderr)
        failure["smoke_source"]["started_utc"] = "2026-01-08"
        path.write_text(json.dumps(failure))
        self.assertIn("seven consecutive", qualify("--regression", "7").stderr)
        failure["smoke_source"]["started_utc"] = "2026-01-07"
        failure["trials_detail"][0]["trial_index"] = 1
        path.write_text(json.dumps(failure))
        self.assertIn("duplicate trial index", qualify("--regression", "7").stderr)
        failure["trials_detail"][0]["trial_index"] = 0
        path.write_text(json.dumps(failure))
        control.write_text(pathlib.Path(week[0]).read_text())
        self.assertIn("denied control", qualify("--regression", "7").stderr)

    def test_smoke_requires_retained_grades_for_the_requested_revision(self):
        for override, evidence in [("STALE_REPORT", "incomplete"), ("OTHER_SPLIT", "incomplete"),
                                   ("MISSING_REPORT", "incomplete"), ("MISMATCH_GRADE", "incomplete"),
                                   ("GITHUB_SHA", "unknown_revision")]:
            with self.subTest(override=override):
                shutil.rmtree(self.out, ignore_errors=True)
                run = self.contained("smoke", CLASSES="pass,pass,pass", **{override: "1"})
                self.assertEqual(run.returncode, 1, run.stderr)
                self.assertEqual(self.result()["smoke_evidence"], evidence)

    def test_smoke_requires_the_registered_split_and_confirmed_sampling(self):
        for overrides in ({"WRONG_SPLIT": "1"}, {"IGNORE_SAMPLING": "1"}):
            with self.subTest(overrides=overrides):
                shutil.rmtree(self.out, ignore_errors=True)
                result = self.contained("smoke", CLASSES="pass,pass,pass", **overrides)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertEqual(self.result()["smoke_evidence"], "incomplete")

    def test_smoke_requires_a_majority_and_all_trials_for_each_case(self):
        result = self.contained("smoke", CLASSES="pass,pass,pass", CASE_CLASSES=json.dumps({
            "cursor-no-host-tools": "fail,pass,fail",
            "core-data-tables-totals": "pass,pass",
        }))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.result()["smoke_evidence"], "incomplete")
        cases = self.result()["cases"]
        self.assertEqual(cases["inference-config/val-minimal-limits"]["verdict"], "pass")
        self.assertEqual(cases["agent-config/cursor-no-host-tools"]["verdict"], "fail")
        self.assertEqual(cases["hygiene-smoke/core-data-tables-totals"]["verdict"], "incomplete")

    def test_smoke_distinguishes_a_graded_failure_from_unavailable_inference(self):
        result = self.contained("smoke", CLASSES="pass,pass,pass", GITHUB_RUN_ID="123",
                                CASE_CLASSES=json.dumps({"cursor-no-host-tools": "fail,pass,fail"}))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.result()["smoke_evidence"], "graded_failure")
        self.assertEqual(self.result()["smoke_source"]["run_id"], "123")
        result = self.drive("probe", "--scope", "smoke", "--out", str(self.out),
                            "--require-model", GENTS_CI_LIVE_MODEL_BASE_URL="")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.result()["smoke_evidence"], "model_unavailable")

    def test_smoke_cases_run_from_different_or_unknown_suites_revisions_fail(self):
        for commit_of_one_case in ("other", "def-dirty", None):
            with self.subTest(commit=commit_of_one_case):
                shutil.rmtree(self.out.parent, ignore_errors=True)
                result = self.contained("smoke", CLASSES="pass,pass,pass",
                                        CASE_SUITES_COMMITS=json.dumps({"cursor-no-host-tools": commit_of_one_case}))
                self.assertEqual(result.returncode, 1, result.stderr)
                report = self.result()
                self.assertTrue(all(case["verdict"] == "pass" for case in report["cases"].values()))
                self.assertEqual((report["gents_revision"], report["suites_revision"]), ("abc", None))
                self.assertEqual(report["smoke_evidence"], "unknown_revision")
                self.assertIn("suites revision", report["reason"])

    def test_smoke_requires_a_clean_known_revision_even_when_all_cases_agree(self):
        for revision in ("", "def-dirty", "unknown"):
            with self.subTest(revision=revision):
                shutil.rmtree(self.out.parent, ignore_errors=True)
                result = self.contained("smoke", CLASSES="pass,pass,pass", SUITES_REVISION=revision)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertEqual(self.result()["smoke_evidence"], "unknown_revision")

    def test_smoke_early_errors_render_summary_without_key_error(self):
        home = self.root / "existing-smoke-home"
        home.mkdir()
        scenarios = [
            ("missing_suites_dir", (), {"GENTS_EVAL_SUITES_DIR": None}, "pass --suites-dir DIR or set GENTS_EVAL_SUITES_DIR"),
            ("existing_home", ("--home", str(home)), {}, "fresh home"),
        ]
        for label, cli_args, env_overrides, expected_reason in scenarios:
            with self.subTest(scenario=label):
                shutil.rmtree(self.out.parent, ignore_errors=True)
                result = self.contained("smoke", *cli_args, **env_overrides)
                self.assertEqual(result.returncode, 1, result.stderr)
                report = self.result()
                self.assertEqual((report["outcome"], report["smoke_evidence"]), ("error", "harness_error"))
                self.assertIn(expected_reason, report["reason"])
                summary = (self.out / "summary.md").read_text()
                self.assertIn("Live Engineer smoke: ERROR", summary)
                self.assertIn("- Evidence: harness_error", summary)
                self.assertFalse(self.record.exists())

    def test_smoke_all_failed_contained_runs_classify_as_incomplete(self):
        scenarios = [
            ("start_failed", (), {"FAIL_START": "1"}),
            ("non_loopback", (), {"GENTS_CI_LIVE_MODEL_BASE_URL": self.url.replace("127.0.0.1", "localhost")}),
            ("immediate_deadline", ("--eval-timeout", "0"), {}),
        ]
        for label, cli_args, env_overrides in scenarios:
            with self.subTest(scenario=label):
                shutil.rmtree(self.out.parent, ignore_errors=True)
                result = self.contained("smoke", *cli_args, **env_overrides)
                self.assertEqual(result.returncode, 1, result.stderr)
                report = self.result()
                self.assertEqual((report["outcome"], report["smoke_evidence"]), ("fail", "incomplete"))
                self.assertEqual(report["cases"], {})
                self.assertIn("- Evidence: incomplete", (self.out / "summary.md").read_text())

    def test_smoke_endpoint_drop_after_start_marks_model_unavailable(self):
        for cli_args, expected_code, expected_outcome in [
            ((), 3, "skipped"),
            (("--require-model",), 1, "error"),
        ]:
            with self.subTest(require_model=bool(cli_args)):
                self.stop.unlink(missing_ok=True)
                shutil.rmtree(self.out.parent, ignore_errors=True)
                result = self.contained("smoke", *cli_args, CLASSES="fail,fail,fail", STOP_ENDPOINT=str(self.stop))
                self.assertEqual(result.returncode, expected_code, result.stderr)
                report = self.result()
                self.assertEqual((report["outcome"], report["smoke_evidence"]), (expected_outcome, "model_unavailable"))
                self.assertIn("after the run started", report["reason"])
                self.assertIn("- Evidence: model_unavailable", (self.out / "summary.md").read_text())

    def test_every_scope_records_the_revision_of_the_suites_checkout(self):
        self.assertEqual(self.run_full("--shards", "1").returncode, 0)
        self.assertIsNone(self.result()["suites_revision"], "suites outside a checkout have no revision")
        head = commit(self.suites.parent)
        for dirty in (False, True):
            with self.subTest(dirty=dirty):
                shutil.rmtree(self.out.parent)
                if dirty:
                    (self.ladder / "agent_config/vectors").mkdir()
                    (self.ladder / "agent_config/vectors/case-a.json").write_text("{}")
                result = self.run_full("--shards", "1")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.result()["suites_revision"], head + ("-dirty" if dirty else ""))
                self.assertIn(f"suites `{self.result()['suites_revision']}`", (self.out / "summary.md").read_text())
        shutil.rmtree(self.out.parent)
        self.assertEqual(self.run_eval("pass,pass,pass").returncode, 0)
        self.assertEqual(self.result()["suites_revision"], "def", "a contained run records the commit its launcher read")

    def test_probe_reports_a_served_model(self):
        result = self.drive("probe", "--out", str(self.out))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((self.out / "result.json").exists())

    def test_probe_skips_without_a_configured_endpoint(self):
        result = self.drive("probe", "--out", str(self.out), GENTS_CI_LIVE_MODEL_BASE_URL="")
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertEqual(self.result()["outcome"], "skipped")
        self.assertIn("GENTS_CI_LIVE_MODEL_BASE_URL is not set", self.result()["reason"])

    def test_required_probe_fails_without_a_configured_endpoint(self):
        result = self.drive("probe", "--out", str(self.out), "--require-model",
                            GENTS_CI_LIVE_MODEL_BASE_URL="")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.result()["outcome"], "error")
        self.assertIn("GENTS_CI_LIVE_MODEL_BASE_URL is not set", self.result()["reason"])

    def test_probe_skips_an_unreachable_endpoint_and_redacts_it(self):
        self.stop.write_text("stop")
        result = self.drive("probe", "--out", str(self.out))
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertIn("unreachable", self.result()["reason"])
        self.assertNotIn("127.0.0.1", (self.out / "result.json").read_text())
        self.assertIn("SKIPPED", (self.out / "summary.md").read_text())

    def test_probe_skips_an_endpoint_serving_another_model(self):
        result = self.drive("probe", "--out", str(self.out), GENTS_CI_LIVE_MODEL_NAME="other-model")
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertIn("does not serve other-model", self.result()["reason"])

    def test_the_case_runs_the_shipped_engineer_unrestricted_in_containers_and_records_it(self):
        result = self.run_eval("pass,fail,pass", "--seed-base", "3000")
        self.assertEqual(result.returncode, 0, result.stderr)
        verdict = self.result()
        self.assertEqual((verdict["outcome"], verdict["passes"], verdict["min_pass_rate"], verdict["model"]),
                         ("pass", 2, 0.5, MODEL))
        self.assertEqual(verdict["gents_revision"], "abc", "a contained run records the commit its image was built from")
        case = verdict["cases"]["hygiene-smoke/core-data-tables-totals"]
        self.assertEqual((case["planned"], case["finished"], case["passes"], case["pass_rate"], case["verdict"]),
                         (3, 3, 2, 0.6667, "pass"))
        self.assertEqual(case["pass_rate_95"], [0.2077, 0.9385])
        self.assertEqual((case["input_tokens_per_pass"], case["tool_calls_per_pass"]), (1000, 7))
        self.assertEqual((verdict["command_execution"], verdict["isolation"], verdict["results"]),
                         ("unrestricted", "a container per trial", "unauthenticated"))
        self.assertEqual((verdict["suite"], verdict["case_id"], verdict["subject"]),
                         ("hygiene-smoke", "core-data-tables-totals", "gents init --engineer"))
        self.assertEqual(verdict["tokens"], {"input": 3000, "output": 150})
        self.assertEqual(verdict["sampling"], "temperature 1.0, target top_p")
        self.assertEqual(verdict["seed_base"], 3000)
        self.assertEqual([row["seed"] for row in verdict["trials_detail"]], [3000, 3001, 3002])
        self.assertEqual(verdict["trials_detail"][0]["timings"], {"wall_ms": 8000, "model_ms": 5500, "tool_ms": None, "database_ms": 82})
        self.assertEqual(verdict["trials_detail"][0]["elapsed_secs"], 11)
        [record] = self.records()
        argv = record["argv"]
        option = lambda flag: argv[argv.index(flag) + 1]
        self.assertEqual((record["host"], record["provider_kind"]), ("local", "Vllm"))
        self.assertEqual((option("--suite"), option("--splits"), option("--trials"), option("--command-execution"), option("--image"),
                          option("--per-replica")), ("hygiene-smoke", "train validation held_out", "3", "unrestricted", "gents-eval:abc", "8"))
        self.assertEqual(record["cases"], ["./cases/core_data_tables_totals.json"])
        self.assertEqual(sorted(p.name for p in (self.out / "trials").iterdir()),
                         [f"hygiene-smoke.core-data-tables-totals.t{i}.report.json" for i in range(3)])
        self.assertTrue((self.out / "container/summary.json").is_file())
        self.assertEqual(list(self.runs.iterdir()), [], "the run's exports are removed once its record is kept")
        summary = (self.out / "summary.md").read_text()
        self.assertIn("Live Engineer eval: PASS", summary)
        self.assertIn("Command execution: unrestricted, isolation: a container per trial; results unauthenticated", summary)
        self.assertIn("at least 50% of 3 trials", summary)
        self.assertIn("| hygiene-smoke/core-data-tables-totals | 2 / 3 (3) | 67% (21%-94%) | 1000.0 / 50.0 | 7.0 |", summary)
        self.assertIn("both/crew_spec_match: 1 of 2 requirements met", summary)
        self.assertIn("| hygiene-smoke / core-data-tables-totals | 0 | 11 | 8000 | 5500 | - | 82 |", summary)

    def test_contained_report_preserves_failed_tool_counts_and_unknowns(self):
        from live_engineer_eval import contained_row, render_summary

        entry = {"suite": "example", "case_id": "sample", "trial_index": 1, "state": "done",
                 "attempts": 1, "class": "fail", "score_bp": 0}
        view = {"report": {"cells": [{"slots": [{"case_id": "sample", "latest": {"trial_id": "trial"}}]}]},
                "trials": {"trial": {"live": {}}}}
        result = {"scope": "suites", "outcome": "fail", "reason": "grader failure",
                  "subject": "shipped Engineer", "trials": 1}
        for live, expected, cell in [({}, None, "-"), ({"failed_tool_calls": 0}, 0, "0"),
                                     ({"failed_tool_calls": 2}, 2, "2")]:
            with self.subTest(live=live):
                view["trials"]["trial"]["live"] = live
                row = contained_row(entry, view)
                self.assertEqual(row["failed_tool_calls"], expected)
                summary = render_summary(dict(result, trials_detail=[row]))
                self.assertIn("Failed tool calls |", summary)
                trial_line = next(line for line in summary.splitlines() if line.startswith("| example / sample"))
                self.assertTrue(trial_line.endswith(f"| {cell} |"), trial_line)

    def test_trial_timings_handles_non_dict_usage_and_renders_all_none_rows(self):
        from live_engineer_eval import contained_row, render_summary, trial_row, trial_timings

        self.assertEqual(
            trial_timings({"subject_usage": "unexpected"}),
            {"wall_ms": None, "model_ms": None, "tool_ms": None, "database_ms": None},
        )
        self.assertEqual(
            trial_timings({"subject_usage": {"wall_ms": False, "model_ms": -1, "tool_ms": 0}, "usage": {"database_ms": -1}}),
            {"wall_ms": None, "model_ms": None, "tool_ms": 0, "database_ms": None},
        )
        unobserved_live = {"observed_at": "", "elapsed_secs": 0}
        ladder = trial_row(
            {"trial_index": 0, "class": "pass", "latest": {"trial_id": "t"}},
            {"t": {"live": unobserved_live}}, 1000,
        )
        self.assertIsNone(ladder["elapsed_secs"])
        contained = contained_row(
            {"suite": "example", "case_id": "sample", "trial_index": 0, "state": "done",
             "attempts": 1, "class": "pass", "score_bp": 10000},
            {"report": {"cells": [{"slots": [{"case_id": "sample", "latest": {"trial_id": "t"}}]}]},
             "trials": {"t": {"live": unobserved_live}}},
        )
        self.assertIsNone(contained["elapsed_secs"])
        row = {
            "suite": "example", "case_id": "sample", "trial_index": 0, "state": "timed out",
            "attempts": 1, "class": None, "score_bp": None,
            "tokens": {"input": None, "output": None},
            "timings": {"wall_ms": None, "model_ms": None, "tool_ms": None, "database_ms": None},
            "failed_verdicts": [],
        }
        summary = render_summary({
            "scope": "suites", "outcome": "fail", "reason": "timed out",
            "subject": "shipped Engineer", "trials": 1, "trials_detail": [row],
        })
        self.assertIn("| Suite / case | Trial | Live-stage elapsed (s) | Subject wall (ms) | Model turns (ms) | Tools (ms) | Database (ms) |", summary)
        self.assertIn("| example / sample | 0 | - | - | - | - | - |", summary)
        self.assertIn("Database time sums completed embedded reads, writes and transaction phases across the trial nodes while serving.", summary)

    def test_a_trial_without_provider_usage_reports_its_observed_tokens(self):
        result = self.run_eval("pass", "--trials", "1", NO_USAGE="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        case = self.result()["cases"]["hygiene-smoke/core-data-tables-totals"]
        self.assertEqual((case["input_tokens_per_pass"], case["output_tokens_per_pass"]), (900, 40))
        self.assertEqual(self.result()["tokens"], {"input": 900, "output": 40})

    def test_partial_usage_preserves_measured_zero_and_does_not_understate_totals(self):
        result = self.run_eval("pass,pass,pass", PARTIAL_USAGE="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        report = self.result()
        self.assertEqual(report["trials_detail"][0]["tokens"], {"input": 0, "output": None})
        self.assertEqual(report["tokens"], {"input": 2000, "output": None})
        case = report["cases"]["hygiene-smoke/core-data-tables-totals"]
        self.assertIsNone(case["output_tokens_per_pass"])
        self.assertIn("2000 input, unavailable output", (self.out / "summary.md").read_text())

    def test_minority_fails(self):
        result = self.run_eval("pass,fail,fail")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.result()["outcome"], "fail")
        self.assertIn("1 of 3 graded trials passed", self.result()["reason"])

    def test_single_case_rejects_a_repeated_trial_index(self):
        result = self.run_eval("pass,pass,pass", REPEAT_INDEX="1")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("unexpected trial identities", self.result()["reason"])

    def test_missing_or_unfinished_trials_fail_even_when_the_present_ones_pass(self):
        result = self.run_eval("pass,pass")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("1 of 3 planned trials have no grade", self.result()["reason"])
        shutil.rmtree(self.out)
        result = self.run_eval("pass,pass,hang")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("1 of 3 planned trials have no grade", self.result()["reason"])

    def test_a_launcher_that_does_not_start_is_a_harness_error(self):
        result = self.run_eval("pass", FAIL_START="1")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.result()["outcome"], "error")
        self.assertIn("run-container.sh start exited 2", self.result()["reason"])

    def test_a_run_under_another_mode_is_refused(self):
        result = self.run_eval("pass,pass,pass", FAKE_MODE="off")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("recorded command execution 'off'", self.result()["reason"])

    def test_a_contained_run_needs_a_loopback_endpoint(self):
        result = self.run_eval("pass,pass,pass", GENTS_CI_LIVE_MODEL_BASE_URL=self.url.replace("127.0.0.1", "localhost"))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("must be http://127.0.0.1:<port>/v1", self.result()["reason"])
        self.assertFalse(self.record.exists())

    def test_a_contained_scope_needs_an_image(self):
        result = self.drive("run", "--scope", "case", "--out", str(self.out))
        self.assertEqual(result.returncode, 2)
        self.assertIn("needs --image", result.stderr)

    def test_endpoint_lost_during_the_run_is_not_evidence(self):
        result = self.run_eval("fail,fail,fail", STOP_ENDPOINT=str(self.stop))
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertEqual(self.result()["outcome"], "skipped")
        self.assertIn("after the run started", self.result()["reason"])

    def test_required_run_fails_if_the_endpoint_is_lost(self):
        result = self.run_eval("fail,fail,fail", "--require-model", STOP_ENDPOINT=str(self.stop))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.result()["outcome"], "error")
        self.assertIn("after the run started", self.result()["reason"])

    def test_artifacts_never_carry_the_endpoint(self):
        self.run_eval("pass,pass,pass")
        for path in self.out.rglob("*"):
            if path.is_file():
                self.assertNotIn(self.url, path.read_text(), path)
        self.assertIn("<model endpoint>", (self.out / "container/logs/slot/attempt-1.log").read_text())

    def test_suites_run_every_suite_outside_the_ladder_and_record_each_rate(self):
        result = self.contained("suites", "--trials", "1",
                                SUITE_CLASSES=json.dumps({"hygiene-smoke": "fail"}))
        self.assertEqual(result.returncode, 0, result.stderr)
        verdict = self.result()
        argv = self.records()[0]["argv"]
        self.assertEqual([argv[i + 1] for i, flag in enumerate(argv) if flag == "--suite"], sorted(CONTAINED))
        self.assertNotIn("--definition", argv)
        rows = {row["suite"]: row for row in verdict["suites"]}
        self.assertEqual(rows["hygiene-smoke"], {"suite": "hygiene-smoke", "trials": 2, "finished": 2, "passes": 0,
                                                  "pass_rate": 0.0, "pass_rate_95": [0.0, 0.6576]})
        self.assertEqual(verdict["cases"]["hygiene-smoke/core-data-tables-totals"]["verdict"], "fail")
        self.assertEqual(verdict["command_execution"], "unrestricted")
        self.assertIn("Live Engineer suites: PASS", (self.out / "summary.md").read_text())

    def test_suites_refuse_duplicate_grades_masking_an_absent_case(self):
        result = self.contained("suites", "--trials", "2", OMIT_CASE="add-chart-keep-css",
                                DUPLICATE_CASE="core-data-tables-totals")
        self.assertEqual(result.returncode, 1, result.stderr)
        report = self.result()
        self.assertEqual(report["missing_trials"], [
            ["hygiene-smoke", "add-chart-keep-css", "train", i] for i in range(2)])
        self.assertEqual(report["unexpected_trials"], [
            ["hygiene-smoke", "core-data-tables-totals", "train", i] for i in range(2)])

    def test_suites_reject_a_finished_trial_without_a_grade(self):
        result = self.contained("suites", "--trials", "1",
                                SUITE_CLASSES=json.dumps({"hygiene-smoke": "unknown"}))
        self.assertEqual(result.returncode, 1, result.stderr)
        verdict = self.result()
        self.assertEqual(verdict["outcome"], "fail")
        self.assertIn("trials did not finish with a grade", verdict["reason"])

    def test_suites_reject_a_selected_suite_without_any_trials(self):
        result = self.contained("suites", "--trials", "1", OMIT_SUITE="hygiene-smoke")
        self.assertEqual(result.returncode, 1, result.stderr)
        verdict = self.result()
        self.assertEqual(verdict["outcome"], "fail")
        self.assertIn("suites reported no trials: hygiene-smoke", verdict["reason"])

    def test_case_stopped_with_all_grades_is_not_a_pass(self):
        result = self.run_eval("pass,pass,pass", "--eval-timeout", "0", HANG="1")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.result()["passes"], 3)
        self.assertIn("deadline", self.result()["reason"])

    def test_suites_stopped_with_all_grades_are_not_a_pass(self):
        result = self.contained("suites", "--trials", "1", "--eval-timeout", "0", HANG="1")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("deadline", self.result()["reason"])

    def test_suites_stopped_at_the_deadline_fail_with_what_did_not_finish(self):
        result = self.contained("suites", "--trials", "1", "--eval-timeout", "1", HANG="1",
                                SUITE_CLASSES=json.dumps({"hygiene-smoke": "hang"}))
        self.assertEqual(result.returncode, 1, result.stderr)
        verdict = self.result()
        self.assertTrue(verdict["stopped_at_deadline"])
        self.assertEqual(self.records()[-1]["argv"][:1], ["stop"])
        self.assertIn("2 of 3 trials did not finish with a grade", verdict["reason"])
        stopped = next(row for row in verdict["trials_detail"] if row["suite"] == "hygiene-smoke")
        self.assertEqual(stopped["timings"], {"wall_ms": None, "model_ms": None, "tool_ms": None, "database_ms": None})
        self.assertIn("| hygiene-smoke / core-data-tables-totals | 0 | - | - | - |", (self.out / "summary.md").read_text())

    def run_full(self, *arguments, **environment):
        environment.setdefault("GENTS_EVAL_SUITES_DIR", str(self.ladder))
        return self.drive("run", "--scope", "ladder", "--out", str(self.out), "--gents", str(self.gents),
                          "--stagger", "0", *arguments, **environment)

    def test_expired_ladder_budget_never_starts_a_shard(self):
        result = self.run_full("--eval-timeout", "0", "--shards", "2")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertFalse(self.record.exists())
        verdict = self.result()
        self.assertEqual(verdict["launcher_exits"], [None, None])
        self.assertEqual(verdict["stopped_at_deadline"], 2)
        self.assertTrue(verdict["missing_trials"])

    def test_ladder_respects_a_budget_smaller_than_the_shard_count(self):
        result = self.run_full("--concurrency", "2")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.result()["shards"], 2)
        self.assertEqual(sorted((r["GENTS_EVAL_SHARD"], r["argv"][2]) for r in self.records()),
                         [("1/2", "1"), ("2/2", "1")])

    def test_ladder_distributes_the_remaining_trial_slots(self):
        result = self.run_full("--concurrency", "7", "--shards", "3")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(sorted((r["GENTS_EVAL_SHARD"], r["argv"][2]) for r in self.records()),
                         [("1/3", "3"), ("2/3", "2"), ("3/3", "2")])

    def test_ladder_passes_when_every_rung_meets_its_floor(self):
        result = self.run_full("--seed-base", "2000", GENTS_EVAL_AGENT_MEMORY="off")
        self.assertEqual(result.returncode, 0, result.stderr)
        verdict = self.result()
        self.assertEqual(verdict["outcome"], "pass")
        self.assertEqual((verdict["command_execution"], verdict["isolation"]), ("off", "embedded trials on the runner"))
        records = self.records()
        self.assertEqual(sorted(r["GENTS_EVAL_SHARD"] for r in records), ["1/4", "2/4", "3/4", "4/4"])
        self.assertEqual(len({r["GENTS_EVAL_PORT"] for r in records}), 4)
        self.assertEqual({r["GENTS_EVAL_SEED_BASE"] for r in records}, {"2000"})
        self.assertEqual({r["GENTS_EVAL_AGENT_MEMORY"] for r in records}, {"default"})
        self.assertTrue(all(r["argv"] == ["all", "3", "2"] and r["GENTS_EVAL_TEMPERATURE"] == "" and r["GENTS_EVAL_TOP_P"] == ""
                            and r["GENTS_EVAL_COMMAND_EXECUTION"] == "off" for r in records))
        rungs = {row["rung"]: row for row in verdict["rungs"]}
        self.assertEqual(rungs["agent-config"], {"rung": "agent-config", "cases": 2, "cases_meeting_threshold": 2,
                                             "passes": 5, "finished": 6, "verdict": "pass"})
        self.assertEqual(verdict["tokens"], {"input": 4000, "output": 200})
        first_trial = verdict["cases"]["agent-config/case-a"]["trials"][0]
        self.assertEqual(first_trial["seed"], 2000)
        self.assertEqual(first_trial["timings"], {"wall_ms": 1000, "model_ms": 700, "tool_ms": 0, "database_ms": 42})
        summary = (self.out / "summary.md").read_text()
        self.assertIn("Live Engineer ladder: PASS", summary)
        self.assertIn("| agent-config/case-a | 0 | 100 | 1000 | 700 | 0 | 42 |", summary)

    def test_ladder_rejects_duplicate_grades_masking_a_missing_case(self):
        run = self.run_full(DUPLICATE_LADDER_CASE="agent-config")
        self.assertEqual(run.returncode, 1, run.stderr)
        report = self.result()
        self.assertEqual(report["missing_trials"], [["agent-config", "case-b", "train", i] for i in range(3)])
        self.assertEqual(report["unexpected_trials"], [["agent-config", "case-a", "train", i] for i in range(3)])
        self.assertIn("3 missing and 3 unexpected grades", report["reason"])

    def test_ladder_reports_an_unavailable_total_when_one_rung_lacks_usage(self):
        result = self.run_full(PARTIAL_USAGE="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.result()["tokens"], {"input": 4000, "output": None})

    def test_ladder_records_a_case_below_threshold_without_failing_the_job(self):
        plan = {"datastore-and-acp": {"case-a": "pass,fail,fail", "case-b": "pass,pass,pass"}}
        result = self.run_full(LADDER_CLASSES=json.dumps(plan))
        self.assertEqual(result.returncode, 0, result.stderr)
        verdict = self.result()
        self.assertEqual(verdict["cases"]["datastore-and-acp/case-a"]["verdict"], "fail")
        self.assertEqual(verdict["cases"]["agent-config/case-a"]["verdict"], "pass")
        summary = (self.out / "summary.md").read_text()
        self.assertIn("`datastore-and-acp` / `case-a`: 1 of 3 finished passed", summary)
        self.assertTrue((self.out / "trials/datastore-and-acp-case-a-1.json").is_file())

    def test_ladder_fails_when_a_rung_collapses(self):
        plan = {"agent-config": {"case-a": "fail,fail,fail", "case-b": "fail,fail,pass"}}
        result = self.run_full(LADDER_CLASSES=json.dumps(plan))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("agent-config passed 1 of 6 finished trials (floor 50%)", self.result()["reason"])

    def test_an_empty_ladder_is_refused_before_any_launcher_starts(self):
        (self.ladder / "matrix.json").write_text(json.dumps({"default": []}))
        result = self.run_full()
        self.assertEqual(result.returncode, 1, result.stderr)
        verdict = self.result()
        self.assertEqual(verdict["outcome"], "error")
        self.assertIn("default list names no suite", verdict["reason"])
        self.assertNotIn("rungs", verdict)
        self.assertFalse(self.record.exists(), "no launcher started")

    def test_ladder_does_not_pass_when_a_launcher_fails_or_no_rung_is_graded(self):
        result = self.run_full(LADDER_EXIT="7")
        self.assertEqual(result.returncode, 1, result.stderr)
        verdict = self.result()
        self.assertEqual(verdict["outcome"], "fail")
        self.assertTrue(all(row["verdict"] == "pass" for row in verdict["rungs"]))
        self.assertIn("a ladder launcher exited 7", verdict["reason"])
        shutil.rmtree(self.out.parent)
        self.record.unlink()
        ungraded = self.run_full(LADDER_CLASSES=json.dumps({suite: {} for suite in LADDER}))
        self.assertEqual(ungraded.returncode, 1, ungraded.stderr)
        verdict = self.result()
        self.assertEqual(verdict["outcome"], "fail")
        self.assertIn("no rung was graded", verdict["reason"])

    def test_a_suites_checkout_whose_git_status_fails_is_a_harness_error(self):
        commit(self.suites.parent)
        (self.suites.parent / ".git/index").write_bytes(b"not an index")
        result = self.run_full("--shards", "1")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.result()["outcome"], "error")
        self.assertIn("git status failed", self.result()["reason"])
        self.assertFalse(self.record.exists(), "no launcher started")

    def test_ladder_stopped_after_all_grades_is_not_a_pass(self):
        result = self.run_full("--shards", "1", "--eval-timeout", "5", HANG_AFTER_GRADES="1")
        verdict = self.result()
        self.assertEqual(verdict["stopped_at_deadline"], 1)
        self.assertEqual(verdict["missing_trials"], [])
        self.assertTrue(all(row["verdict"] == "pass" for row in verdict["rungs"]))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(verdict["outcome"], "fail")
        self.assertIn("launcher stopped at the deadline", verdict["reason"])

    def test_ladder_deadline_leaves_a_rung_incomplete_and_fails(self):
        result = self.run_full("--eval-timeout", "5", HANG_SUITE="agent-delegation")
        self.assertEqual(result.returncode, 1, result.stderr)
        verdict = self.result()
        self.assertIn("agent-delegation finished only 0 trials before the deadline", verdict["reason"])
        self.assertEqual(verdict["stopped_at_deadline"], 1)

    def test_loopback_endpoint_is_not_scrubbed_from_artifacts_but_a_remote_host_is(self):
        sys.path.insert(0, str(self.root / "repo/scripts/evals"))
        self.addCleanup(sys.path.remove, str(self.root / "repo/scripts/evals"))
        import live_engineer_eval as driver
        self.assertEqual(driver.redact_text("http://10.1.2.3:8000/v1/models at 10.1.2.3", "http://10.1.2.3:8000/v1"),
                         "<model endpoint>/models at <model endpoint>")
        self.assertEqual(driver.redact_text("server on 127.0.0.1:9493", "http://127.0.0.1:8000/v1"), "server on 127.0.0.1:9493")

    def test_a_server_that_ignores_sigterm_does_not_outlive_the_eval(self):
        pid_file = self.root / "linger.pid"
        result = self.run_full("--shards", "1", LINGER_PID=str(pid_file), LIVE_EVAL_STOP_GRACE_SECS="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        pid = int(pid_file.read_text())
        import time
        for _ in range(50):
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                break
            try:
                os.waitpid(pid, os.WNOHANG)
            except ChildProcessError:
                pass
            time.sleep(0.1)
        else:
            os.kill(pid, 9)
            self.fail("the lingering server survived the eval")

    def test_requires_a_fresh_home(self):
        home = self.root / "home"
        home.mkdir()
        self.out.mkdir(parents=True)
        (self.out / "result.json").write_text(json.dumps({"outcome": "pass", "reason": "3 of 3 trials passed"}))
        result = self.run_full("--home", str(home))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("fresh home", result.stderr)
        self.assertEqual(self.result()["outcome"], "error")
        self.assertIn("fresh home", self.result()["reason"])

    def test_rejects_a_pass_rate_above_one(self):
        result = self.drive("probe", "--out", str(self.out), "--min-pass-rate", "1.5")
        self.assertEqual(result.returncode, 2)

    def test_free_ports_holds_every_socket_open_until_all_ports_are_assigned(self):
        import live_engineer_eval as driver

        bound = set()
        peak_bound = 0
        fail_on = None
        opened = 0
        open_sockets = 0

        class ReusingSocket:
            def __init__(self):
                nonlocal opened, open_sockets
                opened += 1
                open_sockets += 1
                self.port = None
                self.closed = False

            def __enter__(self):
                return self

            def __exit__(self, *_):
                self.close()

            def bind(self, address):
                nonlocal peak_bound
                if address != ("127.0.0.1", 0):
                    raise AssertionError(f"unexpected bind address {address!r}")
                if fail_on is not None and len(bound) == fail_on:
                    raise OSError("ephemeral range exhausted")
                port = 40000
                while port in bound:
                    port += 1
                bound.add(port)
                peak_bound = max(peak_bound, len(bound))
                self.port = port

            def getsockname(self):
                return ("127.0.0.1", self.port)

            def close(self):
                nonlocal open_sockets
                if not self.closed:
                    self.closed = True
                    open_sockets -= 1
                if self.port is not None:
                    bound.discard(self.port)
                    self.port = None

        with mock.patch.object(driver.socket, "socket", ReusingSocket):
            self.assertEqual(driver.free_ports(0), [])
            self.assertEqual(opened, 0)
            self.assertEqual(driver.free_ports(4), [40000, 40001, 40002, 40003])
            self.assertEqual(peak_bound, 4)
            self.assertEqual(bound, set())
            self.assertEqual(open_sockets, 0)
            fail_on = 2
            with self.assertRaises(OSError):
                driver.free_ports(4)
            self.assertEqual(bound, set())
            self.assertEqual(open_sockets, 0)

    def test_free_ports_returns_distinct_loopback_ports_under_contention(self):
        import socket
        import live_engineer_eval as driver

        stop = threading.Event()
        ready = threading.Event()

        def churn_loopback_ports():
            ready.set()
            while not stop.is_set():
                with socket.socket() as listener:
                    listener.bind(("127.0.0.1", 0))

        worker = threading.Thread(target=churn_loopback_ports)
        worker.start()
        try:
            ready.wait()
            for _ in range(16):
                ports = driver.free_ports(16)
                self.assertEqual(len(ports), 16)
                self.assertEqual(len(set(ports)), 16)
                self.assertTrue(all(isinstance(port, int) and port > 0 for port in ports))
        finally:
            stop.set()
            worker.join()


if __name__ == "__main__":
    unittest.main()

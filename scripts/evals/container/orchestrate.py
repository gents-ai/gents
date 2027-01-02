"""Host-driven eval orchestrator for scripts/evals/run-container.sh.

    orchestrate.py run RUN_DIR      plan the slots, run every slot not done, summarize
    orchestrate.py status RUN_DIR   slot states and the summary so far

Every slot runs its grader and report store directly on the host:
- `command_execution=off`: zero Docker container, zero relay socket; each trial
  spawns an isolated `gents runtime server --bash-mode off` child process and
  grades over authenticated client-signed GraphQL.
- `command_execution=unrestricted`: the host starts a per-attempt filtering
  inference relay (`relay.py`) and passes `--container-spec` so ONLY each
  trial's `gents runtime server` runs inside a `--network none --read-only
  --cap-drop ALL` container (zero suite JSONs, zero grader, zero report writes
  inside the container), while the host grades over authenticated GraphQL.

With `command_execution=off`, bash is disabled and the host grader alone writes
`report.json` and `summary.json`, so `summary["results"]` is `"grader-written"`.
With `command_execution=unrestricted`, the host grader still writes `report.json`
and withholds suites/vectors outside the container, but unrestricted bash shares
a UID with the containerized runtime server (its store, `node.key`, and control
socket), so `summary["results"]` remains `"unauthenticated"` with an explicit
note.
"""

import argparse
import asyncio
import datetime
import hashlib
import io
import json
import os
import pathlib
import queue
import re
import resource
import shutil
import signal
import subprocess
import sys
import threading
import urllib.parse
import urllib.request

HERE = pathlib.Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import relay  # noqa: E402
import suites as registry  # noqa: E402

MAX_ATTEMPTS = 3
NOTHING_RAN = 3
INLINE_EXPORT_TIMEOUT_SECS = 120
HEALTH_RETRY_SECS = 30
HEALTH_CHECKS = 10
ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")
IMAGE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._/:@-]{0,254}$")
IMAGE_ID = re.compile(r"sha256:[0-9a-f]{64}\Z")
SPLITS = {"train", "validation", "held_out"}
COMMAND_EXECUTION = {"off", "unrestricted"}
SCOPE = {"auto", "pooled", "dedicated"}
ORDER = {"lpt", "lexical"}
HOST_ENV_ALLOWLIST = (
    "PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "USER", "RUST_LOG",
    "RUST_BACKTRACE", "SSL_CERT_FILE", "SSL_CERT_DIR", "XDG_RUNTIME_DIR",
    "DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG",
)


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")


def load(path):
    return json.loads(pathlib.Path(path).read_text())


def dump(path, value):
    path = pathlib.Path(path)
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(json.dumps(value, indent=2) + "\n")
    os.replace(temporary, path)


def append(path, value):
    with open(path, "a", encoding="utf-8") as out:
        out.write(json.dumps(value) + "\n")


def log(message):
    print(f"[{now()}] {message}", flush=True)


def checked(kind, value, pattern=ID):
    if not isinstance(value, str) or not pattern.match(value):
        raise ValueError(f"{kind} {value!r} must match {pattern.pattern}")
    return value


def size_bytes(text):
    match = re.fullmatch(r"([0-9]+)([kmgt]?)", str(text).strip().lower())
    if not match:
        raise ValueError(f"{text!r} is not a size like 512m or 2g")
    return int(match.group(1)) * 1024 ** " kmgt".index(match.group(2) or " ")


def case_weight(case):
    """Scan-derived runtime weight for LPT scheduling from a case's own stages."""
    raw_stages = case.get("stages") if isinstance(case, dict) else None
    stages = [stage for stage in raw_stages if isinstance(stage, dict)] if isinstance(raw_stages, list) else []
    stage_count = len(stages)
    prompt_turns = sum(
        (1 if stage.get("prompt") else 0)
        + (registry.count(stage["continuation"].get("max")) or 0 if isinstance(stage.get("continuation"), dict) else 0)
        for stage in stages
    )
    settle_count = sum(1 for stage in stages if stage.get("settle") is True)
    deadline_secs = sum(registry.count(stage.get("deadline_secs")) or 0 for stage in stages)
    check_count = sum(len(stage["checks"]) for stage in stages if isinstance(stage.get("checks"), list))
    score = (
        stage_count * 100
        + prompt_turns * 150
        + settle_count * 50
        + (deadline_secs // 60) * 10
        + check_count * 10
    )
    return (score, stage_count, prompt_turns, deadline_secs, check_count)


def parse_jsonl(raw, expected):
    """Parse an exported JSONL payload strictly on LF, returning its single record."""
    record = None
    stream = io.BytesIO(raw)
    line_no = 0
    while True:
        raw_line = stream.readline()
        if not raw_line:
            break
        line_no += 1
        raw_line = raw_line.rstrip(b"\r\n")
        if not raw_line.strip():
            continue
        line = raw_line.decode("utf-8")
        value = json.loads(line)
        if not isinstance(value, dict):
            raise ValueError(f"export.jsonl line {line_no} is not a JSON object")
        if record is not None:
            raise ValueError("export.jsonl contains multiple trials for one slot")
        for key, required in expected.items():
            if key not in value or type(value[key]) is not type(required) or value[key] != required:
                raise ValueError(f"export.jsonl line {line_no} {key} does not match the report")
        record = value
    if record is None:
        raise ValueError("export.jsonl has no records")
    return record


def slot_export(raw, view):
    report = view["report"]
    run = report["run"]
    cell = report["cells"][0]
    trial = cell["slots"][0]
    latest = trial["latest"]
    record = parse_jsonl(raw, {
        "run_id": run["run_id"], "definition_id": run["definition"]["definition_id"], "split": run["split"],
        "cell_id": cell["cell_id"], "case_id": trial["case_id"], "trial_index": trial["trial_index"],
        "trial_id": latest["trial_id"], "attempt": latest["attempt"], "class": trial["class"],
        "score_bp": trial["score_bp"],
    })
    stages = record["stages"]
    if not isinstance(stages, list) or len(stages) != len(latest["stages"]):
        raise ValueError("export.jsonl stages do not match the report")
    usage = []
    for stage, completion in zip(stages, latest["stages"]):
        if any(stage[key] != completion[key] for key in ("stage_id", "request_id")):
            raise ValueError("export.jsonl stage or request does not match the report")
        transcript = stage.get("transcript")
        if transcript is not None and transcript["request_id"] != completion["request_id"]:
            raise ValueError("export.jsonl transcript does not match the stage request")
        usage.append({"stage_id": relay.clipped(stage["stage_id"]), **request_usage(transcript)})
    return usage


def request_usage(transcript):
    totals = dict.fromkeys(("tool_calls", "input_tokens", "output_tokens"), 0)
    requests = [transcript]
    seen = {}
    while requests:
        request = requests.pop()
        if not isinstance(request, dict) or not isinstance(request.get("request_id"), str):
            return dict.fromkeys(totals)
        request_id = request["request_id"]
        if not request_id.strip():
            return dict.fromkeys(totals)
        if request_id in seen:
            if seen[request_id] != request:
                return dict.fromkeys(totals)
            continue
        seen[request_id] = request
        tools, usage, children = (request.get(key) for key in ("tool_calls", "usage", "child_requests"))
        values = {"tool_calls": tools.get("total") if isinstance(tools, dict) else None}
        for key in ("input_tokens", "output_tokens"):
            values[key] = usage.get(key) if isinstance(usage, dict) else None
        for key, value in values.items():
            if totals[key] is not None:
                amount = registry.count(value)
                total = totals[key] + amount if amount is not None else None
                totals[key] = total if total is not None and total < 2**64 else None
        if not isinstance(children, list):
            return dict.fromkeys(totals)
        for child in children:
            if not isinstance(child, dict) or child.get("transcript_error") is not None:
                return dict.fromkeys(totals)
            nested = child.get("transcript")
            if not isinstance(nested, dict) or child.get("request_id") != nested.get("request_id"):
                return dict.fromkeys(totals)
            requests.append(nested)
    return totals


def read_report_summary(report, case_id):
    cell = report["report"]["cells"][0]
    counts = {key: registry.count(cell["counts"].get(key)) for key in ("pass", "fail", "unknown", "not_evidence", "abandoned")}
    usage = {key: registry.count(cell["usage"].get(key)) for key in ("input_tokens", "output_tokens")}
    trial = next((s for s in cell["slots"] if isinstance(s, dict) and s.get("case_id") == case_id), None)
    entry = {"counts": counts, **usage, "divergences": read_divergences(report["report"].get("divergences"))}
    if trial is not None:
        klass = trial.get("class")
        entry["class"] = klass if klass in ("pass", "fail", "unknown", "not_evidence", "abandoned", "planned") else None
        entry["score_bp"] = registry.count(trial.get("score_bp"))
        entry["verdicts"] = [
            {key: relay.clipped(str(verdict.get(key))) for key in ("stage_id", "check", "kind", "reason_code", "detail")}
            for verdict in trial.get("verdicts", [])[:64]
            if isinstance(verdict, dict)
        ]
    return entry


def slot_report(eval_home, run_id, spec):
    view = load(eval_home / "eval" / "runs" / run_id / "report.json")
    report = view["report"]
    run = report["run"]
    for key, required in (("run_id", run_id), ("split", spec["split"]),
                          ("seed_base", spec["seed_base"]), ("trials_per_case", 1)):
        if run[key] != required:
            raise ValueError(f"report {key} does not match the planned slot")
    if run["definition"]["definition_id"] != spec["definition_id"]:
        raise ValueError("report definition does not match the planned slot")
    if len(report["cells"]) != 1 or report["cells"][0]["cell_id"] != "engineer":
        raise ValueError("expected one engineer cell in the report")
    cell = report["cells"][0]
    if len(cell["slots"]) != 1:
        raise ValueError("expected one trial in the report")
    trial = cell["slots"][0]
    if trial["case_id"] != spec["case_id"] or trial["trial_index"] != 0:
        raise ValueError("report trial does not match the planned case and index")
    return view


def read_divergences(divergences):
    if divergences is None:
        return None
    if not isinstance(divergences, list) or len(divergences) > 256:
        raise ValueError("report.json divergences is not a list")
    found = []
    for item in divergences:
        if not isinstance(item, dict) or item.get("severity") not in ("narrows", "adds"):
            raise ValueError("report.json has a divergence that is not narrows or adds")
        found.append({key: relay.clipped(str(item[key])) for key in ("severity", "kind", "cell", "detail") if item.get(key) is not None})
    return found


class Replica:
    def __init__(self, run_dir, name):
        self.name = checked("replica", name)
        self.target = run_dir / "targets" / f"{name}.json"
        target = load(self.target)
        endpoint = target["inference_backends"][0]["endpoint"]
        self.model = target["inference_profiles"][0]["model_name"]
        url = urllib.parse.urlparse(endpoint)
        if url.scheme != "http" or url.hostname != "127.0.0.1" or not url.port:
            raise SystemExit(f"{self.target}: the endpoint must be http://127.0.0.1:<port>/..., not {endpoint}")
        self.port = url.port

    def healthy(self):
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{self.port}/v1/models", timeout=10) as response:
                return response.status == 200
        except OSError:
            return False


class Relays:
    """Filtering inference relays for `command_execution=unrestricted` attempts."""

    def __init__(self):
        self.loop = asyncio.new_event_loop()
        threading.Thread(target=self.loop.run_forever, daemon=True).start()
        self.open = {}

    def call(self, coroutine):
        return asyncio.run_coroutine_threadsafe(coroutine, self.loop).result()

    def start(self, socket_path, replica, log_path):
        self.open[socket_path] = self.call(
            relay.listen(str(socket_path), replica.port, str(log_path), model=replica.model)
        )

    def stop(self, socket_path):
        server, relay_log = self.open.pop(socket_path)

        async def shut():
            server.close()
            await asyncio.wait_for(server.wait_closed(), 30)

        try:
            self.call(shut())
        except asyncio.TimeoutError:
            log(f"relay {socket_path} kept connections past its close")
        relay_log.close()
        socket_path.unlink(missing_ok=True)


class Run:
    def __init__(self, run_dir):
        self.dir = pathlib.Path(run_dir).resolve()
        self.config = load(self.dir / "run.json")
        self.name = checked("run name", self.config["name"])
        if self.config.get("image"):
            checked("image", self.config["image"], IMAGE)
        if self.config.get("image_id"):
            checked("image ID", self.config["image_id"], IMAGE_ID)
        elif not self.config.get("gents_bin"):
            raise ValueError(f"run {self.name} has neither a pinned image_id nor gents_bin")
        for suite in self.config["suites"]:
            checked("suite", suite)
        splits = self.config.get("splits")
        if not isinstance(splits, list) or not splits or any(split not in SPLITS for split in splits):
            raise ValueError(f"splits must be a nonempty subset of {sorted(SPLITS)}")
        cases = [checked("selected case", case) for case in self.config["cases"]]
        if len(cases) != len(set(cases)):
            raise ValueError("each selected case may be named only once")
        self.cases = set(cases)
        if self.cases and (len(self.config["suites"]) != 1 or self.config["suites"][0] == "all"):
            raise ValueError("case selection requires one named suite")
        if self.config["command_execution"] not in COMMAND_EXECUTION:
            raise ValueError(f"command_execution must be one of {sorted(COMMAND_EXECUTION)}")
        if self.config["command_execution"] == "unrestricted" and not self.config.get("image_id"):
            raise ValueError("command_execution=unrestricted requires a pinned container image_id")
        self.scope = self.config.get("scope", "auto")
        if self.scope not in SCOPE:
            raise ValueError(f"scope must be one of {sorted(SCOPE)}")
        if self.config["command_execution"] == "unrestricted" and self.scope == "pooled":
            raise ValueError("command_execution=unrestricted cannot run with scope=pooled")
        self.agent_memory = self.config.get("agent_memory", "default")
        if self.agent_memory not in registry.AGENT_MEMORY:
            raise ValueError(f"agent_memory must be one of {registry.AGENT_MEMORY}")
        size_bytes(self.config["limits"]["disk"])
        per_trial = self.config["per_trial"]
        if not isinstance(per_trial, int) or isinstance(per_trial, bool) or per_trial < 1:
            raise ValueError(f"per_trial {per_trial!r} must be a positive number of calls")
        self.order = self.config.get("order", "lpt")
        if not isinstance(self.order, str) or self.order not in ORDER:
            raise ValueError(f"order must be one of {sorted(ORDER)}")
        self.target_sampling = self.config.get("target_sampling", False)
        if not isinstance(self.target_sampling, bool):
            raise ValueError("target_sampling must be a boolean")
        self.require_ux_preview = self.config.get("require_ux_preview")
        if not isinstance(self.require_ux_preview, bool):
            raise ValueError("require_ux_preview must be a boolean")
        if self.require_ux_preview and self.config["command_execution"] != "unrestricted":
            raise ValueError("require_ux_preview requires command_execution=unrestricted")
        self.export_jsonl = self.config.get("export_jsonl", False)
        if not isinstance(self.export_jsonl, bool):
            raise ValueError("export_jsonl must be a boolean")
        suites_dir = self.config.get("suites_dir")
        if not isinstance(suites_dir, str) or not os.path.isabs(suites_dir):
            raise ValueError(f"suites_dir {suites_dir!r} must be an absolute path on the host")
        self.fixtures = pathlib.Path(suites_dir)
        self.replicas = [Replica(self.dir, name) for name in self.config["replicas"]]
        self.stopping = threading.Event()
        self.running = {}
        self.tries = {}
        self.slot_weights = {}
        self.lock = threading.Lock()
        self.suites_commit = None
        self.gents_bin = None

    def docker(self, *args, **kwargs):
        return subprocess.run(["docker", *args], check=True, text=True, capture_output=True, **kwargs).stdout

    def source(self, *parts):
        return self.dir.joinpath("source", *parts)

    def resolve_gents_bin(self):
        configured = self.config.get("gents_bin") or os.environ.get("GENTS_BIN")
        if configured:
            path = pathlib.Path(configured)
            if not path.is_file():
                raise SystemExit(f"gents binary {path} does not exist")
            return path
        extracted = self.dir / "bin" / "gents"
        if extracted.is_file():
            return extracted
        image_id = self.config["image_id"]
        extracted.parent.mkdir(parents=True, exist_ok=True)
        container_id = self.docker("create", image_id).strip()
        try:
            self.docker("cp", f"{container_id}:/opt/gents/bin/gents", str(extracted))
        finally:
            subprocess.run(["docker", "rm", "-f", container_id], capture_output=True)
        extracted.chmod(0o755)
        return extracted

    def require_preview_support(self):
        try:
            help_text = subprocess.run(
                [str(self.gents_bin), "utils", "eval", "batch", "--help"],
                capture_output=True, text=True, check=True,
                env={key: os.environ[key] for key in HOST_ENV_ALLOWLIST if key in os.environ},
            ).stdout
        except (OSError, subprocess.CalledProcessError) as error:
            raise ValueError(f"cannot check preview support in {self.gents_bin}: {error}") from error
        if "require_ux_preview" not in help_text.split():
            raise ValueError(f"{self.gents_bin} does not support require_ux_preview; rebuild the eval image")

    def completed(self):
        slots = self.dir / "slots"
        if not slots.is_dir():
            return False
        for slot in slots.iterdir():
            try:
                if self.done(slot.name):
                    return True
            except (OSError, ValueError, AttributeError):
                return True
        return False

    def checked_suites_commit(self, when):
        recorded, found = self.config.get("suites_commit"), registry.revision(self.fixtures)
        if found != recorded:
            raise SystemExit(f"run {self.name} recorded its suites directory {self.fixtures} at commit {recorded}, "
                             f"which {when} is at commit {found}; start a new run directory")
        return found

    def registered(self):
        requested = self.config["suites"]
        if "all" not in requested:
            return requested, registry.suites(self.fixtures)
        matrix = registry.matrix(self.source(), self.fixtures)
        return [s for selection in requested for s in (matrix["default"] if selection == "all" else [selection])], matrix["suites"]

    def definition_dir(self, suite):
        override = self.dir / "overrides" / "definition"
        if override.is_dir():
            return override
        return self.fixtures / suite["path"]

    def plan(self):
        if not self.fixtures.is_dir():
            raise SystemExit(f"run {self.name} has no suites at {self.fixtures}: pass --suites-dir")
        self.suites_commit = self.checked_suites_commit("when planning slots")
        selected, registered = self.registered()
        requested_splits = set(self.config["splits"])
        eligible = []
        for suite_id in selected:
            suite = next((s for s in registered if s["id"] == suite_id), None)
            if suite is None:
                raise SystemExit(f"unknown suite {suite_id!r}; see scripts/evals/run-ladder.sh list")
            checked("suite", suite_id)
            root = self.definition_dir(suite)
            definition = load(root / "pack_config.json")["eval_definitions"][0]
            for relative in definition["cases"]:
                case = load(root / relative) if isinstance(relative, str) else relative
                if case["split"] not in requested_splits:
                    continue
                if not self.cases or case["case_id"] in self.cases:
                    eligible.append((suite_id, case["case_id"], case["split"], case_weight(case), suite["definition_id"]))
        missing = self.cases - {case_id for _, case_id, _, _, _ in eligible}
        if missing:
            raise SystemExit(f"cases absent from the selected suite and splits: {', '.join(sorted(missing))}")
        if not eligible:
            raise SystemExit("the selected suites and splits contain no cases")
        planned = []
        specs = {}
        self.slot_weights = {}
        for suite_id, case_id, split, weight, definition_id in eligible:
            for trial_index in range(self.config["trials"]):
                slot_id = checked("slot", f"{suite_id}.{case_id}.t{trial_index}")
                specs[slot_id] = {
                    "suite": suite_id, "case_id": case_id, "split": split, "definition_id": definition_id,
                    "trial_index": trial_index,
                    "seed_base": self.config["seed_base"] + trial_index,
                }
                self.slot_weights[slot_id] = weight
                planned.append((slot_id, weight, trial_index, suite_id, case_id))
        self.record_plan({"suites_commit": self.suites_commit, "require_ux_preview": self.require_ux_preview,
                          "slots": dict(sorted(specs.items()))})
        for slot_id, spec in specs.items():
            control = self.dir / "slots" / slot_id / "control"
            if not (control / "slot.json").is_file() or load(control / "slot.json") != spec:
                control.mkdir(parents=True, exist_ok=True)
                dump(control / "slot.json", spec)
        if self.order == "lpt":
            planned.sort(key=lambda item: (*(-value for value in item[1]), item[2], item[3], item[4]))
        return [item[0] for item in planned]

    def record_plan(self, plan):
        path = self.dir / "plan.json"
        if self.completed():
            if not path.is_file():
                raise SystemExit(f"run {self.name} has finished slots but no plan.json; start a new run directory")
            if load(path) != plan:
                raise SystemExit(f"run {self.name} has finished slots under the slot plan in {path}, which its suites "
                                 "and run.json no longer give; start a new run directory")
        else:
            dump(path, plan)

    def slot_priority(self, slot_id, tries, index):
        if self.order == "lpt":
            weight = self.slot_weights.get(slot_id, (0, 0, 0, 0, 0))
            return (*(-value for value in weight), tries, index)
        return (tries, index)

    def state(self, slot_id):
        path = self.dir / "slots" / slot_id / "state.json"
        return load(path) if path.exists() else {}

    def done(self, slot_id):
        return self.state(slot_id).get("state") == "done"

    def attempts(self, slot_id):
        ledger = self.dir / "logs" / slot_id / "attempts.jsonl"
        return sum(1 for line in ledger.read_text().splitlines() if '"started"' in line) if ledger.exists() else 0

    def digest(self, slot_id):
        return hashlib.sha256(f"{self.name}/{slot_id}".encode()).hexdigest()[:12]

    def register_process(self, slot_id, proc):
        with self.lock:
            if self.stopping.is_set():
                return False
            self.running[slot_id] = proc
            return True

    def ladder_script(self):
        staged = self.dir / "launcher" / "run-ladder.sh"
        return staged if staged.is_file() else HERE.parent / "run-ladder.sh"

    def cleanup_slot_containers(self, slot_id):
        result = subprocess.run(
            ["docker", "ps", "-q", "--filter", f"label=gents-eval-run={self.name}",
             "--filter", f"label=gents-eval-slot={slot_id}"],
            capture_output=True, text=True,
        )
        names = result.stdout.split()
        if names:
            subprocess.run(["docker", "rm", "-f", *names], capture_output=True)

    def run_slot(self, slot_id, replica, relays):
        slot = self.dir / "slots" / slot_id
        control = slot / "control"
        logs = self.dir / "logs" / slot_id
        logs.mkdir(parents=True, exist_ok=True)
        spec = load(control / "slot.json")
        attempt = self.attempts(slot_id) + 1
        attempt_eval = slot / "attempts" / str(attempt) / "eval"
        shutil.rmtree(attempt_eval, ignore_errors=True)
        eval_home = attempt_eval / "home"
        eval_home.mkdir(parents=True, exist_ok=True)
        limits = self.config["limits"]
        timeout = int(limits["trial_secs"])
        host_bash = self.config["command_execution"] == "unrestricted"
        env = {key: os.environ[key] for key in HOST_ENV_ALLOWLIST if key in os.environ}
        env.update({
            "GENTS_BIN": str(self.gents_bin),
            "GENTS_EVAL_TARGET": replica.name,
            "GENTS_EVAL_TARGET_FILE": str(replica.target),
            "GENTS_EVAL_HOME": str(eval_home),
            "GENTS_EVAL_SUITES_DIR": str(self.fixtures),
            "GENTS_EVAL_SPLITS": spec["split"],
            "GENTS_EVAL_CASES": spec["case_id"],
            "GENTS_EVAL_SEED_BASE": str(spec["seed_base"]),
            "GENTS_EVAL_PER_TRIAL": str(self.config["per_trial"]),
            "GENTS_EVAL_COMMAND_EXECUTION": self.config["command_execution"],
            "GENTS_EVAL_SCOPE": "dedicated" if host_bash else self.scope,
            "GENTS_EVAL_AGENT_MEMORY": self.agent_memory,
            "GENTS_EVAL_EXECUTOR": "child-process",
            "GENTS_EVAL_TRIAL_TIMEOUT": "",
            "GENTS_EVAL_WATCH": "0",
            "GENTS_EVAL_SHA": (self.config.get("image_commit") or "host")[:10],
        })
        if self.target_sampling:
            env.update(GENTS_EVAL_TEMPERATURE="", GENTS_EVAL_TOP_P="")
        if (self.dir / "overrides" / "subject").is_dir():
            env["GENTS_EVAL_SUBJECT"] = str(self.dir / "overrides" / "subject")
        if (self.dir / "overrides" / "definition").is_dir():
            env["GENTS_EVAL_DEFINITION_SOURCE"] = str(self.dir / "overrides" / "definition")

        socket_path = None
        if host_bash:
            sockets = self.dir / "relay" / self.digest(slot_id)
            sockets.mkdir(parents=True, exist_ok=True)
            socket_path = sockets / "model.sock"
            if len(str(socket_path)) > 100:
                raise ValueError(f"{socket_path} is too long for a unix socket; use a shorter run name or root")
            relays.start(socket_path, replica, logs / "relay.jsonl")
            container_spec_path = control / "container.json"
            relay_script = self.dir / "launcher" / "relay.py"
            if not relay_script.is_file():
                relay_script = HERE / "relay.py"
            dump(container_spec_path, {
                "image_id": self.config["image_id"],
                "require_ux_preview": self.require_ux_preview,
                "relay_dir": str(sockets),
                "relay_script": str(relay_script),
                "model_port": replica.port,
                "cpus": str(limits["cpus"]),
                "memory": limits["memory"],
                "pids": int(limits["pids"]),
                "disk": limits["disk"],
                "run_name": self.name,
                "slot_id": slot_id,
            })
            env["GENTS_EVAL_ALLOW_HOST_BASH"] = "1"
            env["GENTS_EVAL_CONTAINER_SPEC"] = str(container_spec_path)
        else:
            env.pop("GENTS_EVAL_ALLOW_HOST_BASH", None)
            env.pop("GENTS_EVAL_CONTAINER_SPEC", None)

        append(logs / "attempts.jsonl", {"event": "started", "attempt": attempt, "replica": replica.name,
                                         "mode": "container-server" if host_bash else "host-child", "at": now()})
        log(f"{slot_id}: attempt {attempt} on {replica.name} ({'container-server' if host_bash else 'host-child'})")

        status, outcome = None, "exited"
        try:
            with open(logs / f"attempt-{attempt}.log", "wb") as output:
                proc = subprocess.Popen(
                    ["bash", str(self.ladder_script()), spec["suite"], "1", str(self.config["per_trial"])],
                    env=env, stdout=output, stderr=subprocess.STDOUT, start_new_session=True,
                )
                if not self.register_process(slot_id, proc):
                    proc.terminate()
                    proc.wait(timeout=10)
                    return
                try:
                    status = proc.wait(timeout=timeout)
                except subprocess.TimeoutExpired:
                    outcome = "timed out"
                    log(f"{slot_id}: attempt {attempt} passed its {timeout}s limit")
                    try:
                        os.killpg(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    proc.wait()
            if self.stopping.is_set():
                outcome = "stopped"
        finally:
            with self.lock:
                self.running.pop(slot_id, None)
            if host_bash:
                self.cleanup_slot_containers(slot_id)
            if socket_path is not None:
                relays.stop(socket_path)
        self.settle(slot_id, attempt, status, outcome, attempt_eval, spec)

    def discover_run_id(self, eval_home):
        plans = sorted(eval_home.glob("batch-*.json"))
        if not plans:
            return None
        runs = load(plans[-1]).get("runs") or []
        if len(runs) != 1:
            return None
        args = runs[0].get("args") or []
        return args[args.index("--run-id") + 1] if "--run-id" in args else None

    def export_slot_jsonl(self, slot_id, eval_home, run_id, spec):
        destination = self.dir / "exports" / f"{checked('slot', slot_id)}.jsonl"
        destination.parent.mkdir(parents=True, exist_ok=True)
        temporary = destination.with_name(destination.name + ".tmp")
        try:
            view = slot_report(eval_home, run_id, spec)
            subprocess.run(
                [str(self.gents_bin), "utils", "eval", "export", "--home", str(eval_home),
                 "--calls", "final", "--redaction", "full", "--output-file", str(temporary), run_id],
                check=True, capture_output=True, timeout=INLINE_EXPORT_TIMEOUT_SECS,
            )
            raw = temporary.read_bytes()
            slot_export(raw, view)
            os.replace(temporary, destination)
            return f"exports/{destination.name}", hashlib.sha256(raw).hexdigest()
        except BaseException:
            temporary.unlink(missing_ok=True)
            destination.unlink(missing_ok=True)
            raise

    def settle(self, slot_id, attempt, status, outcome, attempt_eval, spec):
        eval_home = attempt_eval / "home"
        run_id = self.discover_run_id(eval_home)
        if status not in (0, None) and not list(eval_home.glob("eval/runs/*/trials/*")):
            status = NOTHING_RAN
        state = {"attempt": attempt, "exit_code": status, "outcome": outcome,
                 "export": str(attempt_eval), "run_id": run_id}
        if status == 0 and run_id:
            state["state"] = "done"
            if self.export_jsonl:
                try:
                    state["export_jsonl"], state["export_sha256"] = self.export_slot_jsonl(
                        slot_id, eval_home, run_id, spec
                    )
                except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
                    state["export_jsonl_error"] = relay.clipped(str(error))
                    log(f"{slot_id}: inline export unavailable ({state['export_jsonl_error']})")
        elif status == NOTHING_RAN:
            state["state"] = "refused"
        else:
            state["state"] = outcome if outcome != "exited" else f"exit {status}"
        dump(self.dir / "slots" / slot_id / "state.json", state)
        append(self.dir / "logs" / slot_id / "attempts.jsonl", {"event": "ended", "at": now(), **state})
        log(f"{slot_id}: attempt {attempt} {state['state']}")

    def replica_ready(self, replica):
        for check in range(HEALTH_CHECKS):
            if replica.healthy():
                return True
            log(f"replica {replica.name} is not serving /v1/models (check {check + 1} of {HEALTH_CHECKS})")
            if self.stopping.wait(HEALTH_RETRY_SECS):
                return False
        return False

    def worker(self, replica, work, relays):
        while not self.stopping.is_set():
            try:
                _, index, slot_id = work.get_nowait()
            except queue.Empty:
                return
            with self.admission:
                if self.stopping.is_set():
                    return
                if not self.replica_ready(replica):
                    with self.lock:
                        prior_tries = self.tries.get(slot_id, 0)
                    work.put((self.slot_priority(slot_id, prior_tries, index), index, slot_id))
                    log(f"replica {replica.name} takes no more slots this pass")
                    return
                with self.lock:
                    self.tries[slot_id] = self.tries.get(slot_id, 0) + 1
                    tries = self.tries[slot_id]
                try:
                    self.run_slot(slot_id, replica, relays)
                    state = self.state(slot_id).get("state")
                except Exception as error:  # noqa: BLE001
                    log(f"{slot_id}: launcher error {error!r}")
                    state = None
            if state in ("done", "refused") or self.stopping.is_set():
                continue
            if tries < MAX_ATTEMPTS:
                work.put((self.slot_priority(slot_id, tries, index), index, slot_id))
            else:
                log(f"{slot_id}: {MAX_ATTEMPTS} attempts this pass did not finish it; see logs/{slot_id}/")

    def stop(self, *_):
        with self.lock:
            if self.stopping.is_set():
                return
            self.stopping.set()
            procs = list(self.running.values())
        log("stopping: no new slots; terminating running attempts")
        for proc in procs:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        if self.config["command_execution"] == "unrestricted":
            names = subprocess.run(
                ["docker", "ps", "-q", "--filter", f"label=gents-eval-run={self.name}"],
                capture_output=True, text=True,
            ).stdout.split()
            if names:
                subprocess.run(["docker", "rm", "-f", *names], capture_output=True)

    def held_by(self):
        pid_file = self.dir / "orchestrator.pid"
        try:
            pid = int(pid_file.read_text())
            command = pathlib.Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
        except (OSError, ValueError):
            return None
        if b"run" in command and str(self.dir).encode() in command and any(b"orchestrate.py" in c for c in command):
            return pid
        return None

    def execute(self):
        holder = self.held_by()
        if holder is not None:
            raise SystemExit(f"run {self.name} is already orchestrated by process {holder}")
        pid_file = self.dir / "orchestrator.pid"
        pid_file.write_text(str(os.getpid()))
        signal.signal(signal.SIGTERM, self.stop)
        signal.signal(signal.SIGINT, self.stop)
        soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
        resource.setrlimit(resource.RLIMIT_NOFILE, (min(hard, 65536) if hard != resource.RLIM_INFINITY else 65536, hard))
        try:
            if self.require_ux_preview:
                self.gents_bin = self.resolve_gents_bin()
                self.require_preview_support()
            slots = self.plan()
            pending = [slot_id for slot_id in slots if not self.done(slot_id)]
            if pending:
                if self.config["command_execution"] == "unrestricted":
                    image_id = self.config["image_id"]
                    try:
                        self.docker("image", "inspect", "--format", "{{.Id}}", image_id)
                    except subprocess.CalledProcessError as error:
                        raise SystemExit(f"pinned image {image_id} is unavailable: {error.stderr.strip()}") from error
                if self.gents_bin is None:
                    self.gents_bin = self.resolve_gents_bin()
            workers = len(self.replicas) * self.config["per_replica"]
            at_once = min(workers, self.config.get("max_running") or workers)
            self.admission = threading.BoundedSemaphore(at_once)
            log(f"run {self.name}: {len(slots)} slots, {len(pending)} to run on "
                f"{', '.join(r.name for r in self.replicas)} x {self.config['per_replica']}, "
                f"at most {at_once} at once, {self.config['per_trial']} call(s) per trial, "
                f"order {self.order}, command_execution {self.config['command_execution']}, "
                f"export_jsonl {'on' if self.export_jsonl else 'off'}")
            work = queue.PriorityQueue()
            for index, slot_id in enumerate(pending):
                work.put((self.slot_priority(slot_id, 0, index), index, slot_id))
            relays = Relays() if self.config["command_execution"] == "unrestricted" else None
            threads = [
                threading.Thread(target=self.worker, args=(replica, work, relays))
                for replica in self.replicas
                for _ in range(self.config["per_replica"])
            ]
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join()
            summary = summarize(self, slots)
            log(f"summary: {json.dumps(summary['totals'])}")
            return 0 if summary["totals"]["unfinished"] == 0 else 1
        finally:
            pid_file.unlink(missing_ok=True)


def slot_summary(run, slot_id):
    spec = load(run.dir / "slots" / slot_id / "control" / "slot.json")
    state = run.state(slot_id)
    entry = {"slot": slot_id, **spec, "state": state.get("state", "pending"), "attempts": run.attempts(slot_id)}
    ledger = run.dir / "logs" / slot_id / "attempts.jsonl"
    if ledger.exists():
        entry["replicas"] = [json.loads(line).get("replica") for line in ledger.read_text().splitlines()
                             if '"started"' in line]
    for key in ("outcome", "error", "run_id", "export_jsonl_error"):
        if key in state:
            entry[key] = state[key]
    if entry["state"] != "done":
        return entry
    try:
        eval_home = pathlib.Path(state["export"]) / "home"
        view = slot_report(eval_home, state["run_id"], spec)
        entry.update(read_report_summary(view, spec["case_id"]))
    except (OSError, ValueError, KeyError, IndexError, TypeError) as error:
        entry["state"] = "unreadable"
        entry["error"] = relay.clipped(str(error))
        return entry
    if "export_jsonl" in state:
        try:
            path = f"exports/{checked('slot', slot_id)}.jsonl"
            raw = (run.dir / path).read_bytes()
            if state["export_jsonl"] != path or hashlib.sha256(raw).hexdigest() != state.get("export_sha256"):
                raise ValueError("export.jsonl does not match the recorded slot digest")
            entry["stage_usage"] = slot_export(raw, view)
            entry["export_jsonl"] = path
        except (OSError, ValueError, KeyError, IndexError, TypeError) as error:
            entry["export_jsonl_error"] = relay.clipped(str(error))
    return entry


def summarize(run, slots):
    entries = []
    for slot_id in slots:
        try:
            entries.append(slot_summary(run, slot_id))
        except (OSError, ValueError, KeyError) as error:
            entries.append({"slot": slot_id, "state": "unreadable", "error": relay.clipped(str(error))})
    totals = {"slots": len(entries), "unfinished": sum(entry["state"] != "done" for entry in entries)}
    for key in ("pass", "fail", "unknown", "not_evidence", "abandoned"):
        totals[key] = sum(entry.get("class") == key for entry in entries)
    for key in ("input_tokens", "output_tokens"):
        totals[key] = registry.total_counts(entry.get(key) for entry in entries)
    divergences = []
    for entry in entries:
        divergences += [item for item in entry.get("divergences") or [] if item not in divergences]
    unrecorded = sum(entry["state"] == "done" and entry.get("divergences") is None for entry in entries)
    if unrecorded:
        divergences.append({"severity": "narrows", "kind": "divergences_unrecorded",
                            "detail": f"{unrecorded} slot(s) ran without recording divergences"})
    host_bash = run.config["command_execution"] == "unrestricted"
    summary = {
        "run": run.name, "image": run.config.get("image"), "image_id": run.config.get("image_id"),
        "image_commit": run.config.get("image_commit"),
        "suites_dir": run.config.get("suites_dir"), "suites_commit": run.suites_commit,
        "command_execution": run.config["command_execution"],
        "require_ux_preview": run.require_ux_preview,
        "agent_memory": run.agent_memory, "target_sampling": run.target_sampling,
        "results": "unauthenticated" if host_bash else "grader-written",
        "results_note": (
            "host-driven grader wrote report.json and withheld suites/vectors outside the "
            "--network none read-only container, but unrestricted bash shares a UID with the "
            "containerized runtime server (its store, node.key, and control socket)"
            if host_bash else
            "host-driven grader over authenticated GraphQL with bash disabled; only the host grader "
            "wrote report.json"
        ),
        "divergences": divergences, "written_at": now(), "totals": totals, "slots": entries,
    }
    dump(run.dir / "summary.json", summary)
    reported = any(entry["state"] == "done" for entry in entries)
    lines = [registry.banner(divergences) if reported else "divergences: not known until a slot finishes",
             f"image: {summary['image']} ({summary['image_id']})",
             f"results: {summary['results']}",
             f"{'slot':<64} {'state':<10} {'class':<12} {'score':>6} {'in tok':>8} {'out tok':>8}"]
    for entry in entries:
        score = entry.get("score_bp")
        tokens = [entry.get(key) for key in ("input_tokens", "output_tokens")]
        lines.append(f"{entry['slot']:<64} {entry['state']:<10} {entry.get('class') or '-':<12} "
                     f"{'-' if score is None else score:>6} "
                     + " ".join(f"{'-' if count is None else count:>8}" for count in tokens))
    lines.append(json.dumps(totals))
    (run.dir / "summary.txt").write_text("\n".join(lines) + "\n")
    return summary


def status(run_dir):
    run = Run(run_dir)
    plan = run.dir / "plan.json"
    run.suites_commit = load(plan).get("suites_commit") if plan.is_file() else None
    slots = sorted(path.name for path in (run.dir / "slots").iterdir() if (path / "control" / "slot.json").exists())
    running = []
    if run.config["command_execution"] == "unrestricted":
        running = run.docker("ps", "--filter", f"label=gents-eval-run={run.name}",
                             "--format", '{{.Label "gents-eval-slot"}}').split()
    summary = summarize(run, slots)
    print((run.dir / "summary.txt").read_text(), end="")
    holder = run.held_by()
    print(f"orchestrator: {'process ' + str(holder) if holder else 'not running'}; "
          f"running slots: {', '.join(running) or 'none'}")
    return 0 if summary["totals"]["unfinished"] == 0 else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["run", "status"])
    parser.add_argument("run_dir")
    args = parser.parse_args()
    try:
        if args.command == "run":
            return Run(args.run_dir).execute()
        return status(args.run_dir)
    except ValueError as error:
        log(f"refused: {error}")
        return 2


if __name__ == "__main__":
    sys.exit(main())

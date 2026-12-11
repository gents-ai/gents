"""Host side of scripts/evals/run-container.sh, run on the docker host.

    orchestrate.py run RUN_DIR      plan the slots, run every slot not done, summarize
    orchestrate.py status RUN_DIR   slot states and the summary so far

A slot is one trial of one case, and each attempt at it is one `--network none`
container. The run's suites are read from the docker host directory its
run.json names as `suites_dir`, an absolute path that is never written and is
shared by every run. A trial sees only its own suite, filtered to the run's
splits and without its grader vectors or `.git`, mounted read-only at
SUITES_MOUNT with GENTS_EVAL_SUITES_DIR naming it. That view is made once,
under `views/`, with its stamp under `stamps/` and its staging under `tmp/`,
and the run's slots are planned from it; the stamp records the suites commit,
the digest of what the view was made from and the digest of the view itself.
The suites directory must be at the commit run.json records both before and
after the views are staged, and `plan.json` records that commit and the slot
plan. A later `run` whose suites directory, view, stamp or slot plan no longer
matches is refused before any slot, and once a slot is done nothing missing is
made again. The host writes the
slot's spec and target into `control/`, which
the container mounts read-only at /slot; the trial writes only to /eval, a
size-limited tmpfs, and /tmp. PID 1 is an inert `sleep` that outlives the
attempt's wall-clock limit by EXPORT_MARGIN_SECS, so an orphaned container
ends by itself. The entrypoint runs through `docker exec`; when it ends or its
limit passes, every process in the container is killed and /eval is exported
as a tar the host extracts under its own directory, regular files and
directories only, within size and count limits. Nothing the trial wrote is
ever written through, followed or used as a host path: it is read with
O_NOFOLLOW from that export and validated. The model is reached through a
relay socket opened for the attempt alone, on a replica checked just before.
The trial makes the run's `per_trial` model calls at once. Unless the run's
`cpuset_pool` is off, each attempt runs on a slice of ceil(cpus) CPUs from
that pool (`auto`: every docker host CPU from RESERVED_CPUS up), tiled up to
`cpuset_per_slice` attempts per slice in round-robin order (default 1),
because gents pins its database threads to fixed CPU numbers and concurrent
trials sharing the host's CPUs pile onto the same cores; no more attempts run
at once than the pool has slice slots.
A slot is done once an attempt exited 0 with a valid result; `run` again
continues every other slot.
"""

import argparse
import asyncio
import contextlib
import datetime
import errno
import hashlib
import io
import json
import math
import os
import pathlib
import posixpath
import queue
import re
import resource
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import threading
import urllib.parse
import urllib.request

HERE = pathlib.Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent)]
import relay  # noqa: E402
import suites as registry  # noqa: E402

MAX_ATTEMPTS = 3
NOTHING_RAN = 3
EXPORT_MARGIN_SECS = 900
EXPORT_FILES = 200_000
RESULT_BYTES = 64 * 1024
REPORT_BYTES = 32 * 1024 * 1024
EXPORT_JSONL_BYTES = 128 * 1024 * 1024
INLINE_EXPORT_TIMEOUT_SECS = 120
INLINE_EXPORT_MARGIN_SECS = 150
HEALTH_RETRY_SECS = 30
HEALTH_CHECKS = 10
RESERVED_CPUS = 4
ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")
IMAGE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._/:@-]{0,254}$")
IMAGE_ID = re.compile(r"sha256:[0-9a-f]{64}\Z")
SPLITS = {"train", "validation", "held_out"}
COMMAND_EXECUTION = {"off", "unrestricted"}
ORDER = {"lpt", "lexical"}
SUITES_MOUNT = "/opt/gents/suites"


class Untrusted(Exception):
    """A file a trial wrote is missing, unsafe or malformed."""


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


def disk_budget_split(disk_text):
    """Split an attempt's aggregate `--disk` budget across `/eval` and `/workspace`."""
    total = size_bytes(disk_text)
    workspace = max(1, total // 2)
    eval_limit = max(1, total - workspace)
    return eval_limit, workspace


def retained_workspace_destination(eval_root, fallback):
    """Find the single retained trial directory under `eval_root` without
    following symlinks, returning its `workspace` directory when absent."""
    def single_plain_dir(parent):
        try:
            with os.scandir(parent) as entries:
                dirs = [
                    entry for entry in entries
                    if entry.is_dir(follow_symlinks=False) and ID.match(entry.name)
                ]
        except OSError:
            return None
        return pathlib.Path(dirs[0].path) if len(dirs) == 1 else None

    runs_root = eval_root / "home" / "eval" / "runs"
    if not runs_root.is_dir() or runs_root.is_symlink():
        return fallback
    run_dir = single_plain_dir(runs_root)
    if run_dir is None:
        return fallback
    trials_root = run_dir / "trials"
    if not trials_root.is_dir() or trials_root.is_symlink():
        return fallback
    trial_dir = single_plain_dir(trials_root)
    if trial_dir is None:
        return fallback
    target = trial_dir / "workspace"
    if target.exists() or target.is_symlink():
        return fallback
    return target


def cpu_list(text):
    """The CPUs a list like 4-7,12 names, in order."""
    text = str(text)
    if not re.fullmatch(r"[0-9]+(-[0-9]+)?(,[0-9]+(-[0-9]+)?)*", text):
        raise ValueError(f"cpuset pool {text!r} is not auto, off or a CPU list like 4-47")
    cpus = set()
    for part in text.split(","):
        low, _, high = part.partition("-")
        if int(high or low) < int(low):
            raise ValueError(f"cpuset pool {text!r} has the descending range {part}")
        cpus.update(range(int(low), int(high or low) + 1))
    return sorted(cpus)


def mount_path(path):
    text = str(path)
    if "," in text or "=" in text or "\n" in text:
        raise ValueError(f"{text} cannot be a docker mount source")
    return text


def read_untrusted(root, parts, limit):
    """Read root/parts... without following a link at any step: only a
    regular file of at most `limit` bytes."""
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC
    if not parts or any(not isinstance(part, str) or not ID.match(part) for part in parts):
        raise Untrusted(f"{parts!r} is not a plain relative path")
    try:
        directory = os.open(root, flags | os.O_DIRECTORY)
    except OSError as error:
        raise Untrusted(f"{root}: {error.strerror}") from None
    try:
        for part in parts[:-1]:
            try:
                child = os.open(part, flags | os.O_DIRECTORY, dir_fd=directory)
            except OSError as error:
                raise Untrusted(f"{'/'.join(parts)}: {error.strerror}") from None
            os.close(directory)
            directory = child
        try:
            descriptor = os.open(parts[-1], flags | os.O_NONBLOCK | os.O_NOCTTY, dir_fd=directory)
        except OSError as error:
            reason = "a link" if error.errno in (errno.ELOOP, errno.EMLINK) else error.strerror
            raise Untrusted(f"{'/'.join(parts)}: {reason}") from None
        info = os.fstat(descriptor)
        if not stat.S_ISREG(info.st_mode):
            os.close(descriptor)
            raise Untrusted(f"{'/'.join(parts)} is not a regular file")
        with os.fdopen(descriptor, "rb") as handle:
            if info.st_size > limit:
                raise Untrusted(f"{'/'.join(parts)} is {info.st_size} bytes, over {limit}")
            data = handle.read(limit + 1)
        if len(data) > limit:
            raise Untrusted(f"{'/'.join(parts)} grew past {limit} bytes")
        return data
    finally:
        os.close(directory)


def untrusted_json(root, parts, limit):
    try:
        return json.loads(read_untrusted(root, parts, limit))
    except (ValueError, UnicodeDecodeError) as error:
        raise Untrusted(f"{'/'.join(parts)} is not JSON: {error}") from None


def validated_result(value):
    if not isinstance(value, dict):
        raise Untrusted("result.json is not an object")
    exit_code, run_ids = value.get("exit_code"), value.get("run_ids")
    if not isinstance(exit_code, int) or isinstance(exit_code, bool) or not 0 <= exit_code <= 255:
        raise Untrusted("result.json exit_code is not 0..255")
    if not isinstance(run_ids, list) or len(run_ids) > 1:
        raise Untrusted("result.json run_ids is not a list of at most one run")
    for run_id in run_ids:
        try:
            checked("run id", run_id)
        except ValueError as error:
            raise Untrusted(str(error)) from None
    return {"exit_code": exit_code, "run_id": run_ids[0] if run_ids else None}


def count(value):
    return value if isinstance(value, int) and not isinstance(value, bool) and value >= 0 else None


def case_weight(case):
    """Scan-derived runtime weight for LPT scheduling from a case's own stages."""
    raw_stages = case.get("stages") if isinstance(case, dict) else None
    stages = [stage for stage in raw_stages if isinstance(stage, dict)] if isinstance(raw_stages, list) else []
    stage_count = len(stages)
    prompt_turns = sum(
        (1 if stage.get("prompt") else 0)
        + (count(stage["continuation"].get("max")) or 0 if isinstance(stage.get("continuation"), dict) else 0)
        for stage in stages
    )
    settle_count = sum(1 for stage in stages if stage.get("settle") is True)
    deadline_secs = sum(count(stage.get("deadline_secs")) or 0 for stage in stages)
    check_count = sum(len(stage["checks"]) for stage in stages if isinstance(stage.get("checks"), list))
    score = (
        stage_count * 100
        + prompt_turns * 150
        + settle_count * 50
        + (deadline_secs // 60) * 10
        + check_count * 10
    )
    return (score, stage_count, prompt_turns, deadline_secs, check_count)


def validated_jsonl(raw, expected_run_id):
    """Ensure an exported JSONL payload is UTF-8 with at least one JSON object line.

    Splits strictly on LF (b"\\n") rather than str.splitlines(), because JSON
    strings may contain raw U+0085/U+2028/U+2029 characters.
    """
    if not isinstance(expected_run_id, str) or not expected_run_id:
        raise Untrusted("expected_run_id must be a non-empty string")
    record = None
    records = 0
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
        try:
            line = raw_line.decode("utf-8")
        except UnicodeDecodeError as error:
            raise Untrusted(f"export.jsonl line {line_no} is not UTF-8: {error}") from None
        try:
            value = json.loads(line)
        except (ValueError, RecursionError) as error:
            raise Untrusted(f"export.jsonl line {line_no} is not JSON: {error}") from None
        if not isinstance(value, dict):
            raise Untrusted(f"export.jsonl line {line_no} is not a JSON object")
        if not isinstance(value.get("run_id"), str) or value.get("run_id") != expected_run_id:
            raise Untrusted(f"export.jsonl line {line_no} run_id does not match {expected_run_id}")
        if records == 0:
            record = value
        records += 1
    if not records:
        raise Untrusted("export.jsonl has no records")
    return record if records == 1 else None


def stage_usage(record):
    """Roll up each stage's request and its recorded follow-up requests."""
    stages = record.get("stages")
    if not isinstance(stages, list):
        return []
    return [
        {"stage_id": relay.clipped(stage["stage_id"]), **request_usage(stage.get("transcript"))}
        for stage in stages[:64] if isinstance(stage, dict)
        and isinstance(stage.get("stage_id"), str) and stage["stage_id"].strip()
    ]


def request_usage(transcript):
    totals = dict.fromkeys(("tool_calls", "input_tokens", "output_tokens"), 0)
    requests = [transcript]
    seen = set()
    while requests:
        request = requests.pop()
        if not isinstance(request, dict) or not isinstance(request.get("request_id"), str):
            return dict.fromkeys(totals)
        request_id = request["request_id"]
        if request_id in seen:
            continue
        seen.add(request_id)
        tools, usage, children = (request.get(key) for key in ("tool_calls", "usage", "child_requests"))
        values = {"tool_calls": tools.get("total") if isinstance(tools, dict) else None}
        for key in ("input_tokens", "output_tokens"):
            values[key] = usage.get(key) if isinstance(usage, dict) else None
        for key, value in values.items():
            if totals[key] is not None:
                amount = count(value)
                total = totals[key] + amount if amount is not None else None
                totals[key] = total if total is not None and total < 2**64 else None
        if not isinstance(children, list):
            return dict.fromkeys(totals)
        requests.extend(child.get("transcript") if isinstance(child, dict) else None for child in children)
    return totals


def validated_report(report, case_id):
    try:
        cell = report["report"]["cells"][0]
        counts = {key: count(cell["counts"].get(key)) for key in ("pass", "fail", "unknown", "not_evidence", "abandoned")}
        usage = {key: count(cell["usage"].get(key)) for key in ("input_tokens", "output_tokens")}
        trial = next((s for s in cell["slots"] if isinstance(s, dict) and s.get("case_id") == case_id), None)
    except (KeyError, IndexError, TypeError, AttributeError):
        raise Untrusted("report.json does not have a cell with counts, usage and slots") from None
    entry = {"counts": counts, **usage, "divergences": validated_divergences(report["report"].get("divergences"))}
    if trial is not None:
        klass = trial.get("class")
        entry["class"] = klass if klass in ("pass", "fail", "unknown", "not_evidence", "abandoned", "planned") else None
        entry["score_bp"] = count(trial.get("score_bp"))
        entry["verdicts"] = [
            {key: relay.clipped(str(verdict.get(key))) for key in ("stage_id", "check", "kind", "reason_code", "detail")}
            for verdict in trial.get("verdicts", [])[:64]
            if isinstance(verdict, dict)
        ]
    return entry


def validated_divergences(divergences):
    """A report's divergences, or None for a report that records none."""
    if divergences is None:
        return None
    if not isinstance(divergences, list) or len(divergences) > 256:
        raise Untrusted("report.json divergences is not a list")
    found = []
    for item in divergences:
        if not isinstance(item, dict) or item.get("severity") not in ("narrows", "adds"):
            raise Untrusted("report.json has a divergence that is not narrows or adds")
        found.append({key: relay.clipped(str(item[key])) for key in ("severity", "kind", "cell", "detail") if item.get(key) is not None})
    return found


def inputs_digest(source_root, excluded):
    """sha256 over the sorted relative paths and bytes of what SOURCE_ROOT gives a view: all but EXCLUDED."""
    entries = []
    for walk_root, dirnames, filenames in os.walk(source_root):
        here = pathlib.Path(walk_root)
        relative = {name: (here / name).relative_to(source_root).as_posix() for name in (*dirnames, *filenames)}
        links = [name for name in dirnames if (here / name).is_symlink()]
        entries += [relative[name] for name in (*filenames, *links) if relative[name] not in excluded]
        dirnames[:] = [name for name in dirnames if relative[name] not in excluded]
    digest = hashlib.sha256()
    for entry in sorted(entries):
        path = source_root / entry
        data = os.readlink(path).encode() if path.is_symlink() else path.read_bytes()
        digest.update(f"{entry}\0{len(data)}\0".encode() + data)
    return digest.hexdigest()


class BoundedReader:
    def __init__(self, stream, limit):
        self.stream, self.limit, self.read_bytes = stream, limit, 0

    def read(self, size=-1):
        data = self.stream.read(size if size and size > 0 else relay.CHUNK)
        self.read_bytes += len(data)
        if self.read_bytes > self.limit:
            raise Untrusted(f"the export passed {self.limit} bytes")
        return data


def extract_export(stream, destination, limit_bytes, limit_files=EXPORT_FILES):
    """Extract a tar stream of a trial's /eval: regular files and directories
    only, relative and inside `destination`; returns what was skipped."""
    skipped = []
    files = 0

    def members(archive):
        nonlocal files
        for member in archive:
            files += 1
            if files > limit_files:
                raise Untrusted(f"the export passed {limit_files} entries")
            name = member.name
            if not (member.isreg() or member.isdir()):
                skipped.append(f"{relay.clipped(name)} (not a regular file or directory)")
                continue
            parts = pathlib.PurePosixPath(name).parts
            if name.startswith("/") or ".." in parts or any("\0" in part for part in parts):
                skipped.append(f"{relay.clipped(name)} (outside the export)")
                continue
            yield member

    destination.mkdir(parents=True, exist_ok=False)
    reader = BoundedReader(stream, limit_bytes)
    with tarfile.open(fileobj=reader, mode="r|") as archive:
        archive.extractall(destination, members=members(archive), filter="data")
    return skipped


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
    """The per-attempt filtering relays, on one event loop thread."""

    def __init__(self):
        self.loop = asyncio.new_event_loop()
        threading.Thread(target=self.loop.run_forever, daemon=True).start()
        self.open = {}

    def call(self, coroutine):
        return asyncio.run_coroutine_threadsafe(coroutine, self.loop).result()

    def start(self, socket_path, replica, log_path):
        self.open[socket_path] = self.call(relay.listen(str(socket_path), replica.port, str(log_path),
                                                        model=replica.model))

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
        mount_path(self.dir)
        self.config = load(self.dir / "run.json")
        self.name = checked("run name", self.config["name"])
        checked("image", self.config["image"], IMAGE)
        if "image_id" not in self.config:
            raise ValueError(f"run {self.name} has no pinned image ID; start a new run")
        checked("image ID", self.config["image_id"], IMAGE_ID)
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
        self.agent_memory = self.config.get("agent_memory", "default")
        if self.agent_memory not in registry.AGENT_MEMORY:
            raise ValueError(f"agent_memory must be one of {registry.AGENT_MEMORY}")
        size_bytes(self.config["limits"]["disk"])
        per_trial = self.config["per_trial"]
        if not isinstance(per_trial, int) or isinstance(per_trial, bool) or per_trial < 1:
            raise ValueError(f"per_trial {per_trial!r} must be a positive number of calls")
        if self.config["cpuset_pool"] not in ("auto", "off"):
            cpu_list(self.config["cpuset_pool"])
        cpuset_per_slice = self.config.get("cpuset_per_slice", 1)
        if not isinstance(cpuset_per_slice, int) or isinstance(cpuset_per_slice, bool) or cpuset_per_slice < 1:
            raise ValueError(f"cpuset_per_slice {cpuset_per_slice!r} must be a positive integer")
        self.cpuset_per_slice = cpuset_per_slice
        self.order = self.config.get("order", "lpt")
        if not isinstance(self.order, str) or self.order not in ORDER:
            raise ValueError(f"order must be one of {sorted(ORDER)}")
        self.export_jsonl = self.config.get("export_jsonl", False)
        if not isinstance(self.export_jsonl, bool):
            raise ValueError("export_jsonl must be a boolean")
        suites_dir = self.config.get("suites_dir")
        if not isinstance(suites_dir, str) or not os.path.isabs(suites_dir):
            raise ValueError(f"suites_dir {suites_dir!r} must be an absolute path on the docker host")
        self.fixtures = pathlib.Path(suites_dir)
        self.replicas = [Replica(self.dir, name) for name in self.config["replicas"]]
        self.stopping = threading.Event()
        self.running = {}
        self.tries = {}
        self.slot_weights = {}
        self.lock = threading.Lock()
        self.cpusets = None
        self.suites_commit = None
        self.overrides_view = None

    def docker(self, *args, **kwargs):
        return subprocess.run(["docker", *args], check=True, text=True, capture_output=True, **kwargs).stdout

    def source(self, *parts):
        return self.dir.joinpath("source", *parts)

    def selection(self, source_root, label):
        """One eval definition directory's pack_config.json holding only the
        declared cases whose split is in this run's requested `splits`, and the
        relative paths a view of it leaves out: every other case and the
        grader vectors, which hold the expected answers."""
        resolved_root = source_root.resolve()
        requested_splits = set(self.config["splits"])
        pack_config = load(source_root / "pack_config.json")
        kept_rel = set()
        excluded_rel = set(registry.WITHHELD)
        for definition in pack_config.get("eval_definitions", []):
            filtered_cases = []
            for entry in definition.get("cases", []):
                if isinstance(entry, str):
                    unresolved = posixpath.normpath(entry)
                    if unresolved.startswith("/") or unresolved == ".." or unresolved.startswith("../"):
                        raise ValueError(f"case path {entry!r} escapes {label}")
                    case_path = (source_root / entry).resolve()
                    try:
                        resolved_rel = case_path.relative_to(resolved_root).as_posix()
                    except ValueError:
                        raise ValueError(f"case path {entry!r} escapes {label}") from None
                    case = load(case_path)
                    case_id = checked(f"case of {label}", case["case_id"])
                    if case["split"] not in SPLITS:
                        raise SystemExit(f"case {case_id} has unknown split {case['split']!r}")
                    if case["split"] in requested_splits:
                        filtered_cases.append(entry)
                        kept_rel.update((unresolved, resolved_rel))
                    else:
                        excluded_rel.update((unresolved, resolved_rel))
                elif isinstance(entry, dict):
                    if entry.get("split") in requested_splits:
                        filtered_cases.append(entry)
            definition["cases"] = filtered_cases

        cases_dir = source_root / "cases"
        if cases_dir.is_symlink():
            raise ValueError(f"cases directory in {label} must not be a symbolic link")
        if cases_dir.is_dir():
            for walk_root, dirnames, filenames in os.walk(cases_dir, followlinks=False):
                walk_path = pathlib.Path(walk_root)
                for dirname in list(dirnames):
                    subdir = walk_path / dirname
                    if subdir.is_symlink():
                        excluded_rel.add(subdir.relative_to(source_root).as_posix())
                        dirnames.remove(dirname)
                for filename in filenames:
                    candidate = walk_path / filename
                    rel = candidate.relative_to(source_root).as_posix()
                    if rel not in kept_rel:
                        excluded_rel.add(rel)
        return pack_config, excluded_rel

    def stage(self, source_root, destination, excluded_rel, pack_config=None):
        """Copy `source_root` into `destination` without `excluded_rel`, with `pack_config` as its own when given."""
        def ignore_excluded(directory, names):
            dir_path = pathlib.Path(directory)
            ignored = []
            for name in names:
                rel = (dir_path / name).relative_to(source_root).as_posix()
                if rel in excluded_rel:
                    ignored.append(name)
            return ignored

        shutil.copytree(source_root, destination, symlinks=True, ignore=ignore_excluded)
        if pack_config is not None:
            dump(destination / "pack_config.json", pack_config)
        manifest_path = destination / "manifest.json"
        if manifest_path.is_file() and not manifest_path.is_symlink():
            manifest = load(manifest_path)
            if isinstance(manifest, dict) and isinstance(manifest.get("assets"), list):
                manifest["assets"] = [
                    asset for asset in manifest["assets"]
                    if not (isinstance(asset, str) and not excluded_rel.isdisjoint(
                        (posixpath.normpath(asset), *map(str, pathlib.PurePosixPath(posixpath.normpath(asset)).parents))))
                ]
                dump(manifest_path, manifest)

    def stage_filtered_definition(self, source_root, destination, label):
        pack_config, excluded_rel = self.selection(source_root, label)
        self.stage(source_root, destination, excluded_rel, pack_config)

    def completed(self):
        """Whether any slot is done or its state cannot be read: such a run resumes only what it planned."""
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

    def staged_view(self, label, view, stamp, staging, current, build):
        """The view `build` stages for the inputs CURRENT names, made once. Its stamp holds CURRENT and the
        digest of the view. A view that no longer has that digest, or whose stamp names other inputs, is
        refused; a missing view or stamp, or one made for other splits, is made again only while no slot is done."""
        def refuse(reason):
            raise SystemExit(f"{label}: run {self.name} {reason}; start a new run directory")

        def described(inputs):
            return (f"splits {' '.join(inputs.get('splits') or [])}, commit {inputs.get('suites_commit')}, "
                    f"inputs sha256 {inputs.get('inputs_sha256')}")

        made = load(stamp) if stamp.is_file() else None
        present = view.is_dir() and not view.is_symlink()
        if made is not None and not isinstance(made, dict):
            refuse(f"has an unreadable stamp {stamp}")
        if made is not None and present and {key: made.get(key) for key in current} == current:
            found = inputs_digest(view, ())
            if found != made.get("view_sha256"):
                refuse(f"staged a view with sha256 {made.get('view_sha256')}, which now has sha256 {found}")
            return view
        completed = self.completed()
        if made is None or not present:
            if completed:
                refuse(f"has finished slots but its staged view {view} or stamp {stamp} is missing")
        elif completed or made.get("splits") == current["splits"]:
            refuse(f"planned its slots from a view of {made.get('source')} with {described(made)}, "
                   f"which now has {described(current)}")
        for directory in (view.parent, stamp.parent, staging.parent):
            directory.mkdir(parents=True, exist_ok=True)
        shutil.rmtree(staging, ignore_errors=True)
        build(staging)
        shutil.rmtree(view, ignore_errors=True)
        stamp.unlink(missing_ok=True)
        os.replace(staging, view)
        dump(stamp, {**current, "view_sha256": inputs_digest(view, ())})
        return view

    def staged_overrides(self):
        """The run's overrides as its trials see them: the definition filtered to the run's splits, and
        nothing WITHHELD at the top of the definition, the subject or any other directory."""
        directory = self.dir / "overrides"
        parent = self.dir / "overrides-staged"
        current = {"source": str(directory), "splits": sorted(set(self.config["splits"])),
                   "inputs_sha256": inputs_digest(directory, ())}

        def build(staging):
            staging.mkdir()
            for child in directory.iterdir():
                if child.is_dir() and not child.is_symlink():
                    if child.name == "definition":
                        self.stage_filtered_definition(child, staging / child.name, "overrides/definition")
                    else:
                        self.stage(child, staging / child.name, set(registry.WITHHELD))
                else:
                    shutil.copy2(child, staging / child.name, follow_symlinks=False)
            if inputs_digest(directory, ()) != current["inputs_sha256"]:
                raise SystemExit(f"overrides: {directory} changed while run {self.name} staged it; start a new run directory")

        return self.staged_view("overrides", parent / "view", parent / "stamp.json", parent / "tmp", current, build)

    def overrides(self):
        directory = self.dir / "overrides"
        if not (directory.is_dir() and any(directory.iterdir())):
            return []
        with self.lock:
            if self.overrides_view is None:
                self.overrides_view = self.staged_overrides()
        return ["--mount", f"type=bind,src={mount_path(self.overrides_view)},dst=/overrides,readonly"]

    def definition_dir(self, suite):
        """Where a suite's slots are planned from: the definition its trials apply, as they see it."""
        if (self.dir / "overrides" / "definition").is_dir():
            self.overrides()
            return self.overrides_view / "definition"
        return suite["view"] / suite["path"]

    def suite_view(self, suite):
        """The fixtures one suite's trials see: its own directory filtered to the run's splits, made once.
        A view whose suites directory is now at another commit or gives it other inputs is refused."""
        source_root = self.fixtures / suite["path"]
        pack_config, excluded_rel = self.selection(source_root, f"suite {suite['id']}")
        current = {"source": str(self.fixtures), "splits": sorted(set(self.config["splits"])),
                   "suites_commit": self.config.get("suites_commit"),
                   "inputs_sha256": inputs_digest(source_root, excluded_rel)}

        def build(staging):
            self.stage(source_root, staging / suite["path"], excluded_rel, pack_config)
            if inputs_digest(source_root, excluded_rel) != current["inputs_sha256"]:
                raise SystemExit(f"suite {suite['id']}: {source_root} changed while run {self.name} staged it; "
                                 "start a new run directory")

        return self.staged_view(f"suite {suite['id']}", self.dir / "views" / suite["id"],
                                self.dir / "stamps" / f"{suite['id']}.json", self.dir / "tmp" / suite["id"],
                                current, build)

    def checked_suites_commit(self, when):
        """The suites directory's revision, which must be the one run.json records."""
        recorded, found = self.config.get("suites_commit"), registry.revision(self.fixtures)
        if found != recorded:
            raise SystemExit(f"run {self.name} recorded its suites directory {self.fixtures} at commit {recorded}, "
                             f"which {when} is at commit {found}; start a new run directory")
        return found

    def registered(self):
        """The suite ids the run selects and every registered suite. Only `all` reads the default list, so a
        run of named suites is not refused for a default list that names suites this directory lacks."""
        requested = self.config["suites"]
        if "all" not in requested:
            return requested, registry.suites(self.fixtures)
        matrix = registry.matrix(self.source(), self.fixtures)
        return [s for selection in requested for s in (matrix["default"] if selection == "all" else [selection])], matrix["suites"]

    def plan(self):
        if not self.fixtures.is_dir():
            raise SystemExit(f"run {self.name} has no suites at {self.fixtures}: name the suites directory as "
                             "suites_dir in run.json (run-container.sh start --suites-dir)")
        self.checked_suites_commit("before its views are staged")
        selected, registered = self.registered()
        suites = {}
        eligible = []
        for suite_id in selected:
            suite = next((s for s in registered if s["id"] == suite_id), None)
            if suite is None:
                raise SystemExit(f"unknown suite {suite_id!r}; see scripts/evals/run-ladder.sh list")
            checked("suite", suite_id)
            suites[suite_id] = {**suite, "view": self.suite_view(suite)}
            root = self.definition_dir(suites[suite_id])
            definition = load(root / "pack_config.json")["eval_definitions"][0]
            for relative in definition["cases"]:
                case = load(root / relative)
                if not self.cases or case["case_id"] in self.cases:
                    eligible.append((suite_id, case["case_id"], case["split"], case_weight(case)))
        self.suites_commit = self.checked_suites_commit("after its views were staged")
        missing = self.cases - {case_id for _, case_id, _, _ in eligible}
        if missing:
            raise SystemExit(f"cases absent from the selected suite and splits: {', '.join(sorted(missing))}")
        if not eligible:
            raise SystemExit("the selected suites and splits contain no cases")
        planned = []
        specs = {}
        self.slot_weights = {}
        for suite_id, case_id, split, weight in eligible:
            for trial_index in range(self.config["trials"]):
                slot_id = checked("slot", f"{suite_id}.{case_id}.t{trial_index}")
                specs[slot_id] = {
                    "suite": suite_id, "case_id": case_id, "split": split,
                    "trial_index": trial_index,
                    "seed_base": self.config["seed_base"] + trial_index,
                }
                self.slot_weights[slot_id] = weight
                planned.append((slot_id, weight, trial_index, suite_id, case_id))
        self.record_plan({"suites_commit": self.suites_commit, "slots": dict(sorted(specs.items()))})
        for slot_id, spec in specs.items():
            control = self.dir / "slots" / slot_id / "control"
            if not (control / "slot.json").is_file() or load(control / "slot.json") != spec:
                control.mkdir(parents=True, exist_ok=True)
                dump(control / "slot.json", spec)
        if self.order == "lpt":
            planned.sort(key=lambda item: (*(-value for value in item[1]), item[2], item[3], item[4]))
        return [item[0] for item in planned], suites

    def record_plan(self, plan):
        """Keep the run's slot plan in plan.json. Once a slot is done the plan it was run under is the only one resumed."""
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

    def container(self, slot_id):
        return f"gents-eval-{self.digest(slot_id)}"

    def kill(self, name):
        subprocess.run(["docker", "kill", name], capture_output=True)

    def register(self, slot_id, name):
        with self.lock:
            if self.stopping.is_set():
                return False
            self.running[slot_id] = name
            return True

    def cpuset_slices(self):
        """The run's CPU slice slots, up to `cpuset_per_slice` per slice in round-robin order,
        or None when its pool is off."""
        pool = self.config["cpuset_pool"]
        if pool == "off":
            return None
        if pool == "auto":
            cpus = list(range(RESERVED_CPUS, int(self.docker("info", "--format", "{{.NCPU}}"))))
        else:
            cpus = cpu_list(pool)
        width = math.ceil(float(self.config["limits"]["cpus"]))
        slices = [",".join(map(str, cpus[at:at + width])) for at in range(0, len(cpus) - width + 1, width)]
        if not slices:
            raise ValueError(f"cpuset pool {pool} ({len(cpus)} CPUs) has no slice of {width} for one trial; "
                             "start the run with --cpuset-pool off or a CPU list")
        return slices * self.cpuset_per_slice

    @contextlib.contextmanager
    def cpuset(self):
        """A slice from the pool: admission lets no more attempts run than there are slice slots."""
        if self.cpusets is None:
            yield None
            return
        cpus = self.cpusets.get_nowait()
        try:
            yield cpus
        finally:
            self.cpusets.put(cpus)

    def run_slot(self, slot_id, replica, relays, suite, cpus):
        slot = self.dir / "slots" / slot_id
        control = slot / "control"
        logs = self.dir / "logs" / slot_id
        sockets = self.dir / "relay" / self.digest(slot_id)
        logs.mkdir(parents=True, exist_ok=True)
        sockets.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(replica.target, control / "target.json.tmp")
        os.replace(control / "target.json.tmp", control / "target.json")
        name = self.container(slot_id)
        stale = self.docker("ps", "-aq", "--filter", f"name=^/{name}$", "--filter", f"label=gents-eval-run={self.name}")
        if stale.strip():
            self.docker("rm", "-f", name)
        attempt = self.attempts(slot_id) + 1
        socket_path = sockets / "model.sock"
        if len(str(socket_path)) > 100:
            raise ValueError(f"{socket_path} is too long for a unix socket; use a shorter run name or root")
        limits = self.config["limits"]
        timeout = int(limits["trial_secs"])
        exec_timeout = timeout + (INLINE_EXPORT_MARGIN_SECS if self.export_jsonl else 0)
        environment = {"HOME": "/home/user", "NVIDIA_VISIBLE_DEVICES": "void", "GENTS_EVAL_TARGET": replica.name}
        environment["GENTS_EVAL_COMMAND_EXECUTION"] = self.config["command_execution"]
        environment["GENTS_EVAL_AGENT_MEMORY"] = self.agent_memory
        environment["GENTS_EVAL_PER_TRIAL"] = str(self.config["per_trial"])
        environment[registry.SUITES_DIR] = SUITES_MOUNT
        if self.config["command_execution"] == "unrestricted":
            environment["GENTS_EVAL_ALLOW_HOST_BASH"] = "1"
        if self.export_jsonl:
            environment["GENTS_EVAL_EXPORT_JSONL"] = "1"
            environment["GENTS_EVAL_EXPORT_TIMEOUT_SECS"] = str(INLINE_EXPORT_TIMEOUT_SECS)
        uid, gid = os.getuid(), os.getgid()
        eval_disk, workspace_disk = disk_budget_split(limits["disk"])
        start = [
            "docker", "run", "-d", "--rm", "--pull=never", "--name", name,
            "--label", f"gents-eval-run={self.name}", "--label", f"gents-eval-slot={slot_id}",
            "--runtime", "runc", "--network", "none", "--hostname", "workstation", "--user", f"{uid}:{gid}",
            "--read-only",
            "--tmpfs", f"/eval:rw,exec,nosuid,nodev,size={eval_disk},uid={uid},gid={gid},mode=0700",
            "--tmpfs", f"/workspace:rw,exec,nosuid,nodev,size={workspace_disk},uid={uid},gid={gid},mode=0700",
            "--tmpfs", f"/home/user:rw,nosuid,nodev,size=256m,uid={uid},gid={gid},mode=0700",
            "--tmpfs", "/tmp:rw,exec,nosuid,nodev,size=1g,mode=1777",
            "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
            "--cpus", str(limits["cpus"]), "--memory", limits["memory"], "--memory-swap", limits["memory"],
            "--pids-limit", str(limits["pids"]), "--ulimit", "nofile=65536:65536",
            *(["--cpuset-cpus", cpus] if cpus else []),
            *[part for key, value in environment.items() for part in ("--env", f"{key}={value}")],
            "--mount", f"type=bind,src={mount_path(control)},dst=/slot,readonly",
            "--mount", f"type=bind,src={mount_path(sockets)},dst=/relay,readonly",
            "--mount", f"type=bind,src={mount_path(self.dir / 'launcher')},dst=/launcher,readonly",
            "--mount", f"type=bind,src={mount_path(suite['view'])},dst={SUITES_MOUNT},readonly",
            *self.overrides(),
            self.config["image_id"], "sleep", str(exec_timeout + EXPORT_MARGIN_SECS),
        ]
        if not self.register(slot_id, name):
            return
        append(logs / "attempts.jsonl", {"event": "started", "attempt": attempt, "replica": replica.name,
                                         "container": name, "cpuset": cpus, "at": now()})
        log(f"{slot_id}: attempt {attempt} on {replica.name} ({name})")
        relays.start(socket_path, replica, logs / "relay.jsonl")
        status, outcome, export = None, "exited", None
        try:
            subprocess.run(start, check=True, capture_output=True)
            if self.stopping.is_set():
                self.kill(name)
            with open(logs / f"attempt-{attempt}.log", "wb") as output:
                try:
                    status = subprocess.run(["docker", "exec", name, "bash", "/launcher/entrypoint.sh"],
                                            stdout=output, stderr=subprocess.STDOUT, timeout=exec_timeout).returncode
                except subprocess.TimeoutExpired:
                    outcome = "timed out"
                    log(f"{slot_id}: attempt {attempt} passed its {exec_timeout}s limit")
            if self.stopping.is_set():
                outcome = "stopped"
            subprocess.run(["docker", "exec", name, "bash", "-c",
                            "for _ in 1 2 3; do kill -KILL -1 2>/dev/null; sleep 0.2; done"],
                           capture_output=True, timeout=60)
            export = self.export(name, slot / "attempts" / str(attempt), logs, limits)
        finally:
            subprocess.run(["docker", "rm", "-f", name], capture_output=True)
            with self.lock:
                self.running.pop(slot_id, None)
            relays.stop(socket_path)
        self.settle(slot_id, attempt, status, outcome, export)

    def export(self, name, destination, logs, limits):
        shutil.rmtree(destination, ignore_errors=True)
        destination.parent.mkdir(parents=True, exist_ok=True)
        eval_disk, workspace_disk = disk_budget_split(limits["disk"])
        eval_root = destination / "eval"
        process = subprocess.Popen(["docker", "exec", name, "tar", "-C", "/eval", "--numeric-owner", "-cf", "-", "."],
                                   stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        try:
            skipped = extract_export(process.stdout, eval_root, eval_disk + 32 * 1024 * 1024)
            note = {"skipped": skipped[:100], "skipped_count": len(skipped)}
        except (Untrusted, tarfile.TarError, OSError) as error:
            note = {"error": relay.clipped(str(error))}
        finally:
            process.kill()
            process.wait()
        ws_dest = retained_workspace_destination(eval_root, destination / "workspace")
        ws_process = subprocess.Popen(["docker", "exec", name, "tar", "-C", "/workspace", "--numeric-owner", "-cf", "-", "."],
                                      stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        try:
            ws_skipped = extract_export(ws_process.stdout, ws_dest, workspace_disk + 32 * 1024 * 1024)
            if ws_skipped:
                note["workspace_skipped"] = ws_skipped[:100]
                note["workspace_skipped_count"] = len(ws_skipped)
        except (Untrusted, tarfile.TarError, OSError) as error:
            note["workspace_error"] = relay.clipped(str(error))
        finally:
            ws_process.kill()
            ws_process.wait()
        append(logs / "exports.jsonl", {"at": now(), "destination": str(destination), **note})
        return eval_root

    def collect_jsonl(self, slot_id, export, run_id):
        """Copy a finished trial's optional inline JSONL export into run_dir/exports/<slot>.jsonl."""
        destination = self.dir / "exports" / f"{checked('slot', slot_id)}.jsonl"
        try:
            raw = read_untrusted(export, ["export.jsonl"], EXPORT_JSONL_BYTES)
            record = validated_jsonl(raw, run_id)
        except (Untrusted, OSError):
            destination.unlink(missing_ok=True)
            raise
        destination.parent.mkdir(parents=True, exist_ok=True)
        temporary = destination.with_name(destination.name + ".tmp")
        try:
            temporary.write_bytes(raw)
            os.replace(temporary, destination)
        except BaseException:
            temporary.unlink(missing_ok=True)
            destination.unlink(missing_ok=True)
            raise
        return f"exports/{destination.name}", record

    def settle(self, slot_id, attempt, status, outcome, export):
        state = {"attempt": attempt, "exit_code": status, "outcome": outcome, "export": str(export) if export else None}
        try:
            if export is None:
                raise Untrusted("the attempt left no export")
            result = validated_result(untrusted_json(export, ["result.json"], RESULT_BYTES))
            state["run_id"] = result["run_id"]
            if status == 0 and result["exit_code"] == 0 and result["run_id"]:
                state["state"] = "done"
                if self.export_jsonl:
                    try:
                        state["export_jsonl"], record = self.collect_jsonl(slot_id, export, result["run_id"])
                        spec = load(self.dir / "slots" / slot_id / "control" / "slot.json")
                        if record and all(record.get(key) == spec[key] for key in ("case_id", "split")):
                            state["stage_usage"] = stage_usage(record)
                    except (Untrusted, OSError) as error:
                        state["export_jsonl_error"] = relay.clipped(str(error))
                        log(f"{slot_id}: inline export unavailable ({state['export_jsonl_error']})")
            elif status == NOTHING_RAN:
                state["state"] = "refused"
            else:
                state["state"] = outcome if outcome != "exited" else f"exit {status}"
        except Untrusted as error:
            state["state"] = outcome if outcome != "exited" else f"exit {status}"
            state["error"] = relay.clipped(str(error))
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

    def worker(self, replica, work, relays, suites):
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
                    spec = load(self.dir / "slots" / slot_id / "control" / "slot.json")
                    with self.cpuset() as cpus:
                        self.run_slot(slot_id, replica, relays, suites[spec["suite"]], cpus)
                    state = self.state(slot_id).get("state")
                except Exception as error:  # noqa: BLE001 - a slot's failure must not stop its replica's other slots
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
            names = list(self.running.values())
        log("stopping: no new slots; killing this run's running containers")
        for name in names:
            self.kill(name)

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
            slots, suites = self.plan()
            pending = [slot_id for slot_id in slots if not self.done(slot_id)]
            if pending:
                image_id = self.config["image_id"]
                try:
                    self.docker("image", "inspect", "--format", "{{.Id}}", image_id)
                except subprocess.CalledProcessError as error:
                    raise SystemExit(f"pinned image {image_id} is unavailable: {error.stderr.strip()}") from error
            workers = len(self.replicas) * self.config["per_replica"]
            slices = self.cpuset_slices()
            at_once = min(workers, self.config.get("max_running") or workers, len(slices) if slices else workers)
            self.admission = threading.BoundedSemaphore(at_once)
            if slices:
                self.cpusets = queue.Queue()
                for cpus in slices:
                    self.cpusets.put(cpus)
                base_count = len(slices) // self.cpuset_per_slice
                base_desc = " ".join(slices[:base_count])
                cpusets_desc = (
                    f"{len(slices)} ({base_count}x{self.cpuset_per_slice}: {base_desc})"
                    if self.cpuset_per_slice > 1
                    else base_desc
                )
            else:
                cpusets_desc = "off"
            log(f"run {self.name}: {len(slots)} slots, {len(pending)} to run on "
                f"{', '.join(r.name for r in self.replicas)} x {self.config['per_replica']}, "
                f"at most {at_once} at once, {self.config['per_trial']} call(s) per trial, "
                f"order {self.order}, export_jsonl {'on' if self.export_jsonl else 'off'}, "
                f"cpusets {cpusets_desc}")
            work = queue.PriorityQueue()
            for index, slot_id in enumerate(pending):
                work.put((self.slot_priority(slot_id, 0, index), index, slot_id))
            relays = Relays()
            threads = [
                threading.Thread(target=self.worker, args=(replica, work, relays, suites))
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
    for key in ("outcome", "error", "run_id", "export_jsonl", "export_jsonl_error", "stage_usage"):
        if key in state:
            entry[key] = state[key]
    if entry["state"] != "done":
        return entry
    try:
        report = untrusted_json(pathlib.Path(state["export"]),
                                ["home", "eval", "runs", str(state["run_id"]), "report.json"], REPORT_BYTES)
        entry.update(validated_report(report, spec["case_id"]))
    except (Untrusted, ValueError) as error:
        entry["state"] = "unreadable"
        entry["error"] = relay.clipped(str(error))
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
        totals[key] = sum(entry.get(key) or 0 for entry in entries)
    divergences = []
    for entry in entries:
        divergences += [item for item in entry.get("divergences") or [] if item not in divergences]
    unrecorded = sum(entry["state"] == "done" and entry.get("divergences") is None for entry in entries)
    if unrecorded:
        divergences.append({"severity": "narrows", "kind": "divergences_unrecorded",
                            "detail": f"{unrecorded} slot(s) ran an image whose runs do not record how they differ from a production node"})
    host_bash = run.config["command_execution"] == "unrestricted"
    summary = {
        "run": run.name, "image": run.config["image"], "image_id": run.config["image_id"],
        "image_commit": run.config.get("image_commit"),
        "suites_dir": run.config.get("suites_dir"), "suites_commit": run.suites_commit,
        "command_execution": run.config["command_execution"],
        "agent_memory": run.agent_memory,
        "results": "unauthenticated" if host_bash else "grader-written",
        "results_note": (
            "host bash ran as the uid of each trial's runner and grader, so the trial could rewrite its own "
            "result.json and report.json; treat these results as unauthenticated"
            if host_bash else
            "no host bash: the trial's file tools were confined to its workspace, so only its runner and "
            "grader wrote result.json and report.json"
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

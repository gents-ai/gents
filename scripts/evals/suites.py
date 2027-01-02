#!/usr/bin/env python3
"""The native Engineer eval suites and the one subject they all run.

  suites.py list TRIALS                 split, stage and check counts per suite
  suites.py select SELECTION SHARD      suite ids SELECTION names (`all` is the default list)
  suites.py field SUITE KEY             one field of a suite (path, directory, definition_id)
  suites.py cases --json [--split SPLIT]  every case: suite, case_id, split, stages, checks, path
  suites.py prepare-subject SUITE DEST  the subject a suite's trials run, at DEST
  suites.py stage-definition SRC DEST   SRC as a trial may read it, at DEST: without its grader vectors or .git
  suites.py command-execution           the mode GENTS_EVAL_COMMAND_EXECUTION requests
  suites.py agent-memory                the mode GENTS_EVAL_AGENT_MEMORY requests
  suites.py launcher-divergences OUT    what only the launcher sees sets this launch apart from a production node
  suites.py banner FILE...              the block that says how a launch differs, from those lists and subject receipts

The suites are a directory outside this repository: `--suites-dir DIR`, given
before or after the command, or else GENTS_EVAL_SUITES_DIR.

A suite is a `suite.json` beside its definition's `pack_config.json` under
the suites directory: its `id`, `title`, `coverage`, the `subject_fixtures`
it layers on the subject and the `unvectored_cases` its `vectors/` do not yet
cover. A directory that holds a `suite.json` is one suite and nothing beneath
it is another; no suite is looked for under a directory whose name starts
with a dot. The grader vectors in a suite's `vectors/` hold the expected
answers, so no trial is given them. The directory's `matrix.json`, or else
`scripts/evals/matrix.json`, keeps only the `default` list `all` runs: every
id in it names a suite, which a launch of one named suite does not check.

Every suite runs the Engineer `gents init --engineer` makes on a fresh home
at the commit under test: `$GENTS_BIN utils eval subject` writes it from
init's own code, and each trial installs the definition's core packs on it
as init installs them. GENTS_EVAL_SUBJECT replaces it with a subject
directory for every suite prepared.

A subject fixture adds to that Engineer what a user's node could plausibly
hold, and the suite's README says why; `gents utils eval subject --suite`
layers it and refuses one that would change or drop anything. Each fixture
has a `name`, a `why` and any of
  documents     {key: [document, ...]}: new agents, contexts, tools, skills,
                datastore_tool_surfaces or agent_targets, each under an id the
                subject does not have;
  engineer      {"context"|"tools": {...}}: fields added to the Engineer's
                own Context or Tools, each one the document leaves unset or
                items appended to a list it has;
  slot_agents   [agent_slot, ...]: new agents run by the Engineer's
                inference slot;
  assets        [path, ...]: files or directories under the suite directory
                the subject carries.
A core pack init installs but leaves off is turned on by the definition's
`subject.enabled_core_packs` instead, as `gents config pack starter --enable`
does.

Every prepared subject's Engineer runs commands in the mode
GENTS_EVAL_COMMAND_EXECUTION names (default `off`): `off` leaves it no host
bash and so no background processes; `unrestricted` keeps the bash and
background processes init gives it (a GENTS_EVAL_SUBJECT keeps its own),
which a trial holds only inside an isolating container
(scripts/evals/run-container.sh); the launcher sets the definition's
`subject.host_bash` to match.

Every run records how its subjects and conditions differ from a production
node running the Engineer `gents init --engineer` makes: the run finds what it
can in its subjects and definition, and `--divergences` adds what only the
launcher sees. Each is `narrows` (removes, narrows or replaces what ships) or
`adds` (a fixture a user's node could plausibly hold).
"""
import collections
import json
import os
import pathlib
import posixpath
import re
import shutil
import subprocess
import sys
import tempfile

SUITES_DIR = "GENTS_EVAL_SUITES_DIR"
MATRIX = pathlib.PurePosixPath("scripts/evals/matrix.json")
SPLITS = ("train", "validation", "held_out")
SUITE_KEYS = {"id", "title", "coverage", "subject_fixtures", "blocked_reason", "unvectored_cases"}
SUITE_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*")
VECTORS = "vectors"
WITHHELD = (VECTORS, ".git")
FIXTURE_KEYS = {"name", "why", "documents", "engineer", "slot_agents", "assets"}
COMMAND_EXECUTION = ("off", "unrestricted")
AGENT_MEMORY = ("default", "off")


def count(value):
    return value if type(value) is int and value >= 0 else None


def validate_slot_report(view, run_id, spec):
    """Check the identity of a single contained trial at grading and retention."""
    report = view["report"]
    run = report["run"]
    for key, required in (("run_id", run_id), ("split", spec["split"]),
                          ("seed_base", spec["seed_base"]), ("trials_per_case", 1)):
        if run[key] != required:
            raise ValueError(f"report {key} does not match the planned slot")
    if len(report["cells"]) != 1 or report["cells"][0]["cell_id"] != "engineer":
        raise ValueError("expected one engineer cell in the report")
    cell = report["cells"][0]
    if len(cell["slots"]) != 1:
        raise ValueError("expected one trial in the report")
    trial = cell["slots"][0]
    if trial["case_id"] != spec["case_id"] or trial["trial_index"] != 0:
        raise ValueError("report trial does not match the planned case and index")


def total_counts(values):
    counts = [count(value) for value in values]
    return sum(counts) if counts and None not in counts else None


def located(explicit=None):
    """The suites directory: EXPLICIT, else GENTS_EVAL_SUITES_DIR."""
    named = explicit or os.environ.get(SUITES_DIR)
    if not named:
        raise SystemExit(f"the eval suites live outside this repository: pass --suites-dir DIR or set {SUITES_DIR} "
                         "to the directory that holds them")
    directory = pathlib.Path(named)
    if not directory.is_dir():
        raise SystemExit(f"the suites directory {named} is not a directory")
    return directory.resolve()


def registered(directory):
    """DIRECTORY when it holds a suite.json, else the suites under its children whose names start with no dot."""
    if (directory / "suite.json").is_file():
        return [directory]
    return [found for child in sorted(directory.iterdir()) if child.is_dir() and not child.name.startswith(".")
            for found in registered(child)]


def _definition(directory):
    return json.loads((directory / "pack_config.json").read_text())["eval_definitions"][0]


def suites(fixtures):
    """Every suite under FIXTURES, ordered by path, with its directory and definition id."""
    fixtures = pathlib.Path(fixtures)
    found, ids, definitions = [], set(), set()
    for directory in registered(fixtures):
        path = directory / "suite.json"
        suite = json.loads(path.read_text())
        relative = path.parent.relative_to(fixtures).as_posix()
        unknown = set(suite) - SUITE_KEYS
        missing = {"id", "title", "coverage"} - set(suite)
        if unknown or missing:
            raise SystemExit(f"{relative}/suite.json: unknown keys {sorted(unknown)}, missing {sorted(missing)}")
        if not isinstance(suite["id"], str) or not SUITE_ID.fullmatch(suite["id"]):
            raise SystemExit(f"{relative}/suite.json: id {suite['id']!r} must match {SUITE_ID.pattern}")
        unvectored = suite.get("unvectored_cases", 0)
        if type(unvectored) is not int or unvectored < 0:
            raise SystemExit(f"{relative}/suite.json: unvectored_cases {unvectored!r} must be a non-negative integer")
        names = set()
        for fixture in suite.get("subject_fixtures", []):
            name = fixture.get("name")
            if set(fixture) - FIXTURE_KEYS or not name or not fixture.get("why") or name in names:
                raise SystemExit(f"{relative}/suite.json: a subject fixture needs a distinct name and a why, "
                                 f"and takes only {sorted(FIXTURE_KEYS)}: {fixture}")
            names.add(name)
        definition_id = _definition(path.parent)["definition_id"]
        suite = dict(suite, path=relative, directory=str(path.parent), definition_id=definition_id)
        if suite["id"] in ids or suite["definition_id"] in definitions:
            raise SystemExit(f"{relative}/suite.json: suite {suite['id']} or definition {suite['definition_id']} is registered twice")
        ids.add(suite["id"])
        definitions.add(suite["definition_id"])
        found.append(suite)
    return found


def matrix(root, fixtures):
    """The default list, FIXTURES' own or else ROOT's, and every suite; a default id must name a suite."""
    own = pathlib.Path(fixtures) / "matrix.json"
    default = json.loads((own if own.is_file() else pathlib.Path(root) / MATRIX).read_text())["default"]
    found = suites(fixtures)
    known = {suite["id"] for suite in found}
    if unknown := [suite for suite in default if suite not in known]:
        raise SystemExit(f"matrix.json default names no suite.json: {unknown}")
    return {"default": default, "suites": found}


def suite(fixtures, suite_id):
    matches = [found for found in suites(fixtures) if found["id"] == suite_id]
    if len(matches) != 1:
        raise SystemExit(f"no suite {suite_id}")
    return matches[0]


def select(root, fixtures, selection, shard):
    """A named suite needs only the registry: a container's fixtures hold the running suite alone."""
    try:
        index, total = map(int, shard.split("/"))
        if not 1 <= index <= total:
            raise ValueError()
    except ValueError:
        raise SystemExit("GENTS_EVAL_SHARD must be INDEX/COUNT with 1 <= INDEX <= COUNT")
    if selection == "all":
        matches = matrix(root, fixtures)["default"]
    else:
        matches = [s["id"] for s in suites(fixtures) if selection in [s["id"], s["id"].split("-")[0]]]
        if len(matches) != 1:
            raise SystemExit("unknown or ambiguous suite: " + selection)
    selected = matches[index - 1::total]
    if not selected:
        raise SystemExit("this shard selects no suites")
    return selected


def case_entries(fixtures):
    for registered in suites(fixtures):
        directory = pathlib.Path(registered["directory"])
        definition = _definition(directory)
        for relative in definition["cases"]:
            case = json.loads((directory / relative).read_text())
            yield registered, definition, case, relative


def cases(fixtures, split=None):
    """Every case in suite then definition order, or only SPLIT's, with its path under FIXTURES."""
    if split is not None and split not in SPLITS:
        raise SystemExit(f"--split must be one of {', '.join(SPLITS)}, not {split!r}")
    found = []
    for registered, _, case, relative in case_entries(fixtures):
        if split in (None, case["split"]):
            stages = case["stages"]
            found.append({"suite": registered["id"], "case_id": case["case_id"], "split": case["split"],
                          "stages": len(stages), "checks": sum(len(stage.get("checks", [])) for stage in stages),
                          "path": posixpath.normpath(posixpath.join(registered["path"], relative))})
    return found


def listing(root, fixtures, trials):
    by_suite = collections.defaultdict(list)
    for case in cases(fixtures):
        by_suite[case["suite"]].append(case)
    lines = [f"{'Suite':<20} {'Train':>5} {'Valid':>5} {'Held':>5} {'Stages':>6} {'Checks':>6}  Coverage"]
    for found in matrix(root, fixtures)["suites"]:
        own = by_suite[found["id"]]
        splits = collections.Counter(case["split"] for case in own)
        lines.append(f"{found['id']:<20} {splits['train']:>5} {splits['validation']:>5} {splits['held_out']:>5} {sum(case['stages'] for case in own):>6} {sum(case['checks'] for case in own):>6}  {', '.join(found['coverage'])}")
        if "blocked_reason" in found:
            lines.append("  " + found["blocked_reason"])
    lines.append(f"Stage/check totals include held-out cases; each selected case runs {trials} trials.")
    return "\n".join(lines)


def command_execution():
    mode = os.environ.get("GENTS_EVAL_COMMAND_EXECUTION") or "off"
    if mode not in COMMAND_EXECUTION:
        raise SystemExit(f"GENTS_EVAL_COMMAND_EXECUTION must be one of {', '.join(COMMAND_EXECUTION)}, not {mode!r}")
    return mode


def agent_memory():
    mode = os.environ.get("GENTS_EVAL_AGENT_MEMORY", "default")
    if mode not in AGENT_MEMORY:
        raise SystemExit(f"GENTS_EVAL_AGENT_MEMORY must be one of {', '.join(AGENT_MEMORY)}, not {mode!r}")
    return mode


def stage_definition(source, destination):
    """SOURCE's contents in a fresh DESTINATION, without the WITHHELD entries at its top or any link to them.
    Neither directory may be, hold or lie in the other, and a DESTINATION that is a link is replaced, never
    followed, so replacing DESTINATION never removes SOURCE."""
    if not pathlib.Path(source).is_dir():
        raise SystemExit(f"the definition source {source} is not a directory")
    source, destination = pathlib.Path(source).resolve(), pathlib.Path(os.path.abspath(destination))
    destination = destination.parent.resolve() / destination.name
    if source == destination or source in destination.parents or destination in source.parents:
        raise SystemExit(f"the definition source {source} and its copy {destination} overlap")
    withheld = [source / name for name in WITHHELD]

    def ignored(directory, names):
        found = [name for name in names if pathlib.Path(directory) / name in withheld]
        for name in names:
            entry = pathlib.Path(directory) / name
            if entry.is_symlink():
                target = entry.resolve()
                if any(target == path or path in target.parents for path in withheld):
                    found.append(name)
        return found

    destination.parent.mkdir(parents=True, exist_ok=True)
    staging = pathlib.Path(tempfile.mkdtemp(dir=destination.parent, prefix=".staging-"))
    try:
        shutil.copytree(source, staging / "copy", symlinks=True, ignore=ignored)
        if destination.is_symlink() or destination.is_file():
            destination.unlink()
        elif destination.exists():
            shutil.rmtree(destination)
        os.replace(staging / "copy", destination)
    finally:
        shutil.rmtree(staging, ignore_errors=True)
    return destination


def memory_off_suite(destination):
    suite_file = destination / "suite.json"
    definition = json.loads(suite_file.read_text())
    definition.setdefault("subject_fixtures", []).append({
        "name": "benchmark-memory-off",
        "why": "Control arm for comparison with the shipped Engineer's memory setting",
        "engineer": {"tools": {"built_ins": {"enable_memory_tool": False}}},
    })
    suite_file.write_text(json.dumps(definition, indent=2) + "\n")
    return destination


def gents_binary():
    binary = os.environ.get("GENTS_BIN") or shutil.which("gents")
    if not binary:
        raise SystemExit("set GENTS_BIN to the gents binary of the commit under test: it writes the subject")
    return binary


def prepare_subject(fixtures, suite_id, destination):
    """The subject SUITE_ID's trials run, at DESTINATION: the Engineer the gents binary's init makes
    (or GENTS_EVAL_SUBJECT) in the requested command execution mode, with the suite's fixtures.
    The subject is layered from a staged copy of the suite, so it can carry nothing a trial may not read."""
    destination = pathlib.Path(destination)
    source = pathlib.Path(suite(fixtures, suite_id)["directory"])
    mode = agent_memory()
    override = os.environ.get("GENTS_EVAL_SUBJECT")
    if mode == "off" and override:
        raise SystemExit("GENTS_EVAL_AGENT_MEMORY=off requires the shipped Engineer subject")
    if destination.exists():
        shutil.rmtree(destination)
    with tempfile.TemporaryDirectory() as scratch:
        source = stage_definition(source, pathlib.Path(scratch) / source.name)
        if mode == "off":
            memory_off_suite(source)
        command = [gents_binary(), "utils", "eval", "subject", "--out", str(destination),
                   "--command-execution", command_execution(), "--suite", str(source)]
        if override:
            command += ["--from", override]
        written = subprocess.run(command, capture_output=True, text=True)
    if written.returncode != 0:
        raise SystemExit(f"gents utils eval subject failed: {written.stderr.strip()}")
    receipt(destination).write_text(written.stdout)
    return destination


def receipt(subject):
    return subject.with_name(subject.name + ".receipt.json")


def git(root, *arguments):
    try:
        found = subprocess.run(["git", "-C", str(root), *arguments], capture_output=True, text=True)
    except OSError:
        return None
    return found.stdout.strip() if found.returncode == 0 else None


def changed(directory, *paths):
    """Whether PATHS under DIRECTORY differ from its checkout's commit, untracked files included whatever
    `status.showUntrackedFiles` says; None outside a checkout. A `git status` that fails is refused, never clean."""
    if not git(directory, "rev-parse", "HEAD"):
        return None
    status = git(directory, "status", "--porcelain", "--untracked-files=all", "--", *paths)
    if status is None:
        raise SystemExit(f"git status failed in {directory}, so whether it differs from its commit is unknown")
    return bool(status)


def revision(directory):
    """The commit DIRECTORY's checkout is at, `-dirty` when anything under DIRECTORY differs from it; None outside a checkout."""
    head = git(directory, "rev-parse", "HEAD")
    if not head:
        return None
    return f"{head}-dirty" if changed(directory, ".") else head


def launcher_divergences(root, fixtures, built_here):
    """What only the launcher sees sets this launch apart from a production node."""
    root = pathlib.Path(root)
    found = []

    def narrows(kind, detail):
        found.append({"severity": "narrows", "kind": kind, "detail": detail})

    if os.environ.get("GENTS_EVAL_DEFINITION_SOURCE"):
        narrows("definition_override", f"the definitions come from GENTS_EVAL_DEFINITION_SOURCE="
                f"{os.environ['GENTS_EVAL_DEFINITION_SOURCE']}, not the suites directory")
    if agent_memory() == "off":
        narrows("agent_memory_off", "the Engineer's built-in memory is disabled for this run")
    version = subprocess.run([gents_binary(), "runtime", "version"], capture_output=True, text=True).stdout
    built = re.search(r"\(([0-9a-f]{7,40})(?:-dirty)?(?:, tag [^\s)]+)?\)", version)
    binary = built.group(1) if built else None
    image = os.environ.get("GENTS_IMAGE_COMMIT")
    checkout = git(root, "rev-parse", "HEAD") or image
    same = binary and checkout and (binary.startswith(checkout) or checkout.startswith(binary))
    if not binary or not checkout:
        narrows("binary_unchecked", f"the commit of the gents binary ({binary or 'unknown'}) or of the launcher "
                f"checkout ({checkout or 'unknown'}) is unknown, so the binary is not checked against its launcher")
    elif not same:
        narrows("binary_not_checkout", f"gents was built from {binary}, the launcher checkout is at {checkout}")
    if not image and not git(fixtures, "rev-parse", "HEAD"):
        narrows("suites_unversioned", f"the suites directory {fixtures} is in no git checkout, so these results "
                "cannot be tied to a suites revision")
    if changed(root, "scripts/evals") or changed(fixtures, "."):
        narrows("checkout_dirty", "the suites or the launcher have uncommitted changes")
    if image and binary and (image.startswith(binary) or binary.startswith(image)):
        pass
    elif built_here:
        packs = pathlib.Path(os.environ.get("GENTS_CORE_PACKS_DIR") or root / "target/core-packs")
        stamp = (packs / "SOURCE").read_text().strip() if (packs / "SOURCE").is_file() else None
        current = subprocess.run(["bash", "scripts/starter-bundle-stamp.sh"], cwd=root, capture_output=True,
                                 text=True).stdout.strip()
        if (stamp and stamp.endswith("-unpinned")) or current.endswith("-unpinned"):
            narrows("core_packs_unpinned", f"the core packs this gents embeds ({stamp or 'unknown'}) or this "
                    f"checkout's ({current or 'unknown'}) come from an unpinned working tree of the packs "
                    f"repository, whose contents no stamp records; unset GENTS_PACKS_UNPINNED and run "
                    f"`make core-packs` before building")
        elif not stamp or "unknown" in current or stamp != current:
            narrows("core_packs_not_rebuilt", f"the core packs this gents embeds were built from sources "
                    f"{stamp or 'unknown'}, not this checkout's {current or 'unknown'}; run "
                    f"`make core-packs` before building")
    else:
        narrows("core_packs_unchecked", "the core packs GENTS_BIN embeds are not checked against this checkout")
    return found


def read_divergences(paths):
    """The divergences in launcher lists and subject receipts, each receipt's under its suite."""
    divergences = []
    for path in map(pathlib.Path, paths):
        loaded = json.loads(path.read_text() or "[]")
        if isinstance(loaded, dict):
            suite_id = path.name.removesuffix(".receipt.json")
            loaded = [dict(item, cell=item.get("cell") or suite_id) for item in loaded.get("divergences", [])]
        divergences += [item for item in loaded if item not in divergences]
    return divergences


def banner(divergences, color=False):
    """The block that opens a launch's output, or one plain line when it has no divergence."""
    if not divergences:
        return ("divergences: none; the subject and conditions are the Engineer `gents init --engineer` makes, "
                "as a production node runs it")
    narrowing = sum(item["severity"] == "narrows" for item in divergences)
    rule = "!" * 78
    lines = [rule, f"!! NOT THE SHIPPED ENGINEER: {narrowing} difference(s) that remove, narrow or replace what it "
                   f"ships, {len(divergences) - narrowing} addition(s)"]
    for item in sorted(divergences, key=lambda item: (item["severity"] != "narrows", item.get("cell") or "", item["kind"])):
        where = f"[{item['cell']}] " if item.get("cell") else ""
        lines.append(f"!! {item['severity'].upper():<7} {where}{item['kind']}: {item['detail']}")
    lines.append(rule)
    text = "\n".join(lines)
    return f"\033[1;31m{text}\033[0m" if color else text


def taken(arguments, flag):
    """ARGUMENTS without FLAG and its value, and that value, wherever it stands."""
    rest, value, pending = [], None, iter(arguments)
    for argument in pending:
        if argument == flag:
            value = next(pending, None)
            if value is None:
                raise SystemExit(f"{flag} needs a value")
        elif argument.startswith(flag + "="):
            value = argument.split("=", 1)[1]
        else:
            rest.append(argument)
    return rest, value


def main(argv):
    root = pathlib.Path(__file__).resolve().parents[2]
    argv, explicit = taken(argv, "--suites-dir")
    command, *arguments = argv or ["help"]

    def fixtures():
        return located(explicit)

    if command == "list" and len(arguments) == 1:
        print(listing(root, fixtures(), int(arguments[0])))
    elif command == "select" and len(arguments) == 2:
        print("\n".join(select(root, fixtures(), *arguments)))
    elif command == "field" and len(arguments) == 2:
        print(suite(fixtures(), arguments[0])[arguments[1]])
    elif command == "cases" and taken(arguments, "--split")[0] == ["--json"]:
        print(json.dumps(cases(fixtures(), taken(arguments, "--split")[1]), indent=2))
    elif command == "prepare-subject" and len(arguments) == 2:
        print(prepare_subject(fixtures(), *arguments))
    elif command == "stage-definition" and len(arguments) == 2:
        print(stage_definition(*arguments))
    elif command == "command-execution" and not arguments:
        print(command_execution())
    elif command == "agent-memory" and not arguments:
        print(agent_memory())
    elif command == "launcher-divergences" and len(arguments) == 1:
        found = launcher_divergences(root, fixtures(), os.environ.get("GENTS_EVAL_BUILT") == "1")
        pathlib.Path(arguments[0]).write_text(json.dumps(found, indent=2) + "\n")
    elif command == "banner" and arguments:
        print(banner(read_divergences(arguments), color=sys.stderr.isatty()))
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])

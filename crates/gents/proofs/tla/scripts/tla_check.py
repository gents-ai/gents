#!/usr/bin/env python3
"""Model-check TLA+ configurations and compare TLC's result with each header.

  tla_check.py run (--all | --spec S | --config C | --crate C | --lean O | --files F)... [--fresh]
  tla_check.py select --files F      print the specs a change selects
  tla_check.py check-headers         validate every spec and config header
  tla_check.py install               install the pinned JDK and tla2tools.jar

`run`, `select` and `check-headers` check this repository's specs unless told
otherwise: `--tla-dir` names another spec directory and `--repo-root` its
repository (default: the checkout holding it), `--library-dir` adds a module
directory TLC searches after `<tla-dir>/generated` (a module name two searched
directories hold is refused), `--schema` names the
family schemas whose keys a `lean:` owner may be, `--proofs-dir` the Lean
source roots a `models:` declaration may be in, and `--no-workspace-crates`
checks a repository without a Cargo workspace, where every spec names
`\\* crates: none`.

Header grammar (AGENTS.md). A config `MC*.cfg` (or `Sanity.cfg`) starts with an
optional `\\* spec: <Spec>` line, naming the spec TLC model-checks for it when
no `MC*.tla` module is named after the config, and then exactly one of

  \\* expect: holds
  \\* expect: deadlock
  \\* expect: violates <Name>
  \\* expect: violates <Name> initially

optionally followed by `\\* states: <N>`, the fewest distinct states TLC must
find (default 2, so a model whose initial predicate admits nothing or nothing
past its first state does not pass). A spec `X.tla` follows its `---- MODULE X ----` line with

  \\* lean: none | <Lean.owner>[, <Lean.owner>]...
  \\* crates: none | <crate>[, <crate>]...

and optionally, in this order,

  \\* models: <Lean.declaration>[, <Lean.declaration>]...
  \\* paths: <repository path>[, <repository path>]...
  \\* traces: violates

A `lean:` owner is a conformance function the spec reads from its generated
`LeanDecision_<Namespace>` module; a `models:` declaration is Lean the spec
restates by hand, named so that changing it selects the spec. A `paths:` entry
is a file or directory outside any crate the spec models; a change to it, or
under it, selects the spec.

TLC runs in breadth-first model-checking mode with one worker and a fixed
fingerprint polynomial, so the first violation it reports is reproducible.
Its outcome is therefore a function of the bytes it reads, and `run` records
each outcome under a digest of those bytes (see `result_key`) in the user
cache, shared by every checkout on the host. A later run with the same digest
reuses the outcome, judged against the header again; `--fresh` runs TLC anyway.
`traces --check` records the digests of the traces a configuration yields the
same way (see `trace_key`) and compares the checked-in files with them; a
record the files do not match is not trusted, and TLC runs again.
"""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.request
from collections import namedtuple
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

TLA = Path(__file__).resolve().parents[1]
ROOT = TLA.parents[3]
GENERATED = TLA / "generated"
PROOFS_LEAN = ROOT / "crates/gents/proofs/Proofs"
SCHEMA = ROOT / "crates/gents-lean-vocab/families.schema.json"

# tla2tools v1.8.0 is a nightly rebuilt in place; v1.7.4 is the newest
# release whose jar does not change under its URL.
TLA_TOOLS = {
    "version": "1.7.4",
    "url": "https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar",
    "sha256": "936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88",
}
# TLC's parser and evaluator recurse per nested operand; Java's default thread
# stack (512k on some platforms) is too small for the larger specs.
JVM_OPTIONS = ["-Xss16m", "-XX:+UseParallelGC"]
JDK_RELEASE = "jdk-17.0.21+9"
JDK_BASE = "https://github.com/adoptium/temurin17-binaries/releases/download/jdk-17.0.21%2B9/"
JDKS = {
    ("Linux", "x86_64"): ("OpenJDK17U-jdk_x64_linux_hotspot_17.0.21_9.tar.gz",
                          "8b9b611d917e3dfd8419d3566b5949226f69b052fed7e109c1368add1dfe8711"),
    ("Linux", "aarch64"): ("OpenJDK17U-jdk_aarch64_linux_hotspot_17.0.21_9.tar.gz",
                           "3e4eca7ead088f080af1476007decf010a240a1eb4e1e78c54fa32fbcc347084"),
    ("Darwin", "arm64"): ("OpenJDK17U-jdk_aarch64_mac_hotspot_17.0.21_9.tar.gz",
                          "78b08c7f5a0598242d5719c022e19479cb4a3aa45c37c19726a757a469ed1c15"),
    ("Darwin", "x86_64"): ("OpenJDK17U-jdk_x64_mac_hotspot_17.0.21_9.tar.gz",
                           "868f5c672b3389fdbe48e44f94ae170f01668b1401360944fc7159d7cc9772cc"),
}

IDENT = r"[A-Za-z_][A-Za-z0-9_]*"
LEAN_NAME = r"[A-Za-z_][A-Za-z0-9_'?!]*(?:\.[A-Za-z_][A-Za-z0-9_'?!]*)+"
CRATE = r"[a-z][a-z0-9_-]*"
EXPECT = re.compile(rf"\\\* expect: (holds|deadlock|violates ({IDENT})( initially)?)")
SPEC_LINE = re.compile(rf"\\\* spec: ({IDENT})")
STATES = re.compile(r"\\\* states: ([1-9][0-9]*)")
DEFAULT_FLOOR = 2
MODULE = re.compile(rf"-{{4,}} MODULE ({IDENT}) -{{4,}}")
LEAN = re.compile(rf"\\\* lean: (none|{LEAN_NAME}(?:, {LEAN_NAME})*)")
CRATES = re.compile(rf"\\\* crates: (none|{CRATE}(?:, {CRATE})*)")
REPO_PATH = r"[A-Za-z0-9_.@+-]+(?:/[A-Za-z0-9_.@+-]+)*"
OPTIONAL = {"models": re.compile(rf"\\\* models: ({LEAN_NAME}(?:, {LEAN_NAME})*)"),
            "paths": re.compile(rf"\\\* paths: ({REPO_PATH}(?:, {REPO_PATH})*)"),
            "traces": re.compile(r"\\\* traces: (violates)")}
MODULE_PREFIX = "LeanDecision_"

CFG_KEYWORDS = ("CONSTANT", "CONSTANTS", "INIT", "NEXT", "SPECIFICATION", "INVARIANT", "INVARIANTS",
                "PROPERTY", "PROPERTIES", "CHECK_DEADLOCK", "SYMMETRY", "VIEW", "CONSTRAINT",
                "CONSTRAINTS", "ACTION_CONSTRAINT", "ACTION_CONSTRAINTS", "POSTCONDITION", "ALIAS")


class HeaderError(Exception):
    pass


# ---- headers and the spec graph ----

CODE_TOKEN = re.compile(r'"(?:\\.|[^"\\\n])*"|\(\*|\\\*[^\n]*')
COMMENT_TOKEN = re.compile(r"\(\*|\*\)")


def strip_comments(text):
    """`text` without its comments: `\\*` to the end of its line and `(* *)`,
    which nests. Neither starts inside a string literal."""
    kept, position, depth = [], 0, 0
    while True:
        token = (COMMENT_TOKEN if depth else CODE_TOKEN).search(text, position)
        if token is None:
            break
        if depth:
            depth += 1 if token.group() == "(*" else -1
        else:
            kept.append(text[position:token.start()])
            if token.group() == "(*":
                depth = 1
                kept.append(" ")
            elif token.group().startswith('"'):
                kept.append(token.group())
        position = token.end()
    return "".join(kept) + ("" if depth else text[position:])


def cfg_sections(text):
    """Keyword -> the names listed under it, for a TLC configuration."""
    canonical = {"CONSTANT": "CONSTANTS", "INVARIANTS": "INVARIANT", "PROPERTIES": "PROPERTY",
                 "CONSTRAINTS": "CONSTRAINT", "ACTION_CONSTRAINTS": "ACTION_CONSTRAINT"}
    sections, current = {}, None
    for token in re.findall(r'"(?:\\.|[^"\\])*"|[^\s"]+', strip_comments(text)):
        if token in CFG_KEYWORDS:
            current = canonical.get(token, token)
            sections.setdefault(current, [])
        elif current is not None:
            sections[current].append(token)
    return sections


class Expect(namedtuple("Expect", "verdict floor")):
    """A config's recorded TLC result and the fewest distinct states it must reach."""


def header_spec(cfg):
    """The base module a config names on its `\\* spec: <Spec>` line, or None."""
    lines = cfg.read_text().splitlines()
    match = SPEC_LINE.fullmatch(lines[0]) if lines else None
    return match.group(1) if match else None


def checked_module(cfg):
    """The module TLC model-checks for `cfg`: the module named after the config
    where one exists beside it, else the spec its `\\* spec:` line names."""
    if cfg.with_suffix(".tla").exists():
        return cfg.stem
    spec = header_spec(cfg)
    if spec is None:
        raise HeaderError(f"{cfg.name}: no module {cfg.stem}.tla and no `\\* spec: <Spec>` line")
    return spec


def expectation(cfg):
    lines = cfg.read_text().splitlines()
    first = 1 if lines and SPEC_LINE.fullmatch(lines[0]) else 0
    match = EXPECT.fullmatch(lines[first]) if len(lines) > first else None
    if not match:
        raise HeaderError(f"{cfg.name}: line {first + 1} must be "
                          "`\\* expect: holds|deadlock|violates <Name>[ initially]`")
    floor = DEFAULT_FLOOR
    if len(lines) > first + 1 and lines[first + 1].startswith("\\* states:"):
        states = STATES.fullmatch(lines[first + 1])
        if not states:
            raise HeaderError(f"{cfg.name}: the line after expect must be `\\* states: <N>` when it names states")
        floor = int(states.group(1))
    sections = cfg_sections(cfg.read_text())
    if match.group(2):
        checked = sections.get("INVARIANT", []) + sections.get("PROPERTY", [])
        if match.group(2) not in checked:
            raise HeaderError(f"{cfg.name}: expects {match.group(2)} violated but does not check it")
    if match.group(1) == "deadlock" and sections.get("CHECK_DEADLOCK") == ["FALSE"]:
        raise HeaderError(f"{cfg.name}: expects a deadlock but sets CHECK_DEADLOCK FALSE")
    return Expect(match.group(1), floor)


class Header(namedtuple("Header", "lean crates models paths traces")):
    """A spec's header lines; each field is a list of names."""


def spec_header(spec):
    lines = spec.read_text().splitlines()
    if len(lines) < 3 or not MODULE.fullmatch(lines[0]):
        raise HeaderError(f"{spec.name}: must start with its MODULE line, then the lean and crates lines")
    lean, crates = LEAN.fullmatch(lines[1]), CRATES.fullmatch(lines[2])
    if not lean:
        raise HeaderError(f"{spec.name}: line 2 must be `\\* lean: none` or `\\* lean: <Owner>, ...`")
    if not crates:
        raise HeaderError(f"{spec.name}: line 3 must be `\\* crates: none` or `\\* crates: <crate>, ...`")

    def names(match):
        return [] if match.group(1) == "none" else match.group(1).split(", ")
    optional = {key: [] for key in OPTIONAL}
    keys = list(OPTIONAL)
    for line in lines[3:]:
        key = next((key for key in OPTIONAL if line.startswith(f"\\* {key}:")), None)
        if key is None:
            break
        match = OPTIONAL[key].fullmatch(line)
        if not match or keys.index(key) < max((keys.index(seen) for seen in optional if optional[seen]),
                                              default=-1) or optional[key]:
            raise HeaderError(f"{spec.name}: `{line}` must be one `\\* {key}: <name>, ...` line, "
                              f"in the order {', '.join(keys)}")
        optional[key] = names(match)
    return Header(names(lean), names(crates), optional["models"], optional["paths"], optional["traces"])


def extends(module_file):
    """The modules `module_file` extends or instantiates."""
    text = strip_comments(module_file.read_text())
    names = []
    for match in re.finditer(rf"\bEXTENDS\s+({IDENT}(?:\s*,\s*{IDENT})*)", text):
        names += re.findall(IDENT, match.group(1))
    return names + re.findall(rf"\bINSTANCE\s+({IDENT})", text)


def specs(tla=TLA):
    """Spec name -> path: every module that is not a model config's wrapper."""
    return {path.stem: path for path in sorted(tla.glob("*.tla")) if not path.stem.startswith("MC")}


def configs(tla=TLA):
    return sorted(tla.glob("*.cfg"))


def spec_of(cfg, known):
    """The spec a config checks: the one spec the module named after it extends,
    or the spec its `\\* spec:` line names when no module is named after it."""
    if cfg.stem in known:
        return cfg.stem
    module = cfg.with_suffix(".tla")
    if not module.exists():
        spec = checked_module(cfg)
        if spec not in known:
            raise HeaderError(f"{cfg.name}: spec {spec} is not a spec here")
        return spec
    named = [name for name in extends(module) if name in known]
    if len(named) != 1:
        raise HeaderError(f"{module.name}: must extend exactly one spec, extends {named}")
    return named[0]


def generated_imports(spec):
    """The generated modules `spec` extends, by name, whether or not they exist."""
    return [name for name in extends(spec) if name.startswith(MODULE_PREFIX)]


def generated_module(owner):
    """The generated module that holds a `lean:` owner's table."""
    return MODULE_PREFIX + "_".join(owner.removeprefix("Conformance.").split(".")[:-1])


def graph(tla=TLA):
    """Spec name -> {path, lean, crates, models, paths, traces, configs, generated}."""
    known = specs(tla)
    nodes = {}
    for name, path in known.items():
        header = spec_header(path)
        nodes[name] = {"path": path, "lean": header.lean, "crates": header.crates, "models": header.models,
                       "paths": header.paths, "traces": header.traces, "configs": [],
                       "generated": generated_imports(path)}
    for cfg in configs(tla):
        nodes[spec_of(cfg, known)]["configs"].append(cfg)
    return nodes


def wire_name(lean):
    """Lean `Conformance.wireName`: camelCase to snake_case; a run of capitals is one word."""
    out = []
    for index, char in enumerate(lean):
        previous = lean[index - 1] if index else ""
        following = lean[index + 1] if index + 1 < len(lean) else ""
        starts = char.isascii() and char.isupper() and bool(previous) and (
            previous.islower() or previous.isdigit() or (previous.isupper() and following.islower()))
        out.append(("_" if starts else "") + char.lower())
    return "".join(out)


def wire_key(owner):
    """The conformance snapshot key of a Lean owner; a family's key drops `Conformance.`."""
    owner = owner.removeprefix("Conformance.")
    return "_".join(wire_name(part) for part in owner.split("."))


def definitions(module_file):
    """Operator names a module defines at its top level, up to its closing `====`."""
    text = re.split(r"^={4,}\s*$", strip_comments(module_file.read_text()), maxsplit=1, flags=re.M)[0]
    return set(re.findall(rf"^({IDENT})\s*(?:\([^)]*\)|\[[^\]]*\])?\s*==", text, re.M))


def lean_sources(proofs=(PROOFS_LEAN,)):
    """Path -> text of every Lean source under the proofs."""
    return {path: path.read_text() for directory in proofs for path in sorted(directory.rglob("*.lean"))}


def search_path(tla=TLA, library_dirs=()):
    """(label, directory) for each directory TLC resolves a module in, in its
    search order: beside the spec, then the library path."""
    return [("local", tla), ("local/generated", tla / "generated"),
            *((f"lib/{index}", directory) for index, directory in enumerate(library_dirs))]


def shadowed_modules(tla=TLA, library_dirs=()):
    """A problem per module TLC would never read because an earlier directory
    of its search path holds its name."""
    problems, first = [], {}
    for _, directory in search_path(tla, library_dirs):
        for path in sorted(directory.glob("*.tla")):
            holder = first.setdefault(path.name, path)
            if holder != path:
                problems.append(f"{path.name}: {holder} shadows {path}")
    return problems


def structure_problems(functions, members, tla=TLA, sources=None, library_dirs=(), root=ROOT):
    """Header and import problems; `functions` are the snapshot's family keys,
    `members` the workspace packages, `sources` the Lean sources by path,
    `library_dirs` the module directories TLC searches after generated/ and
    `root` the repository a `paths:` entry is relative to."""
    problems = shadowed_modules(tla, library_dirs)
    try:
        nodes = graph(tla)
    except HeaderError as error:
        return problems + [str(error)]
    sources = lean_sources() if sources is None else sources
    tables = [directory for _, directory in search_path(tla, library_dirs)]
    for name, node in sorted(nodes.items()):
        for owner in node["lean"]:
            if wire_key(owner) not in functions:
                problems.append(f"{name}.tla: Lean owner {owner} is not in the conformance snapshot "
                                f"(no family {wire_key(owner)})")
            if generated_module(owner) not in node["generated"]:
                problems.append(f"{name}.tla: names {owner} but does not extend {generated_module(owner)}")
        for owner in node.get("models", []):
            if not any(lean_declares(text, owner) for text in sources.values()):
                problems.append(f"{name}.tla: models {owner}, which no Lean source declares")
        for crate in node["crates"]:
            if crate not in members:
                problems.append(f"{name}.tla: {crate} is not a workspace package")
        for path in node.get("paths", []):
            if not (root / path).exists():
                problems.append(f"{name}.tla: models {path}, which does not exist")
            elif crate_of(f"{path}/-" if (root / path).is_dir() else path, root):
                problems.append(f"{name}.tla: {path} is in a crate; name the crate instead")
        named = {generated_module(owner) for owner in node["lean"]}
        resolved_generated = {}
        for module in node["generated"]:
            path = next((directory / f"{module}.tla" for directory in tables
                         if (directory / f"{module}.tla").exists()), None)
            if path is None:
                problems.append(f"{name}.tla: extends {module}, which is not generated")
                continue
            resolved_generated[module] = definitions(path)
            if module not in named:
                problems.append(f"{name}.tla: extends {module} but names none of its owners on its lean line")
            clash = definitions(node["path"]) & resolved_generated[module]
            if clash:
                problems.append(f"{name}.tla: redefines {sorted(clash)} from generated {module}")
        for owner in node["lean"]:
            module = generated_module(owner)
            operator = owner.rsplit(".", 1)[-1]
            if module in resolved_generated and operator not in resolved_generated[module]:
                problems.append(f"{name}.tla: names {owner} but {module} does not define {operator}")
        if not node["configs"]:
            problems.append(f"{name}.tla: no model config checks it")
        for cfg in node["configs"]:
            try:
                expectation(cfg)
            except HeaderError as error:
                problems.append(str(error))
    return problems


# ---- selection ----

def crate_of(path, root=ROOT):
    """The Cargo package that owns a repository path, if any."""
    directory = (root / path).parent
    while directory == root or root in directory.parents:
        manifest = directory / "Cargo.toml"
        if manifest.exists():
            match = re.search(r'^\[package\][^\[]*?^name\s*=\s*"([^"]+)"', manifest.read_text(), re.M | re.S)
            if match:
                return match.group(1)
        if directory == root:
            break
        directory = directory.parent
    return None


def lean_declares(text, owner):
    """Whether Lean source `text` declares or exports `owner`: an attribute naming
    it in full, or its namespace (or `Conformance.` and that namespace, where the
    conformance exports live) and then its name."""
    parts = owner.split(".")
    exported = rf"^\s*attribute\s+\[conformance_function\][^\n]*(?<![\w.]){{}}(?![\w.'?!])"
    if re.search(exported.format(re.escape(owner)), text, re.M):
        return True
    if not re.search(rf"^\s*namespace\s+(?:Conformance\.)?{re.escape(parts[0])}(\.|\s|$)", text, re.M):
        return False
    tails = {".".join(parts[index:]) for index in range(1, len(parts))}
    for tail in tails:
        name = re.escape(tail)
        if re.search(rf"^\s*(?:@\[[^\]]*\]\s*)?(?:private\s+|protected\s+|noncomputable\s+)*"
                     rf"(?:def|abbrev|theorem|lemma|inductive|structure)\s+{name}(?![\w.'?!])", text, re.M):
            return True
        if re.search(exported.format(name), text, re.M):
            return True
    return False


def within(path, modeled):
    """Whether repository `path` is the modeled file or directory or under it."""
    modeled = modeled.rstrip("/")
    return path == modeled or path.startswith(modeled + "/")


def select(files, nodes=None, crate_for=crate_of, tla=TLA, root=ROOT, proofs=(PROOFS_LEAN,), library_dirs=()):
    """The specs a change to `files` selects, as a sorted list of names. Lean
    sources outside `root` are another repository's: its pin selects, not its
    paths. A module in a library directory selects the specs a configuration
    of which names it, and a Java class in a searched directory every spec."""
    nodes = graph(tla) if nodes is None else nodes
    searched = [directory for _, directory in search_path(tla, library_dirs)]
    named = {}

    def readers(module):
        chosen = set()
        for name, node in nodes.items():
            for cfg in node["configs"]:
                if cfg not in named:
                    named[cfg] = named_modules(cfg, searched[0], library_dirs)
                if module in named[cfg]:
                    chosen.add(name)
        return chosen
    tla = tla.relative_to(root).as_posix() + "/"
    lean = tuple(directory.relative_to(root).as_posix() + "/" for directory in proofs
                 if directory.is_relative_to(root))
    by_file = {}
    for name, node in nodes.items():
        by_file[node["path"].name] = {name}
        for cfg in node["configs"]:
            by_file.setdefault(cfg.name, set()).add(name)
            by_file.setdefault(cfg.with_suffix(".tla").name, set()).add(name)
    chosen = set()
    for path in files:
        if path.startswith(tla + "scripts/") or path == tla + "trace-coverage.json":
            return sorted(nodes)
        chosen |= {name for name, node in nodes.items()
                   if any(within(path, modeled) for modeled in node.get("paths", []))}
        changed = root / path
        if changed.suffix == ".class" and changed.parent in searched:
            return sorted(nodes)
        if changed.suffix == ".tla" and changed.parent in library_dirs:
            chosen |= readers(changed.stem)
        elif path.startswith(tla + "generated/traces/") and path.endswith(".json"):
            config = re.sub(r"\.sample-[1-9][0-9]*$", "", Path(path).stem)
            chosen |= by_file.get(config + ".cfg", set(nodes))
        elif path.startswith(tla + "generated/"):
            module = Path(path).stem
            chosen |= {name for name, node in nodes.items() if module in node["generated"]}
        elif path.startswith(tla) and "/" not in path[len(tla):]:
            chosen |= by_file.get(path[len(tla):], set())
        elif path.startswith(lean) and path.endswith(".lean"):
            source = root / path
            text = source.read_text() if source.exists() else ""
            chosen |= {name for name, node in nodes.items()
                       if any(lean_declares(text, owner) for owner in node["lean"] + node.get("models", []))}
        else:
            owner = crate_for(path)
            if owner:
                chosen |= {name for name, node in nodes.items() if owner in node["crates"]}
    return sorted(chosen)


# ---- tools ----

def cache_dir():
    return Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache") / "gents-tla"


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def fetch(url, digest, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    staged = destination.with_name(destination.name + f".{os.getpid()}.partial")
    print(f"tla: downloading {url}", file=sys.stderr, flush=True)
    with urllib.request.urlopen(url, timeout=300) as response, open(staged, "wb") as handle:
        shutil.copyfileobj(response, handle)
    actual = sha256(staged)
    if actual != digest:
        staged.unlink()
        raise SystemExit(f"tla: {url} has SHA-256 {actual}, expected {digest}")
    staged.replace(destination)


JDK_STAMP = ".gents-archive-sha256"


def install():
    """The pinned java binary and tla2tools.jar, installed under the user cache.

    The jar is hashed on every call. An extracted JDK carries a stamp with the
    SHA-256 of the archive it came from, written only after a verified
    extraction; a JDK whose stamp is missing or names another archive (an
    interrupted install, an older pin) is removed and installed again."""
    cache = cache_dir()
    jar = cache / f"tla2tools-{TLA_TOOLS['version']}.jar"
    if not jar.exists() or sha256(jar) != TLA_TOOLS["sha256"]:
        fetch(TLA_TOOLS["url"], TLA_TOOLS["sha256"], jar)
    key = (platform.system(), platform.machine())
    if key not in JDKS:
        raise SystemExit(f"tla: no pinned JDK for {key}")
    archive, digest = JDKS[key]
    home = cache / JDK_RELEASE
    java = home / ("Contents/Home/bin/java" if key[0] == "Darwin" else "bin/java")
    stamp = home / JDK_STAMP
    stamped = stamp.exists() and stamp.read_text().strip() == digest
    if not (stamped and java.exists()):
        tarball = cache / archive
        if not tarball.exists() or sha256(tarball) != digest:
            fetch(JDK_BASE + archive, digest, tarball)
        staging = Path(tempfile.mkdtemp(dir=cache, prefix="jdk-"))
        with tarfile.open(tarball) as bundle:
            if hasattr(tarfile, "data_filter"):
                bundle.extractall(staging, filter="tar")
            else:
                bundle.extractall(staging)
        unpacked = staging / JDK_RELEASE
        (unpacked / JDK_STAMP).write_text(digest + "\n")
        if home.exists():
            # Out of the way first, so a concurrent reader never sees half a JDK under `home`.
            stale = Path(tempfile.mkdtemp(dir=cache, prefix="jdk-stale-"))
            home.rename(stale / JDK_RELEASE)
            shutil.rmtree(stale)
        unpacked.rename(home)
        shutil.rmtree(staging)
        tarball.unlink()
    return java, jar


# ---- running TLC ----

MESSAGE = re.compile(r"@!@!@STARTMSG (\d+):(\d+) @!@!@\n(.*?)@!@!@ENDMSG \1 @!@!@", re.S)
INITIAL = re.compile(rf"(?:Invariant|Property) ({IDENT}) is violated by the initial state")
INVARIANT = re.compile(rf"Invariant ({IDENT}) is violated")
ACTION = re.compile(rf"Action property ({IDENT}) is violated")
TEMPORAL = re.compile(rf"Temporal property ({IDENT}) was violated")
SUCCESS = 2193
DEADLOCK = 2114
TEMPORAL_UNNAMED = 2116
STATS = 2199
ERROR_CLASS = 1
DISTINCT = re.compile(r"([\d,]+) distinct states? found")


class Outcome(namedtuple("Outcome", "verdict distinct")):
    """TLC's result and the distinct states it found (None when it printed no count)."""


def parse(output, status):
    """TLC's `-tool` output -> its verdict (holds | deadlock | violates <Name>[ initially] |
    violates ? | error: <text>) and the distinct states it reports."""
    messages = [(int(code), int(kind), body.strip()) for code, kind, body in MESSAGE.findall(output)]
    counts = [DISTINCT.search(body) for code, _, body in messages if code == STATS]
    distinct = int(counts[-1].group(1).replace(",", "")) if counts and counts[-1] else None
    for code, _, body in messages:
        match = INITIAL.search(body)
        if match:
            return Outcome(f"violates {match.group(1)} initially", distinct)
        for pattern in (INVARIANT, ACTION, TEMPORAL):
            match = pattern.search(body)
            if match:
                return Outcome(f"violates {match.group(1)}", distinct)
        if code == TEMPORAL_UNNAMED:
            return Outcome("violates ?", distinct)
        if code == DEADLOCK:
            return Outcome("deadlock", distinct)
    if status == 0 and any(code == SUCCESS for code, _, _ in messages):
        return Outcome("holds", distinct)
    errors = [body for _, kind, body in messages if kind == ERROR_CLASS and body]
    plain = [line for line in MESSAGE.sub("", output).splitlines() if line.strip()]
    detail = errors[-1] if errors else "\n".join(plain[-3:]) or f"TLC exited {status} with no output"
    return Outcome("error: " + " ".join(detail.split())[:240], distinct)


def judge(expected, outcome):
    """ok, MISMATCH, or FEW STATES when TLC gave the recorded result from fewer
    distinct states than the floor. A violation in the initial state has no
    count and matches only a header that records it."""
    if outcome.verdict != expected.verdict:
        return "MISMATCH"
    if expected.verdict.endswith(" initially"):
        return "ok"
    if outcome.distinct is None or outcome.distinct < expected.floor:
        return "FEW STATES"
    return "ok"


def without_checks(text, keep_property):
    """`text` with its INVARIANT and PROPERTY sections replaced by one PROPERTY."""
    keywords = "|".join(CFG_KEYWORDS)
    body = strip_comments(text)
    body = re.sub(rf"(?ms)^\s*(?:INVARIANTS?|PROPERTY|PROPERTIES)\b.*?(?=^\s*(?:{keywords})\b|\Z)", "", body)
    return body.rstrip() + f"\nPROPERTY {keep_property}\n"


def tlc_command(java, jar, heap, scratch, config, module, *, final_liveness=False, library=(GENERATED,)):
    """One TLC run: breadth-first, one worker, fixed fingerprint, machine-readable output."""
    liveness = ["-lncheck", "final"] if final_liveness else []
    return [str(java), f"-Xmx{heap}", *JVM_OPTIONS, f"-Djava.io.tmpdir={scratch}",
            f"-DTLA-Library={os.pathsep.join(map(str, library))}", "-cp", str(jar), "tlc2.TLC", "-tool",
            "-workers", "1", "-fp", "1", "-metadir", str(Path(scratch) / "states"), "-config", str(config),
            *liveness, module]


class Tlc:
    def __init__(self, java, jar, timeout, heap, *, final_liveness=False, tla=TLA, library_dirs=()):
        self.java, self.jar, self.timeout, self.heap = java, jar, timeout, heap
        self.final_liveness = final_liveness
        self.tla, self.library = tla, (tla / "generated", *library_dirs)

    def execute(self, cfg, text=None):
        """Model-check one config and retain its numbered state messages."""
        with tempfile.TemporaryDirectory(prefix="tlc-") as scratch:
            scratch = Path(scratch)
            config = cfg
            if text is not None:
                config = scratch / cfg.name
                config.write_text(text)
            command = tlc_command(self.java, self.jar, self.heap, scratch, config, checked_module(cfg),
                                  final_liveness=self.final_liveness, library=self.library)
            started = time.time()
            try:
                done = subprocess.run(command, cwd=self.tla, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                      text=True, timeout=self.timeout)
            except subprocess.TimeoutExpired:
                return Outcome(f"timeout after {self.timeout}s", None), time.time() - started, ""
            return parse(done.stdout, done.returncode), time.time() - started, done.stdout

    def run(self, cfg, text=None):
        outcome, seconds, _ = self.execute(cfg, text)
        return outcome, seconds

    def check(self, cfg):
        """The config's Outcome and seconds; a violated temporal property is named,
        and the state count is the full run's."""
        outcome, seconds = self.run(cfg)
        if outcome.verdict == "violates ?":
            # TLC 1.7.4 does not name a violated temporal property: check each
            # alone, in config order, and report the first that fails.
            text = cfg.read_text()
            properties = cfg_sections(text).get("PROPERTY", [])
            if len(properties) == 1:
                return Outcome(f"violates {properties[0]}", outcome.distinct), seconds
            verdict = "error: a temporal property was violated but none fails alone"
            for name in properties:
                alone, extra = self.run(cfg, without_checks(text, name))
                seconds += extra
                if alone.verdict.startswith("violates"):
                    verdict = f"violates {name}"
                    break
            outcome = Outcome(verdict, outcome.distinct)
        return outcome, seconds


# ---- recorded outcomes ----

RESULT_FORMAT = "1"


def named_modules(cfg, tla=TLA, library_dirs=()):
    """Name -> (label, file) of the module TLC checks for `cfg` — the module
    named after it, or the spec its header names — and, transitively, of every
    module it extends or instantiates, resolved beside it, under
    generated/ or in a library directory, TLC's search order. A label names
    the directory by its place in that order, not its path. A name that
    resolves nowhere maps to None."""
    found, pending = {}, [checked_module(cfg)]
    while pending:
        name = pending.pop()
        if name in found:
            continue
        found[name] = next(((label, directory / f"{name}.tla") for label, directory in search_path(tla, library_dirs)
                            if (directory / f"{name}.tla").exists()), None)
        if found[name] is not None:
            pending += extends(found[name][1])
    return found


def resolved_modules(cfg, tla=TLA, library_dirs=()):
    """Label -> file of each module TLC reads to check `cfg`. A name that
    resolves nowhere is a standard module inside tla2tools.jar, which the key
    covers by the jar's digest."""
    return dict(sorted((f"{place[0]}/{name}.tla", place[1])
                       for name, place in named_modules(cfg, tla, library_dirs).items() if place is not None))


def operator_overrides(tla=TLA, library_dirs=()):
    """Label -> file of each Java class in a directory TLC resolves modules in.

    External premise: TLC replaces a module's operators with the methods of a
    `<Module>.class` it finds through the same search path as the module."""
    return {f"{label}/{path.name}": path for label, directory in search_path(tla, library_dirs)
            for path in sorted(directory.glob("*.class"))}


def module_files(cfg, tla=TLA, library_dirs=()):
    """The module files TLC reads to check `cfg`."""
    return list(resolved_modules(cfg, tla, library_dirs).values())


def result_key(cfg, tla=TLA, library_dirs=()):
    """SHA-256 of everything TLC's outcome for `cfg` depends on: the pinned
    tools and JVM options, this script (which runs and parses TLC), the number
    of library directories, the config, every module file it reads and every
    Java operator override TLC can load, each under its search-order label."""
    digest = hashlib.sha256()

    def feed(label, data):
        for part in (label.encode(), data):
            digest.update(len(part).to_bytes(8, "big"))
            digest.update(part)
    feed("format", RESULT_FORMAT.encode())
    feed("tools", f"{TLA_TOOLS['sha256']} {JDK_RELEASE} {' '.join(JVM_OPTIONS)}".encode())
    feed("checker", Path(__file__).read_bytes())
    feed("libraries", str(len(library_dirs)).encode())
    for label, path in [(f"local/{cfg.name}", cfg), *resolved_modules(cfg, tla, library_dirs).items(),
                        *operator_overrides(tla, library_dirs).items()]:
        feed(label, path.read_bytes())
    return digest.hexdigest()


def results_dir():
    return cache_dir() / "results"


def recall(key, directory=None):
    """The outcome recorded under `key`, or None when there is none readable."""
    path = (directory or results_dir()) / f"{key}.json"
    try:
        data = json.loads(path.read_text())
        return Outcome(data["verdict"], data["distinct"])
    except (OSError, ValueError, KeyError, TypeError):
        return None


def write_record(key, data, directory=None):
    """Write `data` as the record of `key`.

    Concurrent jobs on one host share the directory. A record is written to a
    private file and renamed over its key, so a reader sees a whole record or
    none, and writers of one key write the same record."""
    directory = directory or results_dir()
    directory.mkdir(parents=True, exist_ok=True)
    handle, staged = tempfile.mkstemp(dir=directory, prefix=f".{key}.", suffix=".partial")
    try:
        with os.fdopen(handle, "w") as stream:
            json.dump(data, stream)
        os.replace(staged, directory / f"{key}.json")
    except BaseException:
        Path(staged).unlink(missing_ok=True)
        raise


def record(key, outcome, directory=None):
    """Record a TLC verdict under `key`; errors and timeouts are not verdicts."""
    if outcome.verdict.startswith(("error:", "timeout")):
        return
    write_record(key, {"verdict": outcome.verdict, "distinct": outcome.distinct}, directory)


TRACE_FORMAT = "1"


def trace_key(spec, cfg, sample=None, tla=TLA):
    """SHA-256 of everything the traces of `cfg` depend on: what TLC's outcome
    for it does (`result_key`), whether they are its counterexample or the
    simulation `sample` (seed, depth, count, offset), the spec whose
    `trace actors` lines name their actors, and the scripts that render them."""
    digest = hashlib.sha256()
    scripts = [Path(__file__).with_name(name) for name in ("tlc_trace.py", "tlc_simulation.py")]
    for part in (TRACE_FORMAT.encode(), result_key(cfg, tla).encode(), repr(sample).encode(),
                 (tla / f"{spec}.tla").read_bytes(), *(script.read_bytes() for script in scripts)):
        digest.update(len(part).to_bytes(8, "big"))
        digest.update(part)
    return digest.hexdigest()


TRACE_DIGEST = re.compile(r"[0-9a-f]{64}")


def recall_traces(key, names, directory=None):
    """File name -> SHA-256 of each trace recorded under `key`, or None unless
    the record holds one whole digest for each of `names` and nothing else."""
    path = (directory or results_dir()) / f"{key}.json"
    try:
        traces = json.loads(path.read_text())["traces"]
    except (OSError, ValueError, KeyError, TypeError):
        return None
    if (isinstance(traces, dict) and traces and traces.keys() == set(names)
            and all(isinstance(digest, str) and TRACE_DIGEST.fullmatch(digest) for digest in traces.values())):
        return traces
    return None


def report(rows):
    lines = ["| config | spec | expected | actual | distinct states | seconds | source | verdict |",
             "|---|---|---|---|---|---|---|---|"]
    lines += [f"| {cfg} | {spec} | {expected} | {actual} | {states} | {seconds:.0f} | {source} | {verdict} |"
              for cfg, spec, expected, actual, states, seconds, source, verdict in rows]
    table = "\n".join(lines)
    print(table, flush=True)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a") as handle:
            handle.write("### TLA+ model checking\n\n" + table + "\n")


class Layout(namedtuple("Layout", "tla root library_dirs schemas proofs workspace")):
    """The specs checked and what they are checked against."""


def repository_of(tla):
    """The checkout that holds `tla`, or its parent when it is in none."""
    return next((directory for directory in tla.parents if (directory / ".git").exists()), tla.parent)


def layout(arguments):
    """The command line's layout; with no flag, this repository's. A path a
    flag names must exist."""
    def existing(flag, paths, kind="directory"):
        resolved = tuple(Path(path).resolve() for path in paths)
        for path in resolved:
            if not (path.is_file() if kind == "file" else path.is_dir()):
                raise SystemExit(f"tla: {flag} {path} is not a {kind}")
        return resolved
    tla = existing("--tla-dir", [arguments.tla_dir])[0] if arguments.tla_dir else TLA
    root = ROOT if tla == TLA else repository_of(tla)
    if arguments.repo_root:
        root = existing("--repo-root", [arguments.repo_root])[0]
    return Layout(tla, root, existing("--library-dir", arguments.library_dir),
                  existing("--schema", arguments.schema, "file") or (SCHEMA,),
                  existing("--proofs-dir", arguments.proofs_dir) or (PROOFS_LEAN,),
                  not arguments.no_workspace_crates)


def select_in(checked, files, nodes=None):
    return select(files, nodes, lambda path: crate_of(path, checked.root), checked.tla, checked.root,
                  checked.proofs, checked.library_dirs)


def run(arguments):
    checked = layout(arguments)
    tla, library_dirs = checked.tla, checked.library_dirs
    shadowed = shadowed_modules(tla, library_dirs)
    for problem in shadowed:
        print(f"tla: {problem}", file=sys.stderr)
    if shadowed:
        return 1
    nodes = graph(tla)
    chosen = set()
    if arguments.all:
        chosen = set(nodes)
    chosen |= set(arguments.spec or [])
    chosen |= {name for name, node in nodes.items() if set(arguments.crate or []) & set(node["crates"])}
    chosen |= {name for name, node in nodes.items()
               if set(arguments.lean or []) & set(node["lean"] + node["models"])}
    if arguments.files:
        files = [line.strip() for line in Path(arguments.files).read_text().splitlines() if line.strip()]
        chosen |= set(select_in(checked, files, nodes))
    unknown = sorted(chosen - set(nodes))
    if unknown:
        raise SystemExit(f"tla: unknown specs {unknown}")
    targets = [cfg for name in sorted(chosen) for cfg in nodes[name]["configs"]]
    by_name = {cfg.stem: (name, cfg) for name, node in nodes.items() for cfg in node["configs"]}
    for stem in arguments.config or []:
        if stem not in by_name:
            raise SystemExit(f"tla: unknown config {stem}")
        if by_name[stem][1] not in targets:
            targets.append(by_name[stem][1])
    if not targets:
        if arguments.all:
            raise SystemExit(f"tla: --all found no configuration in {tla}")
        print("tla: no configuration selected")
        return 0
    keys = {cfg: result_key(cfg, tla, library_dirs) for cfg in targets}
    recalled = {} if arguments.fresh else {cfg: recall(key) for cfg, key in keys.items()}
    tlc = None
    if any(recalled.get(cfg) is None for cfg in targets):
        java, jar = install()
        tlc = Tlc(java, jar, arguments.timeout, arguments.heap, tla=tla, library_dirs=library_dirs)
    spec_for = {cfg: name for name, node in nodes.items() for cfg in node["configs"]}

    def one(cfg):
        try:
            expected = expectation(cfg)
        except HeaderError as error:
            return cfg.stem, spec_for[cfg], "missing", str(error), "", 0.0, "-", "NO HEADER"
        outcome, seconds, source = recalled.get(cfg), 0.0, "recorded"
        if outcome is None:
            outcome, seconds = tlc.check(cfg)
            source = "TLC"
            record(keys[cfg], outcome)
        floor = f" (>= {expected.floor} states)" if expected.floor != DEFAULT_FLOOR else ""
        states = "" if outcome.distinct is None else outcome.distinct
        return (cfg.stem, spec_for[cfg], expected.verdict + floor, outcome.verdict, states, seconds, source,
                judge(expected, outcome))

    started = time.time()
    with ThreadPoolExecutor(max_workers=arguments.jobs) as pool:
        futures = [pool.submit(one, cfg) for cfg in targets]
        for future in as_completed(futures):
            row = future.result()
            print(f"tla: {row[0]}: {row[3]}, {row[4]} distinct states ({row[5]:.0f}s {row[6]}, {row[7]})",
                  flush=True)
        rows = [future.result() for future in futures]
    report(rows)
    failed = [row for row in rows if row[7] != "ok"]
    checked = sum(1 for row in rows if row[6] == "TLC")
    print(f"tla: {len(rows) - len(failed)} of {len(rows)} configurations match their headers "
          f"({checked} checked by TLC, {len(rows) - checked} recorded) in {time.time() - started:.0f}s",
          flush=True)
    return 1 if failed else 0


def trace_bytes(tlc, spec, cfg):
    import tlc_trace

    outcome, _, output = tlc.execute(cfg)
    expected = expectation(cfg)
    if outcome.verdict == "violates ?":
        named = expected.verdict.removeprefix("violates ")
        text = cfg.read_text()
        properties = cfg_sections(text).get("PROPERTY", [])
        if named in properties:
            if len(properties) > 1:
                outcome, _, output = tlc.execute(cfg, without_checks(text, named))
            if outcome.verdict == "violates ?":
                outcome = Outcome(f"violates {named}", outcome.distinct)

    if judge(expected, outcome) != "ok":
        raise ValueError(f"{cfg.name}: expected {expected}, got {outcome}")
    bindings = tlc_trace.constants(" ".join(cfg_sections(cfg.read_text()).get("CONSTANTS", [])))
    selectors = tlc_trace.actor_fields((TLA / (spec + ".tla")).read_text())
    messages = [(code, body) for code, kind, body in MESSAGE.findall(output) if kind == "4"]
    trace = dict(spec=spec, config=cfg.stem, expect=expected.verdict, constants=bindings,
                 steps=tlc_trace.steps(messages, selectors))
    return (json.dumps(trace, indent=2, sort_keys=True) + "\n").encode()


def traces(check, fresh=False):
    """Capture witnesses after exploration, independent of periodic liveness scheduling.

    Regenerating runs TLC twice per configuration and requires the same bytes
    both times, so a configuration's traces are a function of the bytes
    `trace_key` digests. `check` therefore compares every checked-in file with
    the digest recorded for it, and runs TLC only for a configuration with no
    whole record of exactly its files, with a record its files do not match,
    or when `fresh`: a record is believed only while it agrees with the files,
    so a wrong one cannot outlive the run that meets it. An edited, missing or
    extra file is stale against what TLC yields."""
    import tlc_simulation

    nodes = graph()
    tlc = Tlc(*install(), int(os.getenv("TLA_TIMEOUT", "1800")), os.getenv("TLA_HEAP", "4g"),
              final_liveness=True)
    directory = GENERATED / "traces"
    participating = {spec for spec, node in nodes.items() if "violates" in node["traces"]}
    boundaries = {entry["config"] for entry in json.loads((TLA / "trace-coverage.json").read_text())}
    configs = [(spec, cfg) for spec, node in nodes.items() for cfg in node["configs"]
               if (spec in participating or cfg.stem in boundaries)
               and expectation(cfg).verdict.startswith("violates ")]
    missing = boundaries - {cfg.stem for _, cfg in configs}
    if missing:
        raise ValueError(f"coverage ledger names missing counterexamples: {sorted(missing)}")
    jobs = [(spec, cfg, None) for spec, cfg in configs]
    jobs += [(spec, cfg, sample) for spec, node in nodes.items() for cfg in node["configs"]
             for sample in tlc_simulation.plans(cfg)]

    def names(cfg, sample):
        return [cfg.stem + ".json"] if sample is None else tlc_simulation.sample_names(cfg, *sample[2:])

    def generate(spec, cfg, sample):
        if sample is None:
            generated = {cfg.stem + ".json": trace_bytes(tlc, spec, cfg)}
        else:
            generated = tlc_simulation.generate(tlc, spec, cfg, *sample)
        if generated.keys() != set(names(cfg, sample)):
            raise ValueError(f"{cfg.name}: TLC produced {sorted(generated)}, not {names(cfg, sample)}")
        return generated

    def current(recorded):
        return all((directory / name).is_file() and sha256(directory / name) == digest
                   for name, digest in recorded.items())

    def digests(job):
        key = trace_key(*job)
        recorded = None if fresh else recall_traces(key, names(*job[1:]))
        if recorded is not None and current(recorded):
            return recorded, False
        recorded = {name: hashlib.sha256(data).hexdigest() for name, data in generate(*job).items()}
        write_record(key, {"traces": recorded})
        return recorded, True

    def regenerate(job):
        data = generate(*job)
        if generate(*job) != data:
            raise ValueError(f"{job[1].name}: two TLC runs produced different traces")
        return data

    with ThreadPoolExecutor(max_workers=int(os.getenv("TLA_JOBS", "4"))) as pool:
        produced = list(pool.map(digests if check else regenerate, jobs))
    if check:
        expected = {directory / name: digest for recorded, _ in produced for name, digest in recorded.items()}
        stale = (set(directory.glob("*.json")) - expected.keys()) | {
            path for path, digest in expected.items() if not path.exists() or sha256(path) != digest}
        if stale:
            raise SystemExit(f"stale TLC traces: {sorted(p.name for p in stale)}; run make tla-traces")
        ran = sum(1 for _, by_tlc in produced if by_tlc)
        print(f"tla: {len(expected)} traces checked ({ran} of {len(jobs)} configurations run by TLC, "
              f"{len(jobs) - ran} recorded)")
        return
    outputs = {directory / name: data for generated in produced for name, data in generated.items()}
    directory.mkdir(exist_ok=True)
    for path, data in outputs.items():
        path.write_bytes(data)
    for path in set(directory.glob("*.json")) - outputs.keys():
        path.unlink()
    print(f"tla: {len(outputs)} traces regenerated twice and compared")


def snapshot_functions(schemas=(SCHEMA,)):
    """The conformance snapshots' family keys, from the checked-in schemas."""
    return {key for schema in schemas for key in json.loads(schema.read_text())["functions"]}


def workspace_members(root=ROOT):
    """The workspace's package names, from `cargo metadata`; none without a root manifest."""
    if not (root / "Cargo.toml").exists():
        return set()
    raw = subprocess.run(["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=root,
                         check=True, stdout=subprocess.PIPE).stdout
    return {package["name"] for package in json.loads(raw)["packages"]}


def check_headers(tla=TLA, functions=None, members=None, sources=None, library_dirs=(), root=ROOT):
    """Every structure problem of the specs in `tla`; 1 when there is any."""
    functions = snapshot_functions() if functions is None else functions
    members = workspace_members() if members is None else members
    problems = structure_problems(functions, members, tla, sources, library_dirs, root)
    for problem in problems:
        print(f"tla: {problem}", file=sys.stderr)
    specs = [path for path in tla.glob("*.tla") if not path.name.startswith("MC")]
    configurations = list(tla.glob("MC*.cfg"))
    print(f"tla: {len(specs)} specs and {len(configurations)} configurations checked, "
          f"{len(problems)} problems")
    return 1 if problems else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    where = argparse.ArgumentParser(add_help=False)
    where.add_argument("--tla-dir", help="the spec directory (default: this repository's)")
    where.add_argument("--repo-root", help="the repository of --tla-dir (default: the checkout holding it)")
    where.add_argument("--library-dir", action="append", default=[],
                       help="a module directory TLC searches after <tla-dir>/generated")
    where.add_argument("--schema", action="append", default=[],
                       help="a families.schema.json whose keys a lean owner may be (default: this repository's)")
    where.add_argument("--proofs-dir", action="append", default=[],
                       help="a Lean source root a models declaration may be in (default: this repository's)")
    where.add_argument("--no-workspace-crates", action="store_true",
                       help="the repository has no Cargo workspace; every spec names `crates: none`")
    runner = commands.add_parser("run", parents=[where])
    runner.add_argument("--all", action="store_true", help="every configuration")
    runner.add_argument("--spec", action="append", help="every configuration of this spec")
    runner.add_argument("--config", action="append", help="one configuration, by its file stem")
    runner.add_argument("--crate", action="append", help="specs whose header names this crate")
    runner.add_argument("--lean", action="append", help="specs whose lean or models line names this Lean owner")
    runner.add_argument("--files", help="specs a change to the listed repository paths selects")
    runner.add_argument("--timeout", type=int, default=int(os.environ.get("TLA_TIMEOUT", "1800")),
                        help="seconds per configuration; a timeout fails it")
    runner.add_argument("--jobs", type=int, default=int(os.environ.get("TLA_JOBS", "4")),
                        help="configurations checked at once, one TLC worker each")
    runner.add_argument("--heap", default=os.environ.get("TLA_HEAP", "4g"), help="TLC heap per configuration")
    runner.add_argument("--fresh", action="store_true",
                        help="run TLC on every selected configuration, ignoring recorded outcomes")
    chooser = commands.add_parser("select", parents=[where])
    chooser.add_argument("--files", required=True)
    commands.add_parser("check-headers", parents=[where])
    tracer = commands.add_parser("traces")
    tracer.add_argument("--check", action="store_true")
    tracer.add_argument("--fresh", action="store_true",
                        help="with --check, run TLC for every configuration instead of reusing recorded digests")
    commands.add_parser("install")
    arguments = parser.parse_args()
    if arguments.command == "run":
        sys.exit(run(arguments))
    if arguments.command == "select":
        files = [line.strip() for line in Path(arguments.files).read_text().splitlines() if line.strip()]
        print("\n".join(select_in(layout(arguments), files)))
    elif arguments.command == "check-headers":
        checked = layout(arguments)
        sys.exit(check_headers(checked.tla, snapshot_functions(checked.schemas),
                               workspace_members(checked.root) if checked.workspace else set(),
                               lean_sources(checked.proofs), checked.library_dirs, checked.root))
    elif arguments.command == "traces":
        if arguments.fresh and not arguments.check:
            parser.error("traces --fresh needs --check; regenerating always runs TLC")
        traces(arguments.check, arguments.fresh)
    elif arguments.command == "install":
        java, jar = install()
        print(f"java: {java}\ntla2tools: {jar}\njvm: {' '.join(JVM_OPTIONS)}")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Publish a macOS prerelease from notarize-staged-artifact.yml outputs.

Used by .github/workflows/publish-staged-prerelease.yml. Every GitHub call
goes through `gh api` / `gh release` authenticated with the workflow's
GITHUB_TOKEN. Events created with GITHUB_TOKEN do not start new workflow
runs (except workflow_dispatch/repository_dispatch), so publishing the tag
does not start the tag-triggered release rebuild workflows; `publish` checks
that afterwards.

Subcommands (configuration comes only from environment variables):

  collect  Read-only. Validate inputs; require the target commit to exist and
           the tag and any release for it to be absent; require each notarize
           run to be a successful workflow_dispatch run of
           notarize-staged-artifact.yml on the default branch; download that
           run's single output artifact; re-check Apple's log binding offline
           (jobId == receipt id, status Accepted, sha256 == staged sha256);
           require the output hashes to equal the operator-pinned hashes; build
           the release assets (the notarized app zip byte-for-byte, a
           deterministic CLI tarball, checksum files) and the release notes.
  publish  Re-check that the tag/release are still absent; create the tag ref
           exclusively at the target commit (an existing ref is a conflict and
           is never updated); create a DRAFT prerelease on that existing tag;
           require the draft's asset names and GitHub-computed digests to
           equal the local manifest; re-read the tag ref immediately before
           publishing and refuse unless it is a commit ref at the target; then
           publish and re-check the ref. Finally, a bounded observation lists
           workflow runs for the tag (not proof that none will start).

The target SHA is the operator-selected tag target. This workflow does not
prove the artifacts were built from it; the release notes say so and record
the operator's provenance basis and the candidate-approval record.
"""

import calendar
import gzip
import hashlib
import importlib.util
import io
import json
import os
import plistlib
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import time
import zipfile
import zlib
from pathlib import Path

_NOTARY_JSON_SPEC = importlib.util.spec_from_file_location(
    "notary_json", Path(__file__).resolve().parent / "notary_json.py"
)
_NOTARY_JSON = importlib.util.module_from_spec(_NOTARY_JSON_SPEC)
_NOTARY_JSON_SPEC.loader.exec_module(_NOTARY_JSON)

NOTARIZE_WORKFLOW_PATH = ".github/workflows/notarize-staged-artifact.yml"
# A notarize run is only accepted if these files at the run's head commit are
# byte-identical (same blob) to the ones at this publishing workflow's commit.
NOTARIZE_IMPLEMENTATION = (
    NOTARIZE_WORKFLOW_PATH,
    ".github/scripts/notarize-staged-artifact.sh",
    ".github/scripts/notary_json.py",
)
TAG_RE = re.compile(r"^v([0-9]+\.[0-9]+\.[0-9]+-rc[0-9]+)$")
SHA40_RE = re.compile(r"^[0-9a-f]{40}$")
SHA64_RE = re.compile(r"^[0-9a-f]{64}$")
RUN_ID_RE = re.compile(r"^[1-9][0-9]{0,19}$")
BRANCH_RE = re.compile(r"^(?!-)(?!.*\.\.)[A-Za-z0-9._/-]{1,200}$")
UUID_RE = re.compile(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
NOTE_RE = re.compile(r"^[^\x00-\x08\x0b-\x1f\x7f]{0,2000}$")
APPROVAL_URL_RE = re.compile(
    r"^https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/(pull|issues)/[0-9]+#issuecomment-([0-9]{1,20})$"
)
APPROVER_ASSOCIATIONS = ("OWNER", "MEMBER", "COLLABORATOR")
OUTPUT_NAME_RE = re.compile(r"^[A-Za-z0-9._-]{1,128}$")
MAX_RELEASE_PAGES = 50
CLI_DIR = "gents-aarch64-apple-darwin"
CLI_TARBALL = CLI_DIR + ".tar.gz"
RUNTIME_APP_ROOT = "GentsRuntime.app"
RUNTIME_APP_PLIST = RUNTIME_APP_ROOT + "/Contents/Info.plist"
RUNTIME_APP_EXEC = RUNTIME_APP_ROOT + "/Contents/MacOS/gents"
EXPECTED_CLI_IDENTIFIER = "com.source-inc.gents.cli"
GZIP_COMPRESSLEVEL = 9
CHUNK_SIZE = 65536


class Refused(Exception):
    """Fail-closed refusal with a fixed message."""


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    with open(path, "rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


class Gh:
    """Thin wrapper over the gh CLI; never echoes response bodies on error."""

    def __init__(self, repo):
        self.repo = repo

    def run(self, args, stdin=None):
        result = subprocess.run(["gh"] + args, input=stdin, capture_output=True)
        return result.returncode, result.stdout, result.stderr

    def api(self, path, method="GET", body=None, accept=None, allow_404=False):
        args = ["api", "-X", method, path]
        if accept:
            args += ["-H", "Accept: " + accept]
        stdin = None
        if body is not None:
            args += ["--input", "-"]
            stdin = json.dumps(body).encode()
        code, out, err = self.run(args, stdin)
        if code != 0:
            if allow_404 and b"HTTP 404" in err:
                return None
            raise Refused("GitHub API {} {} failed".format(method, path.split("?")[0]))
        return out

    def json(self, path, **kwargs):
        raw = self.api(path, **kwargs)
        return None if raw is None else json.loads(raw)


def config():
    env = os.environ
    cfg = {
        "repo": env.get("GITHUB_REPOSITORY", ""),
        "default_branch": env.get("TRUSTED_DEFAULT_BRANCH", ""),
        "tag": env.get("RELEASE_TAG", ""),
        "target_sha": env.get("TARGET_SHA", ""),
        "app_run_id": env.get("APP_NOTARIZE_RUN_ID", ""),
        "cli_run_id": env.get("CLI_NOTARIZE_RUN_ID", ""),
        "app_sha256": env.get("APP_ASSET_SHA256", ""),
        "cli_sha256": env.get("CLI_BINARY_SHA256", ""),
        "provenance": env.get("PROVENANCE_NOTE", ""),
        "approval_url": env.get("CANDIDATE_APPROVAL_URL", ""),
        "work": env.get("PUBLISH_WORK_DIR", ""),
        "run_url": env.get("RUN_URL", ""),
        "target_branch": env.get("TARGET_BRANCH", ""),
        "off_default_ack": env.get("AUTHORIZE_OFF_DEFAULT_TARGET", ""),
        "publisher_sha": env.get("PUBLISHER_SHA", ""),
    }
    checks = (
        ("repo", re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")),
        ("default_branch", re.compile(r"^[A-Za-z0-9_./-]+$")),
        ("tag", TAG_RE),
        ("target_sha", SHA40_RE),
        ("app_run_id", RUN_ID_RE),
        ("cli_run_id", RUN_ID_RE),
        ("app_sha256", SHA64_RE),
        ("cli_sha256", SHA64_RE),
        ("provenance", NOTE_RE),
        ("approval_url", APPROVAL_URL_RE),
        ("publisher_sha", SHA40_RE),
    )
    for key, pattern in checks:
        if not pattern.match(cfg[key]):
            raise Refused("input {} is missing or malformed".format(key))
    if cfg["target_branch"] and (
        not BRANCH_RE.match(cfg["target_branch"]) or cfg["target_branch"] == cfg["default_branch"]
    ):
        raise Refused("input target_branch is malformed or names the default branch")
    if cfg["off_default_ack"] and cfg["off_default_ack"] != cfg["target_sha"]:
        raise Refused("authorize_off_default_target, when set, must equal target_sha exactly")
    if bool(cfg["off_default_ack"]) != bool(cfg["target_branch"]):
        raise Refused("target_branch and authorize_off_default_target must be given together")
    if not cfg["provenance"].strip():
        raise Refused("input provenance is required (state the basis for the source claim)")
    if not cfg["approval_url"].startswith("https://github.com/{}/".format(cfg["repo"])):
        raise Refused("input approval_url must link to a record in this repository")
    if cfg["app_run_id"] == cfg["cli_run_id"]:
        raise Refused("app and cli notarize runs must differ")
    if not cfg["work"]:
        raise Refused("PUBLISH_WORK_DIR is empty")
    cfg["version"] = TAG_RE.match(cfg["tag"]).group(1)
    cfg["app_asset"] = "gents-desktop_{}_aarch64.app.zip".format(cfg["version"])
    return cfg


# ------------------------------------------------------------------ checks
def check_target(gh, cfg):
    commit = gh.json("repos/{}/commits/{}".format(cfg["repo"], cfg["target_sha"]))
    if not isinstance(commit, dict) or commit.get("sha") != cfg["target_sha"]:
        raise Refused("target commit not found")
    date = commit["commit"]["committer"]["date"]
    return calendar.timegm(time.strptime(date, "%Y-%m-%dT%H:%M:%SZ"))


def list_releases(gh, cfg):
    """All releases, drafts included (visible to a contents: write token)."""
    found = []
    for page in range(1, MAX_RELEASE_PAGES + 1):
        releases = gh.json("repos/{}/releases?per_page=100&page={}".format(cfg["repo"], page))
        if not isinstance(releases, list):
            raise Refused("release listing is malformed")
        if not releases:
            return found
        found += releases
    raise Refused("release listing exceeded the page limit; refusing")


def check_unpublished(gh, cfg):
    if gh.api("repos/{}/git/ref/tags/{}".format(cfg["repo"], cfg["tag"]), allow_404=True) is not None:
        raise Refused("tag {} already exists; refusing to modify it".format(cfg["tag"]))
    for release in list_releases(gh, cfg):
        if release.get("tag_name") == cfg["tag"]:
            raise Refused(
                "a release (draft={}) already exists for {}; remove it deliberately before retrying".format(
                    release.get("draft"), cfg["tag"]
                )
            )


def is_ancestor(gh, cfg, base, head):
    """True if `head` is reachable from `base` (compare base...head)."""
    cmp = gh.json("repos/{}/compare/{}...{}".format(cfg["repo"], base, head))
    status = cmp.get("status") if isinstance(cmp, dict) else None
    if status not in ("identical", "behind", "ahead", "diverged"):
        raise Refused("commit comparison returned an unexpected status")
    return status in ("identical", "behind")


def check_target_reachable(gh, cfg):
    """Classify the target; never changes it.

    On the default branch: no off-default inputs may be given. Off the default
    branch: the operator must explicitly authorize that exact SHA
    (authorize_off_default_target == target_sha) and name a branch that
    contains it. The notes state the outcome either way.
    """
    if is_ancestor(gh, cfg, cfg["default_branch"], cfg["target_sha"]):
        if cfg["target_branch"]:
            raise Refused("target is on the default branch; do not pass off-default authorization inputs")
        cfg["reachability"] = "reachable from the default branch `{}`".format(cfg["default_branch"])
        return
    if not cfg["off_default_ack"]:
        raise Refused(
            "target {} is NOT an ancestor of the default branch {}. Refusing. To publish this exact commit "
            "anyway, dispatch with authorize_off_default_target={} and target_branch=<branch containing it>; "
            "the notes will say it is not on {}".format(
                cfg["target_sha"], cfg["default_branch"], cfg["target_sha"], cfg["default_branch"]
            )
        )
    branch = gh.json("repos/{}/branches/{}".format(cfg["repo"], cfg["target_branch"]))
    head = ((branch or {}).get("commit") or {}).get("sha") if isinstance(branch, dict) else None
    if not isinstance(head, str) or not SHA40_RE.match(head):
        raise Refused("target_branch could not be resolved")
    if not is_ancestor(gh, cfg, head, cfg["target_sha"]):
        raise Refused("target {} is not reachable from branch {}".format(cfg["target_sha"], cfg["target_branch"]))
    cfg["reachability"] = (
        "**not** an ancestor of the default branch `{}`; publication of this exact commit was explicitly "
        "authorized off the default branch; reachable from branch `{}` (head `{}`) at publication".format(
            cfg["default_branch"], cfg["target_branch"], head
        )
    )


def check_approval(gh, cfg):
    """The approval record must be a comment in this repository, by an
    owner/member/collaborator, that names the full target SHA. Its content
    hash is recorded so publish can detect later edits."""
    match = APPROVAL_URL_RE.match(cfg["approval_url"])
    comment = gh.json("repos/{}/issues/comments/{}".format(cfg["repo"], match.group(2)))
    if not isinstance(comment, dict):
        raise Refused("approval record is unreadable")
    if comment.get("html_url") != cfg["approval_url"]:
        raise Refused("approval record URL does not match the comment")
    if comment.get("author_association") not in APPROVER_ASSOCIATIONS:
        raise Refused("approval record author is not an owner, member or collaborator")
    body = comment.get("body")
    if not isinstance(body, str) or cfg["target_sha"] not in body:
        raise Refused("approval record does not name the full target SHA")
    login = (comment.get("user") or {}).get("login")
    created = comment.get("created_at")
    for value in (login, created, comment.get("updated_at")):
        if not isinstance(value, str) or not re.match(r"^[A-Za-z0-9:._-]{1,64}$", value):
            raise Refused("approval record metadata is malformed")
    cfg["approval"] = {
        "url": cfg["approval_url"],
        "author": login,
        "association": comment["author_association"],
        "created_at": created,
        "updated_at": comment["updated_at"],
        "body_sha256": sha256_bytes(body.encode("utf-8")),
    }


def blob_sha(gh, cfg, path, ref):
    entry = gh.json("repos/{}/contents/{}?ref={}".format(cfg["repo"], path, ref))
    value = entry.get("sha") if isinstance(entry, dict) else None
    if not isinstance(value, str) or not re.match(r"^[0-9a-f]{40}$", value):
        raise Refused("could not read {} at {}".format(path, ref))
    return value


def check_run(gh, cfg, run_id):
    run = gh.json("repos/{}/actions/runs/{}".format(cfg["repo"], run_id))
    expected = {
        "path": NOTARIZE_WORKFLOW_PATH,
        "event": "workflow_dispatch",
        "head_branch": cfg["default_branch"],
        "status": "completed",
        "conclusion": "success",
    }
    for field, value in expected.items():
        if run.get(field) != value:
            raise Refused("notarize run {} has unexpected {}".format(run_id, field))
    if (run.get("repository") or {}).get("full_name") != cfg["repo"]:
        raise Refused("notarize run {} belongs to another repository".format(run_id))
    attempt = run.get("run_attempt")
    if not isinstance(attempt, int) or attempt < 1:
        raise Refused("notarize run {} has no valid attempt".format(run_id))
    head = run.get("head_sha")
    if not isinstance(head, str) or not SHA40_RE.match(head):
        raise Refused("notarize run {} has no valid head commit".format(run_id))
    if not is_ancestor(gh, cfg, cfg["default_branch"], head):
        raise Refused("notarize run {} head is not on the default branch".format(run_id))
    for path in NOTARIZE_IMPLEMENTATION:
        if blob_sha(gh, cfg, path, head) != blob_sha(gh, cfg, path, cfg["publisher_sha"]):
            raise Refused(
                "notarize run {} used a different {} than this publishing workflow's commit".format(run_id, path)
            )
    return attempt


def fetch_outputs(gh, cfg, run_id, attempt, dest):
    name = "notarize-staged-{}-{}".format(run_id, attempt)
    listing = gh.json("repos/{}/actions/runs/{}/artifacts?per_page=100".format(cfg["repo"], run_id))
    matches = [a for a in listing.get("artifacts", []) if a.get("name") == name]
    if len(matches) != 1 or matches[0].get("expired"):
        raise Refused("notarize run {} has no single unexpired output artifact {}".format(run_id, name))
    data = gh.api("repos/{}/actions/artifacts/{}/zip".format(cfg["repo"], matches[0]["id"]))
    dest.mkdir(parents=True)
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        for info in archive.infolist():
            if info.is_dir() or not OUTPUT_NAME_RE.match(info.filename):
                raise Refused("notarize output artifact has an unexpected entry")
            (dest / info.filename).write_bytes(archive.read(info))


def _load_json(path):
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        raise Refused("{} missing or unparseable".format(path.name))


def _read_bounded(handle, remaining, expected_size=None, collect=False):
    """Stream-read a zip or tar member while enforcing a running byte cap."""
    hasher = hashlib.sha256()
    chunks = [] if collect else None
    read_total = 0
    while True:
        chunk = handle.read(CHUNK_SIZE)
        if not chunk:
            break
        read_total += len(chunk)
        if read_total > remaining:
            raise Refused("runtime-app archive expands beyond the size limit")
        hasher.update(chunk)
        if collect:
            chunks.append(chunk)
    if expected_size is not None and read_total != expected_size:
        raise Refused("runtime-app archive entry size does not match zip header")
    return read_total, hasher.hexdigest(), (b"".join(chunks) if collect else None)


def inspect_runtime_app_zip(path):
    """Validate a stapled GentsRuntime.app zip and return sorted entries + executable sha256."""
    plist_bytes = None
    try:
        with zipfile.ZipFile(path) as archive:
            infos = archive.infolist()
            if not infos:
                raise Refused("runtime-app archive is empty")
            if len(infos) > _NOTARY_JSON.MAX_ENTRIES:
                raise Refused("runtime-app archive has too many entries")
            total = 0
            keys = {}
            link_keys = set()
            by_path = {}
            raw_parts = []
            for info in infos:
                name = info.filename
                if "\x00" in name or "\\" in name or name.startswith("/") or name.endswith("//"):
                    raise Refused("runtime-app archive entry has an unsafe path")
                ftype = stat.S_IFMT(info.external_attr >> 16)
                if ftype not in _NOTARY_JSON.ALLOWED_TYPES:
                    raise Refused("runtime-app archive entry has an unsupported file type")
                is_dir = ftype == stat.S_IFDIR or (ftype == 0 and name.endswith("/"))
                if not is_dir and name.endswith("/"):
                    raise Refused("runtime-app archive non-directory entry ends with '/'")
                trimmed = name[:-1] if name.endswith("/") else name
                parts = trimmed.split("/")
                if any(part in ("", ".", "..") or part.startswith("._") for part in parts):
                    raise Refused("runtime-app archive entry has an unsafe path component")
                if parts[0] != RUNTIME_APP_ROOT:
                    raise Refused("runtime-app archive must contain only {}".format(RUNTIME_APP_ROOT))
                rel = "/".join(parts)
                key = _NOTARY_JSON.alias_key(rel)
                if key in keys:
                    raise Refused("runtime-app archive has duplicate or filesystem-equivalent entry names")
                keys[key] = rel
                perm = (info.external_attr >> 16) & 0o777
                remaining = _NOTARY_JSON.MAX_TOTAL_BYTES - total
                if ftype == stat.S_IFLNK:
                    if len(parts) == 1:
                        raise Refused("runtime-app archive root is a symlink")
                    with archive.open(info) as handle:
                        size, _, raw_target = _read_bounded(handle, remaining, info.file_size, collect=True)
                    total += size
                    target = raw_target.decode("utf-8", errors="strict")
                    if not target or target.startswith("/") or "\x00" in target or "\\" in target:
                        raise Refused("runtime-app archive symlink has an unsafe target")
                    if any(part in ("", ".", "..") for part in target.split("/")):
                        raise Refused("runtime-app archive symlink target uses '..', '.' or empty components")
                    link_keys.add(key)
                    by_path[rel] = {
                        "rel": rel,
                        "zip_name": name,
                        "kind": tarfile.SYMTYPE,
                        "mode": perm or 0o755,
                        "linkname": target,
                    }
                elif is_dir:
                    if info.file_size != 0:
                        raise Refused("runtime-app archive directory entry has non-zero size")
                    dir_mode = perm or 0o755
                    if (dir_mode & 0o500) != 0o500:
                        raise Refused("runtime-app archive directory is not readable and searchable")
                    by_path[rel] = {"rel": rel, "zip_name": name, "kind": tarfile.DIRTYPE, "mode": dir_mode}
                else:
                    if len(parts) == 1:
                        raise Refused("runtime-app archive root must be a directory")
                    need_bytes = rel == RUNTIME_APP_PLIST
                    with archive.open(info) as handle:
                        size, digest, payload = _read_bounded(
                            handle, remaining, info.file_size, collect=need_bytes
                        )
                    total += size
                    if need_bytes:
                        plist_bytes = payload
                    default_mode = 0o755 if rel == RUNTIME_APP_EXEC else 0o644
                    by_path[rel] = {
                        "rel": rel,
                        "zip_name": name,
                        "kind": tarfile.REGTYPE,
                        "mode": perm or default_mode,
                        "size": size,
                        "sha256": digest,
                    }
                raw_parts.append(parts)
            for parts in raw_parts:
                for depth in range(1, len(parts)):
                    ancestor = "/".join(parts[:depth])
                    akey = _NOTARY_JSON.alias_key(ancestor)
                    if akey in link_keys:
                        raise Refused("runtime-app archive entry lies beneath a symlink")
                    if ancestor in by_path:
                        if by_path[ancestor]["kind"] != tarfile.DIRTYPE:
                            raise Refused("runtime-app archive entry lies beneath a non-directory")
                    elif akey in keys:
                        raise Refused("runtime-app archive has duplicate or filesystem-equivalent entry names")
                    else:
                        keys[akey] = ancestor
                        by_path[ancestor] = {"rel": ancestor, "zip_name": None, "kind": tarfile.DIRTYPE, "mode": 0o755}
    except Refused:
        raise
    except (OSError, zipfile.BadZipFile, zipfile.LargeZipFile, zlib.error, RuntimeError, UnicodeError):
        raise Refused("runtime-app archive is missing or unreadable")

    plist_entry = by_path.get(RUNTIME_APP_PLIST)
    if not plist_entry or plist_entry["kind"] != tarfile.REGTYPE or plist_bytes is None:
        raise Refused("runtime-app archive is missing {}".format(RUNTIME_APP_PLIST))
    try:
        plist_data = plistlib.loads(plist_bytes)
    except Exception:
        raise Refused("runtime-app {} is unreadable or malformed".format(RUNTIME_APP_PLIST))
    if (
        not isinstance(plist_data, dict)
        or plist_data.get("CFBundleExecutable") != "gents"
        or plist_data.get("CFBundleIdentifier") != EXPECTED_CLI_IDENTIFIER
    ):
        raise Refused("runtime-app {} does not bind expected executable and bundle identifier".format(RUNTIME_APP_PLIST))

    exec_entry = by_path.get(RUNTIME_APP_EXEC)
    if not exec_entry or exec_entry["kind"] != tarfile.REGTYPE or exec_entry["size"] <= 0:
        raise Refused("runtime-app archive is missing {}".format(RUNTIME_APP_EXEC))
    if (exec_entry["mode"] & 0o100) == 0:
        raise Refused("runtime-app executable {} is not executable".format(RUNTIME_APP_EXEC))
    ordered = [by_path[k] for k in sorted(by_path, key=lambda p: p.split("/"))]
    return ordered, exec_entry["sha256"]


def verify_outputs(dest, kind, expected_sha):
    receipt = _load_json(dest / "receipt.json")
    submission = receipt.get("submission_id")
    staged = receipt.get("artifact_sha256")
    receipt_kind = receipt.get("artifact_kind")
    if not isinstance(submission, str) or not UUID_RE.match(submission):
        raise Refused("{} receipt has no valid submission id".format(kind))
    if not isinstance(staged, str) or not SHA64_RE.match(staged):
        raise Refused("{} receipt has no valid staged sha256".format(kind))
    log = _load_json(dest / "notary-log.json")
    if log.get("jobId") != submission:
        raise Refused("{} notary log jobId does not match receipt".format(kind))
    if log.get("status") != "Accepted":
        raise Refused("{} notary log status is not Accepted".format(kind))
    if not isinstance(log.get("sha256"), str) or log["sha256"].lower() != staged:
        raise Refused("{} notary log sha256 does not match staged artifact".format(kind))
    try:
        lines = (dest / "SHA256SUMS").read_text().splitlines()
    except OSError:
        raise Refused("{} SHA256SUMS missing".format(kind))
    if len(lines) != 1 or not re.match(r"^[0-9a-f]{64}  [A-Za-z0-9._-]+$", lines[0]):
        raise Refused("{} SHA256SUMS malformed".format(kind))
    digest, name = lines[0].split("  ", 1)
    cli_format = None
    if kind == "app":
        if (
            not name.endswith("-notarized.zip")
            or name.lower().startswith("gentsruntime-")
            or (dest / "gents").exists()
            or (receipt_kind is not None and receipt_kind != "app")
        ):
            raise Refused("app outputs are not an app notarization result")
    elif name == "gents":
        if receipt_kind is not None and receipt_kind != "cli":
            raise Refused("cli outputs do not match receipt artifact_kind")
        if zipfile.is_zipfile(dest / name):
            raise Refused("cli binary output cannot be a zip archive")
        cli_format = "binary"
    elif name == "GentsRuntime-{}-notarized.zip".format(staged[:16]):
        if receipt_kind is not None and receipt_kind != "runtime-app":
            raise Refused("cli runtime-app outputs do not match receipt artifact_kind")
        cli_format = "runtime-app"
    else:
        raise Refused("cli outputs are not a cli notarization result")
    actual = sha256_file(dest / name)
    if actual != digest or actual != expected_sha:
        raise Refused("{} output sha256 does not match the pinned value".format(kind))
    result = {"file": dest / name, "submission_id": submission, "staged_sha256": staged, "sha256": actual}
    if kind == "cli":
        result["format"] = cli_format
        if cli_format == "runtime-app":
            _, exec_sha = inspect_runtime_app_zip(dest / name)
            result["executable_sha256"] = exec_sha
        else:
            result["executable_sha256"] = actual
    return result


# ------------------------------------------------------------------ assets
def build_cli_tarball(binary, license_bytes, mtime, path):
    with open(path, "wb") as raw, gzip.GzipFile(
        filename="", mode="wb", fileobj=raw, mtime=0, compresslevel=GZIP_COMPRESSLEVEL
    ) as gz, tarfile.open(fileobj=gz, mode="w", format=tarfile.PAX_FORMAT) as tar:

        def add(name, data, mode, kind=tarfile.REGTYPE):
            info = tarfile.TarInfo(name)
            info.type = kind
            info.mode = mode
            info.mtime = mtime
            info.uid = info.gid = 0
            info.uname = info.gname = ""
            if kind == tarfile.REGTYPE:
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
            else:
                tar.addfile(info)

        add(CLI_DIR, b"", 0o755, tarfile.DIRTYPE)
        add(CLI_DIR + "/LICENSE", license_bytes, 0o644)
        add(CLI_DIR + "/gents", binary, 0o755)


def check_cli_tarball(path, expected_sha, expected_mtime=None, expected_license_sha256=None):
    try:
        with tarfile.open(path, "r:gz") as tar:
            members = tar.getmembers()
            if [m.name for m in members] != [CLI_DIR, CLI_DIR + "/LICENSE", CLI_DIR + "/gents"]:
                raise Refused("CLI tarball layout is unexpected")
            root_m, lic_m, bin_m = members
            if not root_m.isdir() or root_m.mode != 0o755:
                raise Refused("CLI tarball root directory is unexpected")
            if not lic_m.isreg() or lic_m.mode != 0o644:
                raise Refused("CLI tarball LICENSE entry is unexpected")
            if not bin_m.isreg() or bin_m.mode != 0o755:
                raise Refused("CLI tarball does not contain the pinned binary")
            bin_bytes = tar.extractfile(bin_m).read()
            if sha256_bytes(bin_bytes) != expected_sha:
                raise Refused("CLI tarball does not contain the pinned binary")
            if zipfile.is_zipfile(io.BytesIO(bin_bytes)):
                raise Refused("CLI tarball bare binary cannot be a zip archive")
            if expected_license_sha256 is not None:
                if sha256_bytes(tar.extractfile(lic_m).read()) != expected_license_sha256:
                    raise Refused("CLI tarball LICENSE differs from target commit")
            for member in members:
                if member.uid != 0 or member.gid != 0 or member.uname != "" or member.gname != "":
                    raise Refused("CLI tarball ownership is not normalized")
                if expected_mtime is not None and member.mtime != expected_mtime:
                    raise Refused("CLI tarball mtime does not match target commit")
    except Refused:
        raise
    except (OSError, tarfile.TarError, EOFError, zlib.error):
        raise Refused("CLI tarball is unreadable")


def build_cli_runtime_app_tarball(notarized_zip, license_bytes, mtime, path):
    entries, _ = inspect_runtime_app_zip(notarized_zip)
    with zipfile.ZipFile(notarized_zip) as archive, open(path, "wb") as raw, gzip.GzipFile(
        filename="", mode="wb", fileobj=raw, mtime=0, compresslevel=GZIP_COMPRESSLEVEL
    ) as gz, tarfile.open(fileobj=gz, mode="w", format=tarfile.PAX_FORMAT) as tar:

        def add_info(name, mode, kind, size=0, linkname=""):
            info = tarfile.TarInfo(name)
            info.type = kind
            info.mode = mode
            info.mtime = mtime
            info.uid = info.gid = 0
            info.uname = info.gname = ""
            if kind == tarfile.REGTYPE:
                info.size = size
            elif kind == tarfile.SYMTYPE:
                info.linkname = linkname
            return info

        tar.addfile(add_info(CLI_DIR, 0o755, tarfile.DIRTYPE))
        tar.addfile(
            add_info(CLI_DIR + "/LICENSE", 0o644, tarfile.REGTYPE, size=len(license_bytes)),
            io.BytesIO(license_bytes),
        )
        tar.addfile(add_info(CLI_DIR + "/gents", 0o755, tarfile.SYMTYPE, linkname=RUNTIME_APP_EXEC))
        for entry in entries:
            name = CLI_DIR + "/" + entry["rel"]
            if entry["kind"] == tarfile.REGTYPE:
                info = add_info(name, entry["mode"], tarfile.REGTYPE, size=entry["size"])
                with archive.open(entry["zip_name"]) as src:
                    tar.addfile(info, src)
            elif entry["kind"] == tarfile.SYMTYPE:
                tar.addfile(add_info(name, entry["mode"], tarfile.SYMTYPE, linkname=entry["linkname"]))
            else:
                tar.addfile(add_info(name, entry["mode"], tarfile.DIRTYPE))


def check_cli_runtime_app_tarball(path, notarized_zip, expected_mtime=None, expected_license_sha256=None):
    entries, exec_sha = inspect_runtime_app_zip(notarized_zip)
    expected_names = [CLI_DIR, CLI_DIR + "/LICENSE", CLI_DIR + "/gents"] + [
        CLI_DIR + "/" + entry["rel"] for entry in entries
    ]
    try:
        with tarfile.open(path, "r:gz") as tar:
            members = tar.getmembers()
            if [m.name for m in members] != expected_names:
                raise Refused("CLI runtime-app tarball layout is unexpected")
            if not members[0].isdir() or members[0].mode != 0o755:
                raise Refused("CLI runtime-app tarball root is not a directory")
            if not members[1].isreg() or members[1].mode != 0o644:
                raise Refused("CLI runtime-app tarball LICENSE is not a regular file")
            if not members[2].issym() or members[2].mode != 0o755 or members[2].linkname != RUNTIME_APP_EXEC:
                raise Refused("CLI runtime-app tarball gents symlink is unexpected")
            for member, entry in zip(members[3:], entries):
                if member.type != entry["kind"] or member.mode != entry["mode"]:
                    raise Refused("CLI runtime-app tarball entry metadata differs from pinned zip")
                if entry["kind"] == tarfile.REGTYPE:
                    if member.size != entry["size"]:
                        raise Refused("CLI runtime-app tarball entry bytes differ from pinned zip")
                    _, digest, _ = _read_bounded(
                        tar.extractfile(member), entry["size"], expected_size=entry["size"]
                    )
                    if digest != entry["sha256"]:
                        raise Refused("CLI runtime-app tarball entry bytes differ from pinned zip")
                elif entry["kind"] == tarfile.SYMTYPE:
                    if member.linkname != entry["linkname"]:
                        raise Refused("CLI runtime-app tarball symlink target differs from pinned zip")
            if expected_license_sha256 is not None:
                if sha256_bytes(tar.extractfile(members[1]).read()) != expected_license_sha256:
                    raise Refused("CLI runtime-app tarball LICENSE differs from target commit")
            for member in members:
                if member.uid != 0 or member.gid != 0 or member.uname != "" or member.gname != "":
                    raise Refused("CLI runtime-app tarball ownership is not normalized")
                if expected_mtime is not None and member.mtime != expected_mtime:
                    raise Refused("CLI runtime-app tarball mtime does not match target commit")
    except Refused:
        raise
    except (OSError, tarfile.TarError, EOFError, zlib.error):
        raise Refused("CLI runtime-app tarball is unreadable")
    return exec_sha


def release_notes(cfg, app, cli, assets):
    repo_url = "https://github.com/{}".format(cfg["repo"])
    if cli.get("format") == "runtime-app":
        cli_bullet = (
            "- **CLI** (`{}`): `{}` bundle with `gents` symlink, Developer ID signed by Source, Inc. "
            "(team 4LPKFKCXDA), notarized by Apple, ticket stapled. Notary submission `{}`.".format(
                CLI_TARBALL, RUNTIME_APP_ROOT, cli["submission_id"]
            )
        )
        cli_digest_line = (
            "Stapled `{}` zip SHA-256: `{}`; `{}` SHA-256: `{}`.".format(
                RUNTIME_APP_ROOT, cli["sha256"], RUNTIME_APP_EXEC, cli["executable_sha256"]
            )
        )
    else:
        cli_bullet = (
            "- **CLI** (`{}`): Developer ID signed by Source, Inc. (team 4LPKFKCXDA), notarized by Apple "
            "(submission `{}`). Command-line binaries cannot carry a stapled ticket; "
            "Gatekeeper checks the ticket online on first run.".format(CLI_TARBALL, cli["submission_id"])
        )
        cli_digest_line = "CLI binary inside the tarball: `{}`.".format(cli["sha256"])
    lines = [
        "## macOS prerelease: notarized desktop app and CLI (Apple silicon only)",
        "",
        "This prerelease contains **only** the macOS arm64 desktop app and the macOS arm64 CLI.",
        "There is no DMG, no Linux package and no x86_64 build in this release.",
        "",
        "- **Desktop app** (`{}`): Developer ID signed by Source, Inc. (team 4LPKFKCXDA), notarized by Apple, "
        "ticket stapled. Notary submission `{}`.".format(cfg["app_asset"], app["submission_id"]),
        cli_bullet,
        "",
        "### Source provenance",
        "",
        "- **Tag target (operator-selected):** commit [`{0}`]({1}/commit/{0}). This workflow checks that the "
        "commit exists; it does **not** prove that these binaries were built from it.".format(cfg["target_sha"], repo_url),
        "- **Branch reachability:** " + cfg["reachability"] + ".",
        "- **Basis for the source claim (operator statement):** " + cfg["provenance"].strip(),
        "- **Candidate approval record:** {} by `{}` ({}), created {}; it names this exact commit. "
        "The record's text was hashed and re-checked before publication.".format(
            cfg["approval"]["url"], cfg["approval"]["author"], cfg["approval"]["association"].lower(),
            cfg["approval"]["created_at"],
        ),
        "- **Not established:** a clean source tree at build time, or a reproducible build.",
    ]
    lines += ["", "### SHA-256", "", "| Asset | SHA-256 |", "|---|---|"]
    for name, digest in assets.items():
        lines.append("| `{}` | `{}` |".format(name, digest))
    lines += [
        "",
        cli_digest_line,
        "",
        "Notarization runs: [{0}]({2}/actions/runs/{0}) (app), [{1}]({2}/actions/runs/{1}) (CLI).".format(
            cfg["app_run_id"], cfg["cli_run_id"], repo_url
        ),
    ]
    if cfg["run_url"]:
        lines.append("Published by {}.".format(cfg["run_url"]))
    return "\n".join(lines) + "\n"


def collect(gh, cfg):
    work = Path(cfg["work"])
    if work.exists():
        raise Refused("work directory already exists")
    work.mkdir(parents=True)
    mtime = check_target(gh, cfg)
    check_target_reachable(gh, cfg)
    check_approval(gh, cfg)
    check_unpublished(gh, cfg)
    results = {}
    for kind, run_id, pinned in (
        ("app", cfg["app_run_id"], cfg["app_sha256"]),
        ("cli", cfg["cli_run_id"], cfg["cli_sha256"]),
    ):
        attempt = check_run(gh, cfg, run_id)
        fetch_outputs(gh, cfg, run_id, attempt, work / kind)
        results[kind] = verify_outputs(work / kind, kind, pinned)

    assets_dir = work / "assets"
    assets_dir.mkdir()
    inputs_dir = work / "inputs"
    inputs_dir.mkdir()
    # Keep inputs/ non-empty in legacy binary mode so actions/upload-artifact
    # (if-no-files-found: error) always uploads it; publish cross-checks it.
    (inputs_dir / "cli-format.txt").write_text(results["cli"]["format"] + "\n")
    shutil.copyfile(results["app"]["file"], assets_dir / cfg["app_asset"])
    license_bytes = gh.api(
        "repos/{}/contents/LICENSE?ref={}".format(cfg["repo"], cfg["target_sha"]),
        accept="application/vnd.github.raw+json",
    )
    license_sha = sha256_bytes(license_bytes)
    if results["cli"]["format"] == "runtime-app":
        cli_source = inputs_dir / "cli-source.zip"
        shutil.copyfile(results["cli"]["file"], cli_source)
        build_cli_runtime_app_tarball(cli_source, license_bytes, mtime, assets_dir / CLI_TARBALL)
        check_cli_runtime_app_tarball(
            assets_dir / CLI_TARBALL, cli_source, expected_mtime=mtime, expected_license_sha256=license_sha
        )
    else:
        build_cli_tarball(results["cli"]["file"].read_bytes(), license_bytes, mtime, assets_dir / CLI_TARBALL)
        check_cli_tarball(
            assets_dir / CLI_TARBALL, cfg["cli_sha256"], expected_mtime=mtime, expected_license_sha256=license_sha
        )

    digests = {
        cfg["app_asset"]: sha256_file(assets_dir / cfg["app_asset"]),
        CLI_TARBALL: sha256_file(assets_dir / CLI_TARBALL),
    }
    if digests[cfg["app_asset"]] != cfg["app_sha256"]:
        raise Refused("app asset copy does not match the pinned value")
    (assets_dir / "SHA256SUMS-desktop-macos.txt").write_text(
        "{}  {}\n".format(digests[cfg["app_asset"]], cfg["app_asset"])
    )
    (assets_dir / "SHA256SUMS-cli-macos.txt").write_text("{}  {}\n".format(digests[CLI_TARBALL], CLI_TARBALL))
    for name in ("SHA256SUMS-desktop-macos.txt", "SHA256SUMS-cli-macos.txt"):
        digests[name] = sha256_file(assets_dir / name)

    (work / "notes.md").write_text(release_notes(cfg, results["app"], results["cli"], digests))
    manifest = {
        "tag": cfg["tag"],
        "target_sha": cfg["target_sha"],
        "assets": digests,
        "reachability": cfg["reachability"],
        "approval": cfg["approval"],
        "app_asset_sha256": cfg["app_sha256"],
        "cli_binary_sha256": cfg["cli_sha256"],
        "cli_format": results["cli"]["format"],
        "cli_executable_sha256": results["cli"]["executable_sha256"],
        "app_submission_id": results["app"]["submission_id"],
        "cli_submission_id": results["cli"]["submission_id"],
    }
    (work / "manifest.json").write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    for name, digest in digests.items():
        print("asset {} sha256 {}".format(name, digest))
    return manifest


def find_release(gh, cfg):
    return [r for r in list_releases(gh, cfg) if r.get("tag_name") == cfg["tag"]]


def read_tag_ref(gh, cfg):
    """Return the tag ref's object, refusing anything but a commit ref."""
    ref = gh.json("repos/{}/git/ref/tags/{}".format(cfg["repo"], cfg["tag"]))
    if not isinstance(ref, dict) or ref.get("ref") != "refs/tags/" + cfg["tag"]:
        raise Refused("tag ref lookup returned an unexpected ref")
    obj = ref.get("object") or {}
    return obj.get("type"), obj.get("sha")


def require_tag_at_target(gh, cfg, when):
    kind, sha = read_tag_ref(gh, cfg)
    if kind != "commit" or sha != cfg["target_sha"]:
        raise Refused("tag {} does not point at the target commit {}; refusing".format(cfg["tag"], when))


def create_tag_exclusively(gh, cfg):
    """POST /git/refs fails (HTTP 422) if the ref exists: never updated."""
    try:
        created = gh.json(
            "repos/{}/git/refs".format(cfg["repo"]),
            method="POST",
            body={"ref": "refs/tags/" + cfg["tag"], "sha": cfg["target_sha"]},
        )
    except Refused:
        raise Refused("could not create tag {} exclusively (it may already exist); nothing was updated".format(cfg["tag"]))
    if not isinstance(created, dict) or created.get("ref") != "refs/tags/" + cfg["tag"]:
        raise Refused("tag creation returned an unexpected ref")
    obj = created.get("object") or {}
    if obj.get("type") != "commit" or obj.get("sha") != cfg["target_sha"]:
        raise Refused("tag creation returned an unexpected object")


def observe_tag_runs(gh, cfg):
    """Bounded observation: list workflow runs whose head branch is the tag.

    This is evidence, not proof or protection; the preventive control is
    GitHub's suppression of workflow triggers for GITHUB_TOKEN events.
    """
    runs = gh.json("repos/{}/actions/runs?branch={}&per_page=100".format(cfg["repo"], cfg["tag"]))
    if (
        not isinstance(runs, dict)
        or not isinstance(runs.get("total_count"), int)
        or not isinstance(runs.get("workflow_runs"), list)
    ):
        raise Refused("workflow run listing for the tag is malformed; check the Actions tab manually")
    if runs["total_count"] != 0 or runs["workflow_runs"]:
        names = sorted({str(r.get("name")) for r in runs["workflow_runs"] if isinstance(r, dict)})
        raise Refused(
            "observed {} workflow run(s) for {} ({}); inspect and cancel before they modify assets".format(
                runs["total_count"], cfg["tag"], ", ".join(names) or "unnamed"
            )
        )


def publish(gh, cfg, settle_seconds=20):
    work = Path(cfg["work"])
    manifest = _load_json(work / "manifest.json")
    if manifest.get("tag") != cfg["tag"] or manifest.get("target_sha") != cfg["target_sha"]:
        raise Refused("collected manifest does not match inputs")
    if manifest.get("app_asset_sha256") != cfg["app_sha256"] or manifest.get("cli_binary_sha256") != cfg["cli_sha256"]:
        raise Refused("collected manifest pins do not match inputs")
    expected = manifest["assets"]
    assets_dir = work / "assets"
    if set(expected) != {cfg["app_asset"], CLI_TARBALL, "SHA256SUMS-desktop-macos.txt", "SHA256SUMS-cli-macos.txt"}:
        raise Refused("collected manifest has an unexpected asset set")
    for name, digest in expected.items():
        if sha256_file(assets_dir / name) != digest:
            raise Refused("local asset {} changed since collection".format(name))
    if expected[cfg["app_asset"]] != cfg["app_sha256"]:
        raise Refused("app asset does not match the pinned value")
    cli_format = manifest.get("cli_format")
    if cli_format not in ("binary", "runtime-app"):
        raise Refused("collected manifest has an unexpected cli_format")
    format_marker = work / "inputs" / "cli-format.txt"
    try:
        if format_marker.is_symlink() or format_marker.read_text().strip() != cli_format:
            raise Refused("collected inputs format marker does not match manifest")
    except OSError:
        raise Refused("collected inputs format marker is missing")
    cli_source = work / "inputs" / "cli-source.zip"
    if cli_format == "binary":
        if cli_source.exists() or cli_source.is_symlink():
            raise Refused("unexpected runtime-app zip present for binary cli format")
        check_cli_tarball(assets_dir / CLI_TARBALL, cfg["cli_sha256"])
    else:
        if not cli_source.is_file() or cli_source.is_symlink() or sha256_file(cli_source) != cfg["cli_sha256"]:
            raise Refused("collected runtime-app zip does not match the pinned value")
        exec_sha = check_cli_runtime_app_tarball(assets_dir / CLI_TARBALL, cli_source)
        if manifest.get("cli_executable_sha256") != exec_sha:
            raise Refused("collected manifest executable sha256 does not match the tarball")
    if (assets_dir / "SHA256SUMS-desktop-macos.txt").read_text() != "{}  {}\n".format(
        expected[cfg["app_asset"]], cfg["app_asset"]
    ):
        raise Refused("desktop SHA256SUMS does not match collected app asset")
    if (assets_dir / "SHA256SUMS-cli-macos.txt").read_text() != "{}  {}\n".format(
        expected[CLI_TARBALL], CLI_TARBALL
    ):
        raise Refused("CLI SHA256SUMS does not match collected CLI tarball")
    mtime = check_target(gh, cfg)
    license_bytes = gh.api(
        "repos/{}/contents/LICENSE?ref={}".format(cfg["repo"], cfg["target_sha"]),
        accept="application/vnd.github.raw+json",
    )
    license_sha = sha256_bytes(license_bytes)
    if cli_format == "binary":
        check_cli_tarball(
            assets_dir / CLI_TARBALL, cfg["cli_sha256"], expected_mtime=mtime, expected_license_sha256=license_sha
        )
    else:
        check_cli_runtime_app_tarball(
            assets_dir / CLI_TARBALL, cli_source, expected_mtime=mtime, expected_license_sha256=license_sha
        )
    check_target_reachable(gh, cfg)
    if manifest.get("reachability") != cfg["reachability"]:
        raise Refused("target reachability changed since collection; refusing")
    check_approval(gh, cfg)
    if manifest.get("approval") != cfg["approval"]:
        raise Refused("approval record changed since collection; refusing")
    ordered_digests = {
        name: expected[name]
        for name in (cfg["app_asset"], CLI_TARBALL, "SHA256SUMS-desktop-macos.txt", "SHA256SUMS-cli-macos.txt")
    }
    expected_notes = release_notes(
        cfg,
        {"submission_id": manifest.get("app_submission_id")},
        {
            "submission_id": manifest.get("cli_submission_id"),
            "format": cli_format,
            "sha256": cfg["cli_sha256"],
            "executable_sha256": manifest.get("cli_executable_sha256"),
        },
        ordered_digests,
    )
    try:
        actual_notes = (work / "notes.md").read_text()
    except OSError:
        raise Refused("collected notes.md is missing")
    if actual_notes != expected_notes:
        raise Refused("collected release notes do not match verified manifest")
    check_unpublished(gh, cfg)

    create_tag_exclusively(gh, cfg)
    require_tag_at_target(gh, cfg, "after creating it")
    print("created tag {} at {}".format(cfg["tag"], cfg["target_sha"]))

    args = [
        "release", "create", cfg["tag"],
        "--repo", cfg["repo"],
        "--verify-tag",
        "--draft", "--prerelease", "--latest=false",
        "--title", cfg["tag"],
        "--notes-file", str(work / "notes.md"),
    ] + [str(assets_dir / name) for name in sorted(expected)]
    code, _, _ = gh.run(args)
    if code != 0:
        raise Refused("creating the draft release failed; the tag exists; follow the runbook recovery before any retry")

    drafts = find_release(gh, cfg)
    if len(drafts) != 1 or not drafts[0].get("draft"):
        raise Refused("expected exactly one draft release for the tag")
    release = drafts[0]
    if not release.get("prerelease"):
        raise Refused("draft release is not a prerelease; left as draft")
    remote = {a.get("name"): a for a in release.get("assets", [])}
    if set(remote) != set(expected):
        raise Refused("draft release asset names differ from the manifest; left as draft")
    for name, digest in expected.items():
        if remote[name].get("digest") != "sha256:" + digest:
            raise Refused("draft asset {} digest differs from the manifest; left as draft".format(name))
    print("draft {} verified: {} assets match the manifest".format(release.get("id"), len(expected)))

    require_tag_at_target(gh, cfg, "immediately before publishing; left as draft")
    published = gh.json(
        "repos/{}/releases/{}".format(cfg["repo"], release["id"]), method="PATCH", body={"draft": False}
    )
    if not isinstance(published, dict) or published.get("draft") is not False:
        raise Refused("publishing the release failed")
    if published.get("tag_name") != cfg["tag"]:
        raise Refused("published release has an unexpected tag")
    require_tag_at_target(gh, cfg, "after publishing")
    print("published {} at {}".format(published.get("html_url"), cfg["target_sha"]))

    time.sleep(settle_seconds)
    observe_tag_runs(gh, cfg)
    print("bounded observation: no workflow runs listed for {} after {}s".format(cfg["tag"], settle_seconds))
    return published


def main(argv):
    if len(argv) != 2 or argv[1] not in ("collect", "publish"):
        print("usage: publish_staged_prerelease.py collect|publish", file=sys.stderr)
        return 64
    cfg = config()
    gh = Gh(cfg["repo"])
    if argv[1] == "collect":
        collect(gh, cfg)
    else:
        publish(gh, cfg)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv))
    except Refused as exc:
        print("::error::publish-staged-prerelease: {}".format(exc))
        sys.exit(1)

#!/usr/bin/env python3
"""Move directories between CI jobs and runs through the LAN S3 cache.

A run archive (`upload`, `download`) carries a build's nextest archive to the
jobs of the same run: `upload` writes `_manifest.json` last and reports its
SHA-256; `download` takes exactly the run attempt and manifest digest the build
job reported.

A cache directory (`cache-save`, `cache-restore`) is kept under a
content-addressed key that any run may read. Each save writes its files under
a generation prefix of its own and its manifest last, so the manifest a
restore reads names the files of exactly one save. A key the cache does not
hold is a miss; a bucket it does not hold is a failure.
"""

from __future__ import annotations

import argparse
import contextlib
from dataclasses import dataclass, field
from datetime import datetime, timezone
import hashlib
import hmac
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import sys
import tempfile
import time
from urllib.parse import quote, urlsplit

ENV_PREFIX = "GENTS_ARCHIVE_S3_"
DEFAULT_BUCKET = "gents-nextest-archives"
DEFAULT_REGION = "garage"
DEFAULT_ENV_FILE = "/etc/gents-nextest/s3.env"
REQUIRED = ("ENDPOINT", "ACCESS_KEY", "SECRET_KEY")
SETTINGS = (*REQUIRED, "BUCKET", "REGION")
ON_THE_WIRE = ("ENDPOINT", "ACCESS_KEY", "BUCKET", "REGION")

MANIFEST = "_manifest.json"
CACHE_PREFIX = "lean-cache"
CACHE_COMMANDS = ("cache-save", "cache-restore")
SCHEMA = 1
SHA256_HEX = re.compile(r"[0-9a-f]{64}")
ENTRY_MEMBERS = ("path", "size", "sha256")
GENERATION_BYTES = 8
GENERATION = re.compile(rf"[0-9a-f]{{{2 * GENERATION_BYTES}}}")
NO_SUCH_BUCKET = "<Code>NoSuchBucket</Code>"
CHUNK = 4 * 1024 * 1024
MIB = 1024 * 1024
SOCKET_TIMEOUT_SECONDS = 60
RETRIES = 2
RETRY_BACKOFF_SECONDS = 1.0
RETRIED_STATUSES = (408, 429)
UNSIGNED_PAYLOAD = "UNSIGNED-PAYLOAD"


class ArchiveError(Exception):
    """The transfer failed and a retry would not help."""


class NotFound(ArchiveError):
    """The bucket holds no object under `key`."""

    def __init__(self, message: str, key: str):
        super().__init__(message)
        self.key = key


class Transient(Exception):
    pass


@dataclass(frozen=True)
class Config:
    endpoint: str
    access_key: str
    secret_key: str = field(repr=False)
    bucket: str = DEFAULT_BUCKET
    region: str = DEFAULT_REGION


def log(message: str) -> None:
    print(f"archive_s3: {message}", file=sys.stderr, flush=True)


@contextlib.contextmanager
def local_io(action: str, path):
    """Filesystem errors are not retried: only the network is transient."""
    try:
        yield
    except OSError as error:
        raise ArchiveError(f"cannot {action} {path}: {error.strerror or error}") from error


def read_env_file(path: Path) -> dict[str, str]:
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return {}
    except (OSError, UnicodeDecodeError) as error:
        log(f"cannot read {path}: {getattr(error, 'strerror', None) or 'not UTF-8'}")
        return {}
    values = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        name, value = line.split("=", 1)
        name = name.strip()
        if name.startswith("export "):
            name = name[len("export "):].strip()
        value = value.strip()
        if len(value) >= 2 and value[0] == value[-1] and value[0] in "'\"":
            value = value[1:-1]
        values[name] = value
    return values


def load_config(environ=None) -> Config | None:
    environ = os.environ if environ is None else environ
    values = {name: environ[ENV_PREFIX + name] for name in SETTINGS if environ.get(ENV_PREFIX + name)}
    if any(name not in values for name in SETTINGS):
        from_file = read_env_file(Path(environ.get(ENV_PREFIX + "ENV_FILE") or DEFAULT_ENV_FILE))
        for name in SETTINGS:
            if from_file.get(ENV_PREFIX + name):
                values.setdefault(name, from_file[ENV_PREFIX + name])
    missing = [ENV_PREFIX + name for name in REQUIRED if name not in values]
    if missing:
        log(f"S3 is not configured ({', '.join(missing)} unset)")
        return None
    return Config(**{name.lower(): value for name, value in values.items()})


def _hmac(key: bytes, message: str) -> bytes:
    return hmac.new(key, message.encode(), hashlib.sha256).digest()


def authorization(method: str, path: str, query: str, headers: dict[str, str], payload_hash: str,
                  access_key: str, secret_key: str, region: str) -> str:
    """The SigV4 Authorization header; `path` is URI-encoded and every header given is signed."""
    amz_date = headers["x-amz-date"]
    date = amz_date[:8]
    signed = sorted((name.lower(), " ".join(value.split())) for name, value in headers.items())
    names = ";".join(name for name, _ in signed)
    canonical = "\n".join([method, path, query, "".join(f"{name}:{value}\n" for name, value in signed),
                           names, payload_hash])
    scope = f"{date}/{region}/s3/aws4_request"
    to_sign = "\n".join(["AWS4-HMAC-SHA256", amz_date, scope, hashlib.sha256(canonical.encode()).hexdigest()])
    key = f"AWS4{secret_key}".encode()
    for part in (date, region, "s3", "aws4_request"):
        key = _hmac(key, part)
    signature = hmac.new(key, to_sign.encode(), hashlib.sha256).hexdigest()
    return f"AWS4-HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders={names}, Signature={signature}"


def content_length(response) -> int | None:
    value = (response.getheader("Content-Length") or "").strip()
    return int(value) if re.fullmatch(r"[0-9]+", value) else None


class Bucket:
    """Path-style S3 object PUT and GET, streamed, retried only on a transient network failure."""

    def __init__(self, config: Config, timeout: float = SOCKET_TIMEOUT_SECONDS):
        for name in ON_THE_WIRE:
            value = getattr(config, name.lower())
            if not (value.isascii() and value.isprintable()):
                raise ArchiveError(f"{ENV_PREFIX}{name} holds a character outside printable ASCII")
        try:
            endpoint = urlsplit(config.endpoint if "://" in config.endpoint else f"http://{config.endpoint}")
            valid = endpoint.scheme in ("http", "https") and endpoint.hostname and endpoint.port != 0
            if valid:
                endpoint.hostname.encode("idna")
        except (ValueError, UnicodeError) as error:
            raise ArchiveError(f"{ENV_PREFIX}ENDPOINT is not a URL: {error}") from error
        if not valid or "@" in endpoint.netloc:
            raise ArchiveError(f"{ENV_PREFIX}ENDPOINT is not an http(s) URL without credentials")
        self.config = config
        self.timeout = timeout
        self.host = endpoint.netloc
        self.connection = (http.client.HTTPSConnection if endpoint.scheme == "https"
                           else http.client.HTTPConnection)
        self.base = f"{endpoint.path.rstrip('/')}/{quote(config.bucket, safe='-_.~')}/"

    def _exchange(self, method: str, key: str, chunks=(), length: int | None = None, sink=None) -> None:
        path = self.base + quote(key, safe="/-_.~")
        headers = {
            "host": self.host,
            "x-amz-content-sha256": UNSIGNED_PAYLOAD,
            "x-amz-date": datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ"),
        }
        headers["authorization"] = authorization(
            method, path, "", headers, UNSIGNED_PAYLOAD,
            self.config.access_key, self.config.secret_key, self.config.region)
        if length is not None:
            headers["content-length"] = str(length)
        connection = self.connection(self.host, timeout=self.timeout)
        try:
            connection.putrequest(method, path, skip_host=True, skip_accept_encoding=True)
            for name, value in headers.items():
                connection.putheader(name, value)
            try:
                connection.endheaders()
                for chunk in chunks:
                    connection.send(chunk)
            except (BrokenPipeError, ConnectionResetError) as error:
                # A server that rejects a PUT may answer and close before it reads the body.
                try:
                    response = connection.getresponse()
                except (OSError, http.client.HTTPException):
                    raise error from None
                if response.status < 300:
                    raise
            else:
                response = connection.getresponse()
            if response.status >= 300:
                body = response.read(2048).decode("utf-8", "replace")
                detail = " ".join(body.split())[:300]
                message = f"{method} {key}: HTTP {response.status} {detail}".rstrip()
                if response.status >= 500 or response.status in RETRIED_STATUSES:
                    raise Transient(message)
                if response.status == 404 and NO_SUCH_BUCKET not in body:
                    raise NotFound(message, key)
                raise ArchiveError(message)
            expected = content_length(response)
            received = 0
            while chunk := response.read(CHUNK):
                received += len(chunk)
                if sink is not None:
                    sink(chunk)
            if expected is not None and received != expected:
                raise Transient(f"{method} {key}: truncated response: {received}/{expected} bytes")
        finally:
            connection.close()

    def _retrying(self, attempt):
        for tried in range(RETRIES + 1):
            try:
                return attempt()
            except (Transient, OSError, http.client.HTTPException) as error:
                reason = str(error) or type(error).__name__
                if tried == RETRIES:
                    raise ArchiveError(f"{reason} (after {RETRIES + 1} attempts)") from error
                log(f"retrying after: {reason}")
                time.sleep(RETRY_BACKOFF_SECONDS * 2 ** tried)

    def put_bytes(self, key: str, data: bytes) -> None:
        self._retrying(lambda: self._exchange("PUT", key, [data], len(data)))

    def put_file(self, key: str, path: Path) -> tuple[int, str]:
        """Stream the file once per attempt; returns the size and SHA-256 of what was sent."""
        def attempt():
            digest = hashlib.sha256()
            with local_io("read", path):
                source = path.open("rb")
            with source:
                with local_io("read", path):
                    size = os.fstat(source.fileno()).st_size

                def chunks():
                    sent = 0
                    while sent < size:
                        with local_io("read", path):
                            chunk = source.read(min(CHUNK, size - sent))
                        if not chunk:
                            break
                        digest.update(chunk)
                        sent += len(chunk)
                        yield chunk
                    with local_io("read", path):
                        grown = source.read(1)
                    if sent != size or grown:
                        raise ArchiveError(f"{path} changed size while it was uploaded")

                self._exchange("PUT", key, chunks(), size)
            return size, digest.hexdigest()

        return self._retrying(attempt)

    def get_bytes(self, key: str) -> bytes:
        def attempt():
            parts = []
            self._exchange("GET", key, sink=parts.append)
            return b"".join(parts)

        return self._retrying(attempt)

    def get_file(self, key: str, path: Path) -> tuple[int, str]:
        """Stream the object into `path`, replacing it on each attempt; returns its size and SHA-256."""
        def attempt():
            digest = hashlib.sha256()
            size = 0
            with local_io("write", path):
                target = path.open("wb")

            def sink(chunk):
                nonlocal size
                with local_io("write", path):
                    target.write(chunk)
                digest.update(chunk)
                size += len(chunk)

            try:
                self._exchange("GET", key, sink=sink)
            finally:
                with local_io("write", path):
                    target.close()
            return size, digest.hexdigest()

        return self._retrying(attempt)


def _component(value) -> str:
    cleaned = re.sub(r"[^A-Za-z0-9._-]", "_", str(value))
    if not cleaned.strip("."):
        raise ArchiveError(f"{value!r} cannot name an object key component")
    return cleaned


def prefix(run_id, run_attempt, archive) -> str:
    return f"{_component(run_id)}/{_component(run_attempt)}/{_component(archive)}/"


@dataclass(frozen=True)
class Place:
    """The key prefix a directory is stored under and the identity its manifest must repeat.

    With `generations`, every upload stores its files under a prefix of its own
    below `base` and its manifest names them there; without, they sit at `base`.
    """
    base: str
    identity: dict
    generations: bool = False


def archive_place(archive: str, run_id: str, run_attempt: int) -> Place:
    return Place(prefix(run_id, run_attempt, archive),
                 {"archive": archive, "run_id": str(run_id), "run_attempt": run_attempt})


def cache_place(key: str) -> Place:
    """The manifest repeats the key exactly, so a key that sanitizes to another's
    prefix is refused the other's files instead of served them."""
    return Place(f"{CACHE_PREFIX}/{_component(key)}/", {"key": key}, generations=True)


def safe_relative_path(value) -> str:
    """The manifest path, or an error when it could resolve outside the directory."""
    if not isinstance(value, str) or not value or "\0" in value or "\\" in value:
        raise ArchiveError(f"manifest names an unsafe path: {value!r}")
    parts = value.split("/")
    if value.startswith("/") or re.match(r"[A-Za-z]:", value) or any(part in ("", ".", "..") for part in parts):
        raise ArchiveError(f"manifest names an unsafe path: {value!r}")
    return value


def _walk_failed(error: OSError):
    raise error


def archive_files(directory: Path) -> list[str]:
    found = []
    with local_io("read", directory):
        if directory.is_symlink():
            raise ArchiveError(f"{directory} is a symlink; an archive holds only regular files")
        for root, directories, names in os.walk(directory, onerror=_walk_failed):
            for name in (*directories, *names):
                path = Path(root) / name
                if path.is_symlink():
                    raise ArchiveError(f"{path} is a symlink; an archive holds only regular files")
                if name in names:
                    if not path.is_file():
                        raise ArchiveError(f"{path} is not a regular file")
                    found.append(path.relative_to(directory).as_posix())
    return sorted(found)


def _summary(verb: str, count: int, size: int, started: float, where: str) -> None:
    seconds = time.monotonic() - started
    rate = size / MIB / seconds if seconds > 0 else 0.0
    log(f"{verb} {count} file(s), {size / MIB:.1f} MiB in {seconds:.1f} s ({rate:.1f} MiB/s) {where}")


def upload(bucket: Bucket, directory: Path, place: Place) -> str:
    """Returns the SHA-256 of the manifest, which names every file's own."""
    started = time.monotonic()
    paths = archive_files(directory)
    if MANIFEST in paths:
        raise ArchiveError(f"{directory} holds a file named {MANIFEST}")
    base = place.base
    generation = f"{secrets.token_hex(GENERATION_BYTES)}/" if place.generations else ""
    files = []
    for relative in paths:
        size, sha256 = bucket.put_file(base + generation + relative, directory / relative)
        entry = {"path": relative, "size": size, "sha256": sha256}
        if place.generations:
            entry["object"] = generation + relative
        files.append(entry)
    manifest = {"schema": SCHEMA, **place.identity, "files": files}
    manifest_bytes = json.dumps(manifest, indent=2).encode()
    bucket.put_bytes(base + MANIFEST, manifest_bytes)
    _summary("uploaded", len(files), sum(entry["size"] for entry in files), started,
             f"to s3://{bucket.config.bucket}/{base}")
    return hashlib.sha256(manifest_bytes).hexdigest()


def manifest_files(data: bytes, name: str, place: Place) -> list[dict]:
    """The manifest's entries, each with the `object` below the place's base that holds its bytes."""
    expected = {"schema": SCHEMA, **place.identity}
    members = {*ENTRY_MEMBERS, "object"} if place.generations else set(ENTRY_MEMBERS)
    try:
        manifest = json.loads(data)
    except ValueError as error:
        raise ArchiveError(f"{name} is malformed: {error!r}") from error
    if not isinstance(manifest, dict) or set(manifest) != {*expected, "files"}:
        raise ArchiveError(f"{name} does not have exactly the members {sorted({*expected, 'files'})}")
    found = {member: manifest[member] for member in expected}
    if [type(value) for value in found.values()] != [type(value) for value in expected.values()] or found != expected:
        raise ArchiveError(f"{name} is for {found!r}, not {expected!r}")
    entries = manifest["files"]
    if not isinstance(entries, list) or not entries:
        raise ArchiveError(f"{name} lists no files")
    files = {}
    generations = set()
    for entry in entries:
        if not isinstance(entry, dict) or set(entry) != members:
            raise ArchiveError(f"{name} holds an entry without exactly the members {sorted(members)}: {entry!r}")
        path, size, sha256 = (entry[member] for member in ENTRY_MEMBERS)
        if safe_relative_path(path) in files:
            raise ArchiveError(f"{name} lists {path!r} twice")
        if type(size) is not int or size < 0:
            raise ArchiveError(f"{name} gives {path!r} the size {size!r}")
        if not isinstance(sha256, str) or not SHA256_HEX.fullmatch(sha256):
            raise ArchiveError(f"{name} gives {path!r} the SHA-256 {sha256!r}")
        stored = entry.get("object", path)
        if place.generations:
            generation, _, rest = stored.partition("/") if isinstance(stored, str) else ("", "", None)
            if rest != path or not GENERATION.fullmatch(generation):
                raise ArchiveError(f"{name} stores {path!r} under {stored!r}, not under a generation of its own")
            generations.add(generation)
            if len(generations) > 1:
                raise ArchiveError(f"{name} stores its files under the generations {sorted(generations)}, not under one")
        files[path] = {"path": path, "size": size, "sha256": sha256, "object": stored}
    return list(files.values())


def _real_directory(path: Path) -> None:
    if path.is_symlink():
        raise ArchiveError(f"{path} is a symlink; the archive is not written through it")
    path.mkdir(exist_ok=True)


def fetch(bucket: Bucket, base: str, files: list[dict], directory: Path) -> None:
    """Nothing enters `directory` until every file has matched its manifest entry."""
    with local_io("write under", directory.parent):
        if directory.parent.is_symlink():
            raise ArchiveError(f"{directory.parent} is a symlink; the archive is not staged through it")
        directory.parent.mkdir(parents=True, exist_ok=True)
        staging = Path(tempfile.mkdtemp(prefix=".archive-s3-", dir=directory.parent))
        try:
            for entry in files:
                staged = staging / entry["path"]
                staged.parent.mkdir(parents=True, exist_ok=True)
                size, sha256 = bucket.get_file(base + entry["object"], staged)
                if size != entry["size"] or sha256 != entry["sha256"]:
                    raise ArchiveError(f"{entry['path']} does not match its manifest entry: "
                                       f"{size} bytes sha256 {sha256}, expected {entry['size']} bytes "
                                       f"sha256 {entry['sha256']}")
            _real_directory(directory)
            for entry in files:
                parent = directory
                for part in entry["path"].split("/")[:-1]:
                    parent = parent / part
                    _real_directory(parent)
            for entry in files:
                os.replace(staging / entry["path"], directory / entry["path"])
        finally:
            shutil.rmtree(staging, ignore_errors=True)


def download(bucket: Bucket, directory: Path, place: Place,
             expected_manifest_sha256: str | None = None) -> None:
    started = time.monotonic()
    base = place.base
    name = f"s3://{bucket.config.bucket}/{base}{MANIFEST}"
    data = bucket.get_bytes(base + MANIFEST)
    if expected_manifest_sha256 is not None:
        actual = hashlib.sha256(data).hexdigest()
        if actual != expected_manifest_sha256:
            raise ArchiveError(f"{name} has SHA-256 {actual}, the build reported {expected_manifest_sha256}")
    files = manifest_files(data, name, place)
    fetch(bucket, base, files, directory)
    _summary("downloaded", len(files), sum(entry["size"] for entry in files), started,
             f"from s3://{bucket.config.bucket}/{base}")


def restore(bucket: Bucket, directory: Path, place: Place) -> bool:
    """False when the bucket holds no manifest for the place; a manifest without its files is an error."""
    try:
        download(bucket, directory, place)
    except NotFound as error:
        if error.key != place.base + MANIFEST:
            raise
        log(f"cache miss: s3://{bucket.config.bucket}/{place.base} holds no manifest")
        return False
    return True


def write_output(name: str, value: str) -> None:
    path = os.environ.get("GITHUB_OUTPUT")
    if path:
        with open(path, "a", encoding="utf-8") as output:
            output.write(f"{name}={value}\n")


def positive(value: str) -> int:
    number = int(value)
    if number < 1:
        raise argparse.ArgumentTypeError("must be at least 1")
    return number


def seconds(value: str) -> float:
    number = float(value)
    if not 0 < number < float("inf"):
        raise argparse.ArgumentTypeError("must be a positive number of seconds")
    return number


def sha256_hex(value: str) -> str:
    if not SHA256_HEX.fullmatch(value):
        raise argparse.ArgumentTypeError("must be 64 lowercase hex digits")
    return value


def place_of(args) -> Place:
    if args.command in CACHE_COMMANDS:
        return cache_place(args.key)
    return archive_place(args.archive, args.run_id, args.run_attempt)


def run_download(args) -> int:
    try:
        config = load_config()
        if config is None:
            raise ArchiveError("the build uploaded to S3, which this runner has no settings for")
        download(Bucket(config, timeout=args.timeout), args.dir, place_of(args), args.expected_manifest_sha256)
    except ArchiveError as error:
        log(f"download failed: {error}")
        return 1
    return 0


def run_cache_restore(args) -> int:
    hit = False
    try:
        config = load_config()
        if config is not None:
            hit = restore(Bucket(config, timeout=args.timeout), args.dir, place_of(args))
    except ArchiveError as error:
        log(f"cache-restore failed: {error}")
        if not args.fallback_on_error:
            return 1
    write_output("cache-hit", "true" if hit else "false")
    return 0


def run_store(args, flag: str, elsewhere: str) -> int:
    if not (args.dir.is_dir() and any(path.is_file() for path in args.dir.rglob("*"))):
        log(f"{args.dir} holds no files to upload")
        return 1
    manifest_sha256 = None
    try:
        config = load_config()
        if config is not None:
            manifest_sha256 = upload(Bucket(config, timeout=args.timeout), args.dir, place_of(args))
    except ArchiveError as error:
        log(f"{args.command} failed: {error}")
        if not args.fallback_on_error:
            return 1
    if manifest_sha256 is None:
        log(elsewhere)
        write_output(flag, "false")
    else:
        write_output(flag, "true")
        write_output("manifest_sha256", manifest_sha256)
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    subparsers = {command: commands.add_parser(command) for command in ("upload", "download", *CACHE_COMMANDS)}
    for command, sub in subparsers.items():
        sub.add_argument("--dir", required=True, type=Path)
        sub.add_argument("--timeout", type=seconds, default=SOCKET_TIMEOUT_SECONDS, metavar="SECONDS",
                         help="how long one connect, send or read may wait (default: %(default)s)")
        if command in CACHE_COMMANDS:
            sub.add_argument("--key", required=True, help="the content hash the directory is stored under")
        else:
            sub.add_argument("--archive", required=True)
            sub.add_argument("--run-id", required=True)
            sub.add_argument("--run-attempt", required=True, type=positive)
        if command != "download":
            sub.add_argument(
                "--fallback-on-error", action="store_true",
                help="exit 0 and report that nothing was transferred when the transfer fails")
    subparsers["download"].add_argument(
        "--expected-manifest-sha256", type=sha256_hex,
        help="the manifest_sha256 the upload reported")
    args = parser.parse_args(argv)

    if args.command == "download":
        return run_download(args)
    if args.command == "cache-restore":
        return run_cache_restore(args)
    if args.command == "cache-save":
        return run_store(args, "saved", "the S3 cache was not written")
    return run_store(args, "uploaded", "GitHub artifacts carry the archive")


if __name__ == "__main__":
    sys.exit(main())

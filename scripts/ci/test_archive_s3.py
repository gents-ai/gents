#!/usr/bin/env python3
"""Tests for scripts/ci/archive_s3.py against a local S3 stand-in, and its ci.yml wiring."""

from __future__ import annotations

import contextlib
from datetime import datetime, timezone
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import random
import re
import sys
import tempfile
import threading
import unittest
from unittest import mock
from urllib.parse import unquote

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent.parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import archive_s3  # noqa: E402
from test_gate import CI, sharded, workflow_jobs  # noqa: E402

ACCESS_KEY = "GKtestaccesskey"
SECRET_KEY = "test-secret-key-never-logged"
BUCKET = "gents-nextest-archives"
EMPTY_SHA256 = hashlib.sha256(b"").hexdigest()


def sample_files() -> dict[str, bytes]:
    return {
        "portable.tar.zst": random.Random(20261230).randbytes(3 * 1024 * 1024 + 17),
        "meta/binaries.json": b'{"rust-binaries": {}}',
        "meta/deep/empty": b"",
    }


def write_files(directory: Path, files: dict[str, bytes]) -> None:
    for relative, data in files.items():
        path = directory / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)


class S3Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args) -> None:
        pass

    def reply(self, status: int, body: bytes = b"", send: int | None = None) -> None:
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body if send is None else body[:send])
        if send is not None:
            self.close_connection = True

    def handle_object(self, method: str) -> None:
        store = self.server
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        signed = {name: self.headers[name] for name in ("host", "x-amz-content-sha256", "x-amz-date")}
        expected = archive_s3.authorization(method, self.path, "", signed, "UNSIGNED-PAYLOAD",
                                            ACCESS_KEY, SECRET_KEY, "garage")
        key = unquote(self.path).removeprefix(f"/{BUCKET}/")
        with store.lock:
            store.requests.append((method, key))
            status = store.failures[key].pop(0) if store.failures.get(key) else None
            cut = store.truncations[key].pop(0) if store.truncations.get(key) else None
        if self.headers["Authorization"] != expected:
            self.reply(403, b"<Error><Code>SignatureDoesNotMatch</Code></Error>")
        elif status:
            self.reply(status, b"<Error><Code>ServiceUnavailable</Code></Error>")
        elif method == "PUT":
            with store.lock:
                store.objects[key] = body
            self.reply(200)
        elif key in store.objects:
            self.reply(200, store.objects[key], send=cut)
        else:
            self.reply(404, b"<Error><Code>NoSuchKey</Code></Error>")

    def do_PUT(self) -> None:
        self.handle_object("PUT")

    def do_GET(self) -> None:
        self.handle_object("GET")


class S3Server(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), S3Handler)
        self.lock = threading.Lock()
        self.objects: dict[str, bytes] = {}
        self.requests: list[tuple[str, str]] = []
        self.failures: dict[str, list[int]] = {}
        self.truncations: dict[str, list[int]] = {}


class CannedResponse:
    def __init__(self, status: int, body: bytes = b"") -> None:
        self.status = status
        self.length = len(body)
        self.body = io.BytesIO(body)

    def getheader(self, name: str, default=None):
        return str(self.length) if name.lower() == "content-length" else default

    def read(self, amount: int = -1) -> bytes:
        return self.body.read(amount)


class ScriptedConnection:
    """Stands in for http.client's connection class: records each request, sends nothing."""

    def __init__(self, send_error=None, response=None) -> None:
        self.send_error = send_error
        self.response = response
        self.opened = 0
        self.request: tuple[str, str] | None = None
        self.headers: dict[str, str] = {}

    def __call__(self, _host: str, timeout: float) -> ScriptedConnection:
        self.opened += 1
        return self

    def putrequest(self, method: str, path: str, **_options) -> None:
        self.request = (method, path)

    def putheader(self, name: str, value: str) -> None:
        self.headers[name] = value

    def endheaders(self) -> None:
        pass

    def send(self, _chunk: bytes) -> None:
        if self.send_error is not None:
            raise self.send_error

    def getresponse(self):
        if isinstance(self.response, Exception):
            raise self.response
        return self.response

    def close(self) -> None:
        pass


def workflow_steps(job: str) -> list[str]:
    return re.split(r"^      - ", job, flags=re.M)[1:]


class CapturedLog(unittest.TestCase):
    def setUp(self) -> None:
        self.stderr = io.StringIO()
        for patch in (contextlib.redirect_stderr(self.stderr),
                      mock.patch.object(archive_s3, "RETRY_BACKOFF_SECONDS", 0)):
            patch.__enter__()
            self.addCleanup(patch.__exit__, None, None, None)


class SigV4(CapturedLog):
    def test_matches_the_documented_aws_get_object_example(self) -> None:
        headers = {
            "Host": "examplebucket.s3.amazonaws.com",
            "Range": "bytes=0-9",
            "x-amz-content-sha256": EMPTY_SHA256,
            "x-amz-date": "20130524T000000Z",
        }
        self.assertEqual(
            archive_s3.authorization("GET", "/test.txt", "", headers, EMPTY_SHA256, "AKIAIOSFODNN7EXAMPLE",
                                     "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "us-east-1"),
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, "
            "SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, "
            "Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41")

    def test_a_put_of_a_key_needing_encoding_carries_the_signature_botocore_computes(self) -> None:
        """The path and signature are botocore's S3SigV4Auth output for this request, unsigned payload."""
        bucket = archive_s3.Bucket(archive_s3.Config(endpoint="http://garage.lan:3900", access_key=ACCESS_KEY,
                                                     secret_key=SECRET_KEY, bucket=BUCKET, region="garage"))
        bucket.connection = ScriptedConnection(response=CannedResponse(200))
        clock = mock.Mock()
        clock.now.return_value = datetime(2026, 12, 30, 12, 0, 0, tzinfo=timezone.utc)
        with mock.patch.object(archive_s3, "datetime", clock):
            bucket.put_bytes("777/1/portable/dir with space/a+b/\u00fc.tar.zst", b"payload")
        self.assertEqual(bucket.connection.request, (
            "PUT", "/gents-nextest-archives/777/1/portable/dir%20with%20space/a%2Bb/%C3%BC.tar.zst"))
        self.assertEqual(bucket.connection.headers, {
            "host": "garage.lan:3900",
            "x-amz-content-sha256": "UNSIGNED-PAYLOAD",
            "x-amz-date": "20261230T120000Z",
            "content-length": "7",
            "authorization": "AWS4-HMAC-SHA256 Credential=GKtestaccesskey/20261230/garage/s3/aws4_request, "
                             "SignedHeaders=host;x-amz-content-sha256;x-amz-date, "
                             "Signature=54a4d1e517c7d79f0f50dd7a00ac73e079986756598a02c521b270f61db209ae",
        })


class Configuration(CapturedLog):
    def setUp(self) -> None:
        super().setUp()
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.env_file = Path(directory.name) / "s3.env"

    def environ(self, **values: str) -> dict[str, str]:
        return {"GENTS_ARCHIVE_S3_ENV_FILE": str(self.env_file),
                **{f"GENTS_ARCHIVE_S3_{name}": value for name, value in values.items()}}

    def test_env_file_lines_parse_with_comments_quotes_and_export(self) -> None:
        self.env_file.write_text(
            "# garage credentials\n"
            "\n"
            "GENTS_ARCHIVE_S3_ENDPOINT=http://10.0.0.5:3900\n"
            "  GENTS_ARCHIVE_S3_ACCESS_KEY = 'GKquoted'  \n"
            'export GENTS_ARCHIVE_S3_SECRET_KEY="se=cret"\n'
            "GENTS_ARCHIVE_S3_REGION=has#hash # kept\n"
            "not a setting\n"
            "UNRELATED=1\n",
            encoding="utf-8")
        self.assertEqual(archive_s3.read_env_file(self.env_file), {
            "GENTS_ARCHIVE_S3_ENDPOINT": "http://10.0.0.5:3900",
            "GENTS_ARCHIVE_S3_ACCESS_KEY": "GKquoted",
            "GENTS_ARCHIVE_S3_SECRET_KEY": "se=cret",
            "GENTS_ARCHIVE_S3_REGION": "has#hash # kept",
            "UNRELATED": "1",
        })
        self.assertEqual(
            archive_s3.load_config(self.environ(REGION="garage")),
            archive_s3.Config(endpoint="http://10.0.0.5:3900", access_key="GKquoted", secret_key="se=cret",
                              bucket="gents-nextest-archives", region="garage"))

    def test_environment_wins_over_the_env_file_and_empty_values_are_unset(self) -> None:
        self.env_file.write_text(
            "GENTS_ARCHIVE_S3_ENDPOINT=http://file:3900\n"
            "GENTS_ARCHIVE_S3_ACCESS_KEY=file-access\n"
            "GENTS_ARCHIVE_S3_SECRET_KEY=file-secret\n"
            "GENTS_ARCHIVE_S3_BUCKET=file-bucket\n",
            encoding="utf-8")
        config = archive_s3.load_config(self.environ(ENDPOINT="http://env:3900", ACCESS_KEY="", REGION="lan"))
        self.assertEqual(config, archive_s3.Config(endpoint="http://env:3900", access_key="file-access",
                                                   secret_key="file-secret", bucket="file-bucket", region="lan"))

    def test_a_complete_environment_needs_no_env_file(self) -> None:
        config = archive_s3.load_config(self.environ(ENDPOINT="http://env:3900", ACCESS_KEY="a",
                                                     SECRET_KEY="s", BUCKET="b", REGION="r"))
        self.assertEqual((config.bucket, config.region), ("b", "r"))

    def test_a_missing_env_file_leaves_s3_unconfigured_and_names_what_is_unset(self) -> None:
        self.assertEqual(archive_s3.read_env_file(self.env_file), {})
        self.assertIsNone(archive_s3.load_config(self.environ(ENDPOINT="http://env:3900")))
        self.assertIn("GENTS_ARCHIVE_S3_ACCESS_KEY, GENTS_ARCHIVE_S3_SECRET_KEY unset", self.stderr.getvalue())

    def test_an_env_file_that_is_not_utf8_leaves_s3_unconfigured(self) -> None:
        self.env_file.write_bytes(b"GENTS_ARCHIVE_S3_SECRET_KEY=\xff\xfe\n")
        self.assertEqual(archive_s3.read_env_file(self.env_file), {})
        self.assertIsNone(archive_s3.load_config(self.environ()))
        self.assertIn(f"cannot read {self.env_file}: not UTF-8", self.stderr.getvalue())

    def test_the_secret_stays_out_of_the_config_repr(self) -> None:
        config = archive_s3.Config(endpoint="http://x", access_key="a", secret_key=SECRET_KEY)
        self.assertNotIn(SECRET_KEY, repr(config))

    def test_settings_that_cannot_go_on_the_wire_are_refused(self) -> None:
        valid = {"endpoint": "http://garage.lan:3900", "access_key": "a", "secret_key": "s"}
        archive_s3.Bucket(archive_s3.Config(**valid))
        for name, value in (("endpoint", "http://[::1"), ("endpoint", "http://u:p@host"), ("endpoint", "http://@host"),
                            ("endpoint", "ftp://host"), ("endpoint", "http://host:port"), ("endpoint", "http://"),
                            ("endpoint", "http://ho\nst"), ("endpoint", "http://h\u00f6st"),
                            ("access_key", "a\r\nx-injected: 1"), ("access_key", "\u00e9"),
                            ("region", "gar\tage"), ("bucket", "b\x00")):
            with self.subTest(name=name, value=value), self.assertRaises(archive_s3.ArchiveError) as raised:
                archive_s3.Bucket(archive_s3.Config(**{**valid, name: value}))
            self.assertIn(f"GENTS_ARCHIVE_S3_{name.upper()}", str(raised.exception))


class Paths(unittest.TestCase):
    def test_prefix_is_run_attempt_archive_with_unsafe_characters_replaced(self) -> None:
        self.assertEqual(archive_s3.prefix("123", 2, "portable"), "123/2/portable/")
        self.assertEqual(archive_s3.prefix("12/3", 1, "a b/../c"), "12_3/1/a_b_.._c/")
        for component in ("", ".", ".."):
            with self.assertRaises(archive_s3.ArchiveError):
                archive_s3.prefix("1", 1, component)

    def test_manifest_paths_that_could_leave_the_directory_are_refused(self) -> None:
        for path in ("a.tar.zst", "meta/deep/file", "..hidden", "a..b/c"):
            self.assertEqual(archive_s3.safe_relative_path(path), path)
        for path in ("../escape", "a/../../escape", "/abs/path", "C:/windows", "c:evil", "a\\b", "a\0b",
                     "a//b", "./a", "a/.", "a/", "", None, 7):
            with self.assertRaises(archive_s3.ArchiveError, msg=repr(path)):
                archive_s3.safe_relative_path(path)


class Transfer(CapturedLog):
    def setUp(self) -> None:
        super().setUp()
        self.server = S3Server()
        thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True)
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)

        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.source = self.root / "source"
        self.target = self.root / "work/target"
        self.output = self.root / "github-output"
        self.files = sample_files()
        write_files(self.source, self.files)

        patch = mock.patch.dict(os.environ, {
            "GENTS_ARCHIVE_S3_ENDPOINT": f"http://127.0.0.1:{self.server.server_port}",
            "GENTS_ARCHIVE_S3_ACCESS_KEY": ACCESS_KEY,
            "GENTS_ARCHIVE_S3_SECRET_KEY": SECRET_KEY,
            "GENTS_ARCHIVE_S3_BUCKET": BUCKET,
            "GENTS_ARCHIVE_S3_REGION": "garage",
            "GENTS_ARCHIVE_S3_ENV_FILE": str(self.root / "absent.env"),
            "GITHUB_OUTPUT": str(self.output),
        })
        patch.start()
        self.addCleanup(patch.stop)

    def run_cli(self, command: str, directory: Path, *extra: str, attempt: int = 1, run_id: str = "777") -> int:
        return archive_s3.main([command, "--dir", str(directory), "--archive", "portable",
                                "--run-id", run_id, "--run-attempt", str(attempt), *extra])

    def upload(self, *extra: str, attempt: int = 1) -> str:
        """Uploads the source directory and returns the manifest digest the build job would report."""
        self.assertEqual(self.run_cli("upload", self.source, *extra, attempt=attempt), 0)
        uploaded, digest = self.outputs()[-2:]
        self.assertEqual(uploaded, "uploaded=true")
        self.server.requests.clear()
        return digest.removeprefix("manifest_sha256=")

    def outputs(self) -> list[str]:
        return self.output.read_text(encoding="utf-8").splitlines() if self.output.exists() else []

    def downloaded(self, directory: Path | None = None) -> dict[str, bytes]:
        directory = directory or self.target
        return {path.relative_to(directory).as_posix(): path.read_bytes()
                for path in directory.rglob("*") if path.is_file()}

    def manifest_key(self, attempt: int = 1) -> str:
        return f"777/{attempt}/portable/_manifest.json"

    def put_manifest(self, files: list[dict], **identity) -> None:
        self.server.objects[self.manifest_key()] = json.dumps({
            "schema": 1, "archive": "portable", "run_id": "777", "run_attempt": 1, **identity, "files": files,
        }).encode()

    def assert_nothing_staged(self) -> None:
        self.assertEqual([path.name for path in self.target.parent.glob(".archive-s3-*")], [])

    def test_round_trip_restores_every_file_and_writes_the_manifest_last(self) -> None:
        self.assertEqual(self.run_cli("upload", self.source, "--fallback-on-error"), 0)
        self.assertEqual(self.server.requests, [
            ("PUT", "777/1/portable/meta/binaries.json"),
            ("PUT", "777/1/portable/meta/deep/empty"),
            ("PUT", "777/1/portable/portable.tar.zst"),
            ("PUT", "777/1/portable/_manifest.json"),
        ])
        stored = self.server.objects[self.manifest_key()]
        self.assertEqual(json.loads(stored), {
            "schema": 1, "archive": "portable", "run_id": "777", "run_attempt": 1,
            "files": [{"path": path, "size": len(data), "sha256": hashlib.sha256(data).hexdigest()}
                      for path, data in sorted(self.files.items())],
        })
        digest = hashlib.sha256(stored).hexdigest()
        self.assertEqual(self.outputs(), ["uploaded=true", f"manifest_sha256={digest}"])

        self.assertEqual(self.run_cli("download", self.target, "--expected-manifest-sha256", digest), 0)
        self.assertEqual(self.downloaded(), self.files)
        self.assert_nothing_staged()
        self.assertEqual(self.outputs(), ["uploaded=true", f"manifest_sha256={digest}"])
        log = self.stderr.getvalue()
        self.assertRegex(log, r"uploaded 3 file\(s\), 3\.0 MiB in \d+\.\d s \(\d+\.\d MiB/s\) "
                              r"to s3://gents-nextest-archives/777/1/portable/")
        self.assertRegex(log, r"downloaded 3 file\(s\), 3\.0 MiB in \d+\.\d s \(\d+\.\d MiB/s\)")
        self.assertNotIn(SECRET_KEY, log)

    def test_a_file_larger_than_a_chunk_streams_in_chunks_both_ways(self) -> None:
        payload = random.Random(7).randbytes(200 * 1024)
        source = self.root / "chunked"
        write_files(source, {"big": payload})
        sent = []
        real_send = http.client.HTTPConnection.send

        def send(connection, data):
            sent.append(len(data))
            return real_send(connection, data)

        with mock.patch.object(archive_s3, "CHUNK", 64 * 1024), \
                mock.patch.object(http.client.HTTPConnection, "send", send):
            self.assertEqual(self.run_cli("upload", source), 0)
            self.assertEqual([size for size in sent if size >= 8192], [65536, 65536, 65536, 8192])
            self.assertEqual(self.server.objects["777/1/portable/big"], payload)
            self.assertEqual(self.run_cli("download", self.target), 0)
        self.assertEqual(self.downloaded(), {"big": payload})

    def test_download_reads_only_the_attempt_the_build_reported(self) -> None:
        first = self.upload(attempt=1)
        self.assertEqual(self.run_cli("download", self.target, attempt=2), 1)
        self.assertEqual(self.server.requests, [("GET", self.manifest_key(2))])
        self.assertFalse(self.target.exists())
        self.assertIn("HTTP 404", self.stderr.getvalue())

        (self.source / "portable.tar.zst").write_bytes(b"rebuilt")
        second = self.upload(attempt=2)
        self.assertNotEqual(first, second)
        self.assertEqual(self.run_cli("download", self.target, "--expected-manifest-sha256", first, attempt=1), 0)
        self.assertEqual(self.downloaded(), self.files)
        self.assertEqual(self.run_cli("download", self.target, "--expected-manifest-sha256", first, attempt=2), 1)
        self.assertEqual(self.downloaded(), self.files)
        self.assertEqual(self.run_cli("download", self.target, "--expected-manifest-sha256", second, attempt=2), 0)
        self.assertEqual(self.downloaded()["portable.tar.zst"], b"rebuilt")

    def test_a_manifest_that_is_not_the_one_the_build_reported_is_refused_before_any_file_is_read(self) -> None:
        digest = self.upload()
        self.assertEqual(self.run_cli("download", self.target, "--expected-manifest-sha256", "0" * 64), 1)
        self.assertEqual(self.server.requests, [("GET", self.manifest_key())])
        self.assertIn(f"has SHA-256 {digest}, the build reported {'0' * 64}", self.stderr.getvalue())

        self.server.requests.clear()
        self.server.objects["777/1/portable/portable.tar.zst"] = b"swapped"
        self.put_manifest([{"path": "portable.tar.zst", "size": 7, "sha256": hashlib.sha256(b"swapped").hexdigest()}])
        self.assertEqual(self.run_cli("download", self.target, "--expected-manifest-sha256", digest), 1)
        self.assertEqual(self.server.requests, [("GET", self.manifest_key())])
        self.assertFalse(self.target.exists())

    def test_an_expected_digest_that_is_not_64_lowercase_hex_digits_is_a_usage_error(self) -> None:
        self.upload()
        for value in ("", "abc", "A" * 64, "0" * 63, "0" * 65, "\uff10" * 64):
            with self.subTest(value=value), self.assertRaises(SystemExit) as raised:
                self.run_cli("download", self.target, "--expected-manifest-sha256", value)
            self.assertEqual(raised.exception.code, 2)
        self.assertEqual(self.server.requests, [])

    def test_a_manifest_for_another_run_or_with_a_bad_entry_is_refused_before_any_file_is_read(self) -> None:
        self.server.objects["777/1/portable/one"] = b"1"
        one = {"path": "one", "size": 1, "sha256": hashlib.sha256(b"1").hexdigest()}
        self.put_manifest([one])
        self.assertEqual(self.run_cli("download", self.target), 0)
        self.assertEqual(self.downloaded(), {"one": b"1"})
        refused = {
            "wrong run_id": ([one], {"run_id": "778"}),
            "numeric run_id": ([one], {"run_id": 777}),
            "wrong run_attempt": ([one], {"run_attempt": 2}),
            "bool run_attempt": ([one], {"run_attempt": True}),
            "missing run_attempt": ([one], {"run_attempt": None}),
            "bool schema": ([one], {"schema": True}),
            "wrong schema": ([one], {"schema": 2}),
            "wrong archive": ([one], {"archive": "other"}),
            "bool size": ([{**one, "size": True}], {}),
            "float size": ([{**one, "size": 1.0}], {}),
            "text size": ([{**one, "size": "1"}], {}),
            "negative size": ([{**one, "size": -1}], {}),
            "duplicate path": ([one, one], {}),
            "non-ASCII sha256": ([{**one, "sha256": "\uff10" * 64}], {}),
            "uppercase sha256": ([{**one, "sha256": one["sha256"].upper()}], {}),
            "short sha256": ([{**one, "sha256": one["sha256"][:-1]}], {}),
            "null sha256": ([{**one, "sha256": None}], {}),
            "no files": ([], {}),
            "entry that is not an object": (["one"], {}),
            "entry without a size": ([{"path": "one", "sha256": one["sha256"]}], {}),
        }
        target = self.root / "refused/target"
        for reason, (files, identity) in refused.items():
            with self.subTest(reason=reason):
                self.server.requests.clear()
                self.put_manifest(files, **identity)
                self.assertEqual(self.run_cli("download", target), 1)
                self.assertEqual(self.server.requests, [("GET", self.manifest_key())])
                self.assertFalse(target.exists())
        for body in (b"not json", b"\xff", b"{}", b"[]", b'{"schema": 1, "archive": "portable", "files": {}}'):
            with self.subTest(body=body):
                self.server.objects[self.manifest_key()] = body
                self.assertEqual(self.run_cli("download", target), 1)
                self.assertFalse(target.exists())
        self.assertNotIn("Traceback", self.stderr.getvalue())

    def test_a_manifest_naming_a_path_outside_the_directory_is_refused_before_any_fetch(self) -> None:
        for path in ("../escape", "/abs/path", "ok/../../escape"):
            with self.subTest(path=path):
                self.server.requests.clear()
                self.put_manifest([{"path": "fine", "size": 0, "sha256": EMPTY_SHA256},
                                   {"path": path, "size": 4, "sha256": hashlib.sha256(b"evil").hexdigest()}])
                self.assertEqual(self.run_cli("download", self.target), 1)
                self.assertEqual(self.server.requests, [("GET", self.manifest_key())])
                self.assertEqual(list(self.root.rglob("escape")), [])
                self.assertFalse(self.target.exists())
                self.assertIn(f"unsafe path: {path!r}", self.stderr.getvalue())

    def test_a_file_that_fails_verification_leaves_the_destination_untouched(self) -> None:
        self.upload()
        corrupt = bytearray(self.files["portable.tar.zst"])
        corrupt[1000] ^= 0xFF
        self.server.objects["777/1/portable/portable.tar.zst"] = bytes(corrupt)

        self.assertEqual(self.run_cli("download", self.target), 1)
        self.assertEqual(self.server.requests[-1], ("GET", "777/1/portable/portable.tar.zst"))
        self.assertFalse(self.target.exists())
        self.assert_nothing_staged()
        self.assertIn("portable.tar.zst does not match its manifest entry", self.stderr.getvalue())

        write_files(self.target, {"kept": b"not ours", "meta/binaries.json": b"an earlier archive"})
        self.assertEqual(self.run_cli("download", self.target), 1)
        self.assertEqual(self.downloaded(), {"kept": b"not ours", "meta/binaries.json": b"an earlier archive"})
        self.assert_nothing_staged()

        self.server.objects["777/1/portable/portable.tar.zst"] = self.files["portable.tar.zst"][:-1]
        self.assertEqual(self.run_cli("download", self.target), 1)
        self.assertEqual(self.downloaded(), {"kept": b"not ours", "meta/binaries.json": b"an earlier archive"})

        self.server.objects["777/1/portable/portable.tar.zst"] = self.files["portable.tar.zst"]
        self.assertEqual(self.run_cli("download", self.target), 0)
        self.assertEqual(self.downloaded(), {"kept": b"not ours", **self.files})
        self.assert_nothing_staged()

    def test_download_does_not_write_through_a_symlinked_destination(self) -> None:
        self.upload()
        elsewhere = self.root / "elsewhere"
        elsewhere.mkdir()
        self.target.parent.mkdir()
        self.target.symlink_to(elsewhere, target_is_directory=True)
        self.assertEqual(self.run_cli("download", self.target), 1)
        self.assertEqual(self.downloaded(elsewhere), {})

        self.target.unlink()
        self.target.mkdir()
        (self.target / "meta").symlink_to(elsewhere, target_is_directory=True)
        self.assertEqual(self.run_cli("download", self.target), 1)
        self.assertEqual(self.downloaded(elsewhere), {})
        self.assertEqual(sorted(path.name for path in self.target.iterdir()), ["meta"])
        self.assertEqual(self.stderr.getvalue().count("is a symlink"), 2)
        self.assert_nothing_staged()

    def test_upload_refuses_a_symlink_instead_of_leaving_it_out(self) -> None:
        for link, to in (("meta/link", self.source / "portable.tar.zst"), ("linked-directory", self.source / "meta")):
            with self.subTest(link=link):
                self.output.unlink(missing_ok=True)
                (self.source / link).symlink_to(to)
                self.assertEqual(self.run_cli("upload", self.source), 1)
                self.assertEqual(self.outputs(), [])
                self.assertEqual(self.run_cli("upload", self.source, "--fallback-on-error"), 0)
                self.assertEqual(self.outputs(), ["uploaded=false"])
                self.assertIn(f"{self.source / link} is a symlink", self.stderr.getvalue())
                (self.source / link).unlink()
        linked_root = self.root / "linked-source"
        linked_root.symlink_to(self.source, target_is_directory=True)
        self.output.unlink(missing_ok=True)
        self.assertEqual(self.run_cli("upload", linked_root), 1)
        self.assertEqual(self.outputs(), [])
        self.assertEqual(self.run_cli("upload", linked_root, "--fallback-on-error"), 0)
        self.assertEqual(self.outputs(), ["uploaded=false"])
        self.assertIn(f"{linked_root} is a symlink", self.stderr.getvalue())
        self.assertEqual(self.server.requests, [])

    def test_a_response_cut_short_of_its_content_length_is_retried(self) -> None:
        hundred = random.Random(100).randbytes(100)
        source = self.root / "hundred"
        write_files(source, {"hundred": hundred})
        self.assertEqual(self.run_cli("upload", source), 0)
        self.server.requests.clear()
        self.server.truncations = {"777/1/portable/hundred": [10]}
        self.assertEqual(self.run_cli("download", self.target), 0)
        self.assertEqual(self.server.requests, [("GET", self.manifest_key()),
                                                ("GET", "777/1/portable/hundred"),
                                                ("GET", "777/1/portable/hundred")])
        self.assertEqual(self.downloaded(), {"hundred": hundred})
        self.assertIn("GET 777/1/portable/hundred: truncated response: 10/100 bytes", self.stderr.getvalue())

        self.server.truncations = {self.manifest_key(): [5, 5, 5]}
        self.assertEqual(self.run_cli("download", self.root / "never/target"), 1)
        self.assertFalse((self.root / "never").exists())
        self.assertIn("(after 3 attempts)", self.stderr.getvalue())

    def test_transient_statuses_are_retried(self) -> None:
        self.server.failures = {"777/1/portable/portable.tar.zst": [503, 429],
                                self.manifest_key(): [408]}
        self.assertEqual(self.run_cli("upload", self.source), 0)
        self.assertEqual(self.server.requests.count(("PUT", "777/1/portable/portable.tar.zst")), 3)
        self.assertEqual(self.server.requests.count(("PUT", self.manifest_key())), 2)

        self.server.failures = {"777/1/portable/portable.tar.zst": [429, 500],
                                self.manifest_key(): [502]}
        self.assertEqual(self.run_cli("download", self.target), 0)
        self.assertEqual(self.downloaded(), self.files)

    def test_a_503_that_outlasts_the_retries_fails_or_falls_back(self) -> None:
        self.server.failures = {"777/1/portable/portable.tar.zst": [503] * 6}
        self.assertEqual(self.run_cli("upload", self.source), 1)
        self.assertEqual(self.outputs(), [])
        self.assertEqual(self.run_cli("upload", self.source, "--fallback-on-error"), 0)
        self.assertEqual(self.outputs(), ["uploaded=false"])
        self.assertNotIn(self.manifest_key(), self.server.objects)
        self.assertIn("HTTP 503", self.stderr.getvalue())
        self.assertIn("after 3 attempts", self.stderr.getvalue())

    def test_a_rejected_request_is_not_retried(self) -> None:
        with mock.patch.dict(os.environ, {"GENTS_ARCHIVE_S3_SECRET_KEY": "wrong-secret"}):
            self.assertEqual(self.run_cli("upload", self.source, "--fallback-on-error"), 0)
        self.assertEqual(len(self.server.requests), 1)
        self.assertEqual(self.outputs(), ["uploaded=false"])
        self.assertIn("HTTP 403", self.stderr.getvalue())
        self.assertNotIn("wrong-secret", self.stderr.getvalue())

    def test_a_put_rejected_before_its_body_was_read_reports_the_status_and_is_not_retried(self) -> None:
        bucket = archive_s3.Bucket(archive_s3.load_config())
        bucket.connection = ScriptedConnection(send_error=BrokenPipeError(32, "Broken pipe"),
                                               response=CannedResponse(403, b"<Code>AccessDenied</Code>"))
        with self.assertRaises(archive_s3.ArchiveError) as raised:
            bucket.put_file("777/1/portable/portable.tar.zst", self.source / "portable.tar.zst")
        self.assertEqual(str(raised.exception),
                         "PUT 777/1/portable/portable.tar.zst: HTTP 403 <Code>AccessDenied</Code>")
        self.assertEqual(bucket.connection.opened, 1)

        for response in (ConnectionResetError(54, "Connection reset by peer"), CannedResponse(200)):
            with self.subTest(response=response):
                bucket.connection = ScriptedConnection(send_error=BrokenPipeError(32, "Broken pipe"),
                                                       response=response)
                with self.assertRaises(archive_s3.ArchiveError) as raised:
                    bucket.put_bytes(self.manifest_key(), b"{}")
                self.assertIn("Broken pipe (after 3 attempts)", str(raised.exception))
                self.assertEqual(bucket.connection.opened, 3)

    def test_a_local_file_error_is_not_retried(self) -> None:
        bucket = archive_s3.Bucket(archive_s3.load_config())
        with self.assertRaises(archive_s3.ArchiveError) as raised:
            bucket.put_file("777/1/portable/absent", self.source / "absent")
        self.assertIn(f"cannot read {self.source / 'absent'}: No such file or directory", str(raised.exception))
        self.server.objects["777/1/portable/one"] = b"1"
        with self.assertRaises(archive_s3.ArchiveError) as raised:
            bucket.get_file("777/1/portable/one", self.root / "absent/one")
        self.assertIn(f"cannot write {self.root / 'absent/one'}", str(raised.exception))
        self.assertEqual(self.server.requests, [])

        self.upload()
        blocked = self.source / "portable.tar.zst" / "target"
        self.assertEqual(self.run_cli("download", blocked), 1)
        self.assertEqual(self.server.requests, [("GET", self.manifest_key())])
        self.assertIn(f"cannot write under {blocked.parent}", self.stderr.getvalue())
        self.assertNotIn("retrying", self.stderr.getvalue())

    def test_an_unreachable_endpoint_falls_back_on_upload_and_fails_the_download(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.assertEqual(self.run_cli("upload", self.source, "--fallback-on-error"), 0)
        self.assertEqual(self.outputs(), ["uploaded=false"])
        self.assertEqual(self.run_cli("upload", self.source), 1)
        self.assertEqual(self.run_cli("download", self.target), 1)
        self.assertEqual(self.outputs(), ["uploaded=false"])

    def test_a_malformed_endpoint_falls_back_on_upload_and_fails_the_download(self) -> None:
        for endpoint in ("http://[::1", "http://u:p@127.0.0.1:3900", "http://127.0.0.1:port", "ftp://127.0.0.1",
                         "http://garage..lan:3900"):
            with self.subTest(endpoint=endpoint), mock.patch.dict(os.environ, {"GENTS_ARCHIVE_S3_ENDPOINT": endpoint}):
                self.output.unlink(missing_ok=True)
                self.assertEqual(self.run_cli("upload", self.source, "--fallback-on-error"), 0)
                self.assertEqual(self.outputs(), ["uploaded=false"])
                self.assertEqual(self.run_cli("upload", self.source), 1)
                self.assertEqual(self.run_cli("download", self.target), 1)
                self.assertEqual(self.outputs(), ["uploaded=false"])
        self.assertEqual(self.stderr.getvalue().count("GENTS_ARCHIVE_S3_ENDPOINT is not"), 15)
        self.assertEqual(self.server.requests, [])

    def test_missing_credentials_send_the_upload_to_artifacts_and_fail_the_download(self) -> None:
        for unset in ("ENDPOINT", "ACCESS_KEY", "SECRET_KEY"):
            with self.subTest(unset=unset), mock.patch.dict(os.environ, {f"GENTS_ARCHIVE_S3_{unset}": ""}):
                self.output.unlink(missing_ok=True)
                self.assertEqual(self.run_cli("upload", self.source), 0)
                self.assertEqual(self.outputs(), ["uploaded=false"])
                self.assertEqual(self.run_cli("download", self.target), 1)
                self.assertEqual(self.outputs(), ["uploaded=false"])
                self.assertIn(f"GENTS_ARCHIVE_S3_{unset} unset", self.stderr.getvalue())
        self.assertEqual(self.server.requests, [])
        self.assertFalse(self.target.exists())

    def test_an_empty_or_absent_directory_fails_the_upload(self) -> None:
        empty = self.root / "empty"
        (empty / "only-a-directory").mkdir(parents=True)
        for directory in (empty, self.root / "absent"):
            self.assertEqual(self.run_cli("upload", directory, "--fallback-on-error"), 1)
        self.assertEqual(self.server.requests, [])
        self.assertEqual(self.outputs(), [])

    def test_without_github_output_nothing_is_written(self) -> None:
        with mock.patch.dict(os.environ, {"GITHUB_OUTPUT": ""}):
            self.assertEqual(self.run_cli("upload", self.source), 0)
        self.assertFalse(self.output.exists())


class WorkflowWiring(unittest.TestCase):
    ARCHIVE = ('--dir "${{ runner.temp }}/gents-tests" --archive "${{ matrix.archive }}" '
               '--run-id "${{ github.run_id }}" ')

    def steps(self, job: str) -> tuple[str, str, str]:
        steps = workflow_steps(workflow_jobs(CI)[job])
        s3 = next(index for index, step in enumerate(steps) if "archive_s3.py" in step)
        self.assertIn("name: gents-tests-${{ matrix.archive }}\n", steps[s3 + 1])
        self.assertIn("path: ${{ runner.temp }}/gents-tests\n", steps[s3 + 1])
        return steps[s3], steps[s3 + 1], steps[s3 + 2]

    def test_build_uploads_to_s3_first_and_to_artifacts_only_when_that_did_not_happen(self) -> None:
        s3, artifact, _ = self.steps("build")
        self.assertIn("id: s3-archive-upload\n", s3)
        self.assertIn("if: ${{ !matrix.run }}\n", s3)
        self.assertTrue(" ".join(s3.split()).endswith(
            f"run: >- python3 scripts/ci/archive_s3.py upload {self.ARCHIVE}"
            '--run-attempt "${{ github.run_attempt }}" --fallback-on-error'))
        self.assertIn("uses: actions/upload-artifact@v7\n", artifact)
        self.assertIn("if: ${{ !matrix.run && steps.s3-archive-upload.outputs.uploaded != 'true' }}\n", artifact)

    def test_build_reports_where_its_archive_went_and_what_it_was(self) -> None:
        self.assertIn(
            "    outputs:\n"
            "      archive_backend: ${{ steps.s3-archive-upload.outputs.uploaded == 'true' && 's3' || 'artifact' }}\n"
            "      archive_attempt: ${{ github.run_attempt }}\n"
            "      archive_manifest_sha256: ${{ steps.s3-archive-upload.outputs.manifest_sha256 }}\n"
            "    strategy:\n",
            workflow_jobs(CI)["build"])

    def test_shard_downloads_from_the_one_place_and_attempt_the_build_reported(self) -> None:
        job = workflow_jobs(CI)["shard"]
        self.assertIn("    needs: [plan, lean-contract, build]\n", job)
        s3, artifact, run = self.steps("shard")
        self.assertIn("id: s3-archive-download\n", s3)
        self.assertIn("if: ${{ needs.build.outputs.archive_backend == 's3' }}\n", s3)
        self.assertTrue(" ".join(s3.split()).endswith(
            f"run: >- python3 scripts/ci/archive_s3.py download {self.ARCHIVE}"
            '--run-attempt "${{ needs.build.outputs.archive_attempt }}" '
            '--expected-manifest-sha256 "${{ needs.build.outputs.archive_manifest_sha256 }}"'))
        self.assertIn("uses: actions/download-artifact@v7\n", artifact)
        self.assertIn("if: ${{ needs.build.outputs.archive_backend != 's3' }}\n", artifact)
        self.assertIn('make gate-run JOB="shard:', run)
        self.assertNotIn("github.run_attempt }}\"", s3)

    def test_slices_exist_only_beside_a_single_archive_build_so_its_outputs_are_unambiguous(self) -> None:
        sliced = 0
        for count in range(1, 9):
            for files, options in (((), {"everything": True}),
                                   (("crates/gents-store/src/graphql.rs",), {"tier": "ready"}),
                                   (("crates/gents-store/src/graphql.rs",), {"tier": "draft"})):
                with self.subTest(count=count, files=files, options=options):
                    selection = sharded(count, *files, **options)
                    if selection["shards"]:
                        sliced += 1
                        self.assertEqual([entry["run"] for entry in selection["archives"]], [False])
                    else:
                        self.assertTrue(all(entry["run"] for entry in selection["archives"]))
        self.assertGreater(sliced, 0)

    def test_no_other_step_moves_the_test_archive(self) -> None:
        self.assertEqual(CI.count("archive_s3.py"), 2)
        self.assertEqual(CI.count("name: gents-tests-"), 2)
        self.assertEqual(CI.count("needs.build.outputs."), 4)

    def test_the_selftest_target_runs_these_tests(self) -> None:
        self.assertIn("\tpython3 scripts/ci/test_archive_s3.py\n",
                      (REPO_ROOT / "Makefile").read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()

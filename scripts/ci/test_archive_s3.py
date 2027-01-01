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
        elif not self.path.startswith(f"/{BUCKET}/"):
            self.reply(404, b"<Error><Code>NoSuchBucket</Code><Message>Bucket not found</Message></Error>")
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


class S3Fixture(CapturedLog):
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

    def outputs(self) -> list[str]:
        return self.output.read_text(encoding="utf-8").splitlines() if self.output.exists() else []

    def downloaded(self, directory: Path | None = None) -> dict[str, bytes]:
        directory = directory or self.target
        return {path.relative_to(directory).as_posix(): path.read_bytes()
                for path in directory.rglob("*") if path.is_file()}

    def assert_nothing_staged(self) -> None:
        self.assertEqual([path.name for path in self.target.parent.glob(".archive-s3-*")], [])


class Transfer(S3Fixture):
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

    def manifest_key(self, attempt: int = 1) -> str:
        return f"777/{attempt}/portable/_manifest.json"

    def put_manifest(self, files: list[dict], **identity) -> None:
        self.server.objects[self.manifest_key()] = json.dumps({
            "schema": 1, "archive": "portable", "run_id": "777", "run_attempt": 1, **identity, "files": files,
        }).encode()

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

    def test_download_does_not_stage_through_a_symlinked_parent(self) -> None:
        self.upload()
        elsewhere = self.root / "elsewhere"
        elsewhere.mkdir()
        self.target.parent.symlink_to(elsewhere, target_is_directory=True)
        self.assertEqual(self.run_cli("download", self.target), 1)
        self.assertEqual(list(elsewhere.iterdir()), [])
        self.assertEqual(self.server.requests, [("GET", self.manifest_key())])
        self.assertIn(f"{self.target.parent} is a symlink", self.stderr.getvalue())

    def test_a_manifest_with_a_member_or_entry_member_beyond_the_archive_s_own_is_refused(self) -> None:
        self.server.objects["777/1/portable/one"] = b"1"
        one = {"path": "one", "size": 1, "sha256": hashlib.sha256(b"1").hexdigest()}
        refused = {
            "also a cache key": ([one], {"key": "lean-contract-v1-" + "ab" * 32}),
            "unknown member": ([one], {"note": "x"}),
            "entry naming its object": ([{**one, "object": "one"}], {}),
            "entry with an unknown member": ([{**one, "mode": 0o755}], {}),
        }
        for reason, (files, extra) in refused.items():
            with self.subTest(reason=reason):
                self.server.requests.clear()
                self.put_manifest(files, **extra)
                self.assertEqual(self.run_cli("download", self.target), 1)
                self.assertEqual(self.server.requests, [("GET", self.manifest_key())])
                self.assertFalse(self.target.exists())
        self.assertEqual(self.stderr.getvalue().count("exactly the members"), len(refused))

    def test_a_bucket_the_endpoint_does_not_hold_fails_the_transfer_without_a_retry(self) -> None:
        with mock.patch.dict(os.environ, {"GENTS_ARCHIVE_S3_BUCKET": "absent-bucket"}):
            self.assertEqual(self.run_cli("upload", self.source), 1)
            self.assertEqual(self.run_cli("download", self.target), 1)
        self.assertEqual(len(self.server.requests), 2)
        self.assertEqual(self.stderr.getvalue().count("HTTP 404 <Error><Code>NoSuchBucket</Code>"), 2)

    def test_the_timeout_flag_bounds_every_connection_and_defaults_to_a_minute(self) -> None:
        self.upload()
        cache = ("--dir", str(self.target), "--key", "lean-contract-v1-" + "ab" * 32)
        commands = {
            "upload": ("upload", "--dir", str(self.source), "--archive", "portable", "--run-id", "777",
                       "--run-attempt", "2"),
            "download": ("download", "--dir", str(self.target), "--archive", "portable", "--run-id", "777",
                         "--run-attempt", "1"),
            "cache-save": ("cache-save", "--dir", str(self.source), "--key", "lean-contract-v1-" + "ab" * 32),
            "cache-restore": ("cache-restore", *cache),
        }
        real = http.client.HTTPConnection
        for command, argv in commands.items():
            for extra, expected in (((), 60), (("--timeout", "10"), 10), (("--timeout", "0.5"), 0.5)):
                with self.subTest(command=command, extra=extra), \
                        mock.patch.object(http.client, "HTTPConnection", wraps=real) as opened:
                    self.assertEqual(archive_s3.main([*argv, *extra]), 0)
                    self.assertGreater(opened.call_count, 0)
                    self.assertEqual({call.kwargs["timeout"] for call in opened.call_args_list}, {expected})
            for bad in ("0", "-1", "inf", "nan", "soon"):
                with self.subTest(command=command, bad=bad), self.assertRaises(SystemExit) as raised:
                    archive_s3.main([*argv, "--timeout", bad])
                self.assertEqual(raised.exception.code, 2)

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


class Cache(S3Fixture):
    KEY = "lean-contract-v1-" + "ab" * 32
    BASE = f"lean-cache/{KEY}/"
    KEPT = {"kept": b"not ours", "meta/binaries.json": b"an earlier snapshot"}

    def run_cli(self, command: str, directory: Path, *extra: str, key: str = KEY) -> int:
        return archive_s3.main([command, "--dir", str(directory), "--key", key, *extra])

    def save(self) -> None:
        self.assertEqual(self.run_cli("cache-save", self.source), 0)
        self.assertEqual(self.outputs()[0], "saved=true")
        self.output.unlink()
        self.server.requests.clear()

    def manifest(self) -> dict:
        return json.loads(self.server.objects[self.BASE + "_manifest.json"])

    def stored(self, relative: str) -> str:
        """The key of the object the saved manifest names for a file."""
        (entry,) = (entry for entry in self.manifest()["files"] if entry["path"] == relative)
        return self.BASE + entry["object"]

    def put_manifest(self, files: list[dict], **members) -> None:
        self.server.objects[self.BASE + "_manifest.json"] = json.dumps(
            {"schema": 1, "key": self.KEY, **members, "files": files}).encode()

    def assert_not_restored(self, *extra: str, status: int = 0, key: str = KEY) -> None:
        """The restore reports no hit, or fails without reporting, and leaves the destination as it was."""
        self.output.unlink(missing_ok=True)
        write_files(self.target, self.KEPT)
        self.assertEqual(self.run_cli("cache-restore", self.target, *extra, key=key), status)
        self.assertEqual(self.outputs(), [] if status else ["cache-hit=false"])
        self.assertEqual(self.downloaded(), self.KEPT)
        self.assert_nothing_staged()

    def test_round_trip_restores_every_file_under_a_manifest_that_repeats_the_key(self) -> None:
        self.assertEqual(self.run_cli("cache-save", self.source), 0)
        puts = [key for method, key in self.server.requests if method == "PUT"]
        self.assertEqual(puts[-1], self.BASE + "_manifest.json")
        manifest_bytes = self.server.objects[self.BASE + "_manifest.json"]
        manifest = json.loads(manifest_bytes)
        self.assertEqual(set(manifest), {"schema", "key", "files"})
        self.assertEqual((manifest["schema"], manifest["key"]), (1, self.KEY))
        self.assertEqual({entry["path"]: (entry["size"], entry["sha256"]) for entry in manifest["files"]},
                         {relative: (len(data), hashlib.sha256(data).hexdigest())
                          for relative, data in self.files.items()})
        (generation,) = {entry["object"].removesuffix("/" + entry["path"]) for entry in manifest["files"]}
        self.assertRegex(generation, r"\A[0-9a-f]{16}\Z")
        self.assertEqual(sorted(puts[:-1]), sorted(f"{self.BASE}{generation}/{relative}" for relative in self.files))
        self.assertEqual(self.outputs(),
                         ["saved=true", f"manifest_sha256={hashlib.sha256(manifest_bytes).hexdigest()}"])

        self.output.unlink()
        self.assertEqual(self.run_cli("cache-restore", self.target), 0)
        self.assertEqual(self.outputs(), ["cache-hit=true"])
        self.assertEqual(self.downloaded(), self.files)
        self.assert_nothing_staged()

    def test_concurrent_saves_of_one_key_keep_their_files_apart_and_the_last_manifest_wins_whole(self) -> None:
        first_files = self.files
        self.save()
        first_manifest = self.server.objects[self.BASE + "_manifest.json"]
        first_objects = {self.stored(relative): data for relative, data in first_files.items()}

        second_files = {relative: data + b" from the second writer" for relative, data in first_files.items()}
        write_files(self.source, second_files)
        self.save()
        second_manifest = self.server.objects[self.BASE + "_manifest.json"]
        second_objects = {self.stored(relative): data for relative, data in second_files.items()}

        self.assertEqual(set(first_objects) & set(second_objects), set())
        for key, data in {**first_objects, **second_objects}.items():
            self.assertEqual(self.server.objects[key], data, key)

        # Whichever writer's manifest lands last, a restore reads that writer's files and no other's.
        for manifest, files in ((second_manifest, second_files), (first_manifest, first_files)):
            with self.subTest(last=hashlib.sha256(manifest).hexdigest()):
                self.server.objects[self.BASE + "_manifest.json"] = manifest
                target = self.root / hashlib.sha256(manifest).hexdigest() / "target"
                self.assertEqual(self.run_cli("cache-restore", target), 0)
                self.assertEqual(self.downloaded(target), files)
        self.assertEqual(self.outputs(), ["cache-hit=true", "cache-hit=true"])

    def test_a_manifest_must_store_each_file_under_a_generation_of_its_own_save(self) -> None:
        self.save()
        entries = self.manifest()["files"]
        one = entries[0]
        self.server.objects[self.BASE + one["path"]] = self.files[one["path"]]
        without = {member: value for member, value in one.items() if member != "object"}
        refused = {
            "no object": without,
            "object at the base": {**without, "object": one["path"]},
            "object of another file": {**without, "object": entries[1]["object"]},
            "object outside the prefix": {**without, "object": "../" + one["object"]},
            "generation that is not 16 hex digits": {**without, "object": "A" * 16 + "/" + one["path"]},
            "object that is not text": {**without, "object": 7},
            "unknown member": {**one, "mode": 0o755},
        }
        for reason, entry in refused.items():
            with self.subTest(reason=reason):
                self.put_manifest([entry])
                self.server.requests.clear()
                self.assert_not_restored("--fallback-on-error")
                self.assertEqual(self.server.requests, [("GET", self.BASE + "_manifest.json")])
                self.assert_not_restored(status=1)
        self.assertNotIn("Traceback", self.stderr.getvalue())

    def test_a_manifest_must_store_all_its_files_under_one_generation(self) -> None:
        self.save()
        first, *rest = self.manifest()["files"]
        self.assertTrue(rest)
        saved = first["object"].partition("/")[0]
        other = next(generation for generation in ("0" * 16, "1" * 16) if generation != saved)
        self.put_manifest([{**first, "object": f"{other}/{first['path']}"}, *rest])
        self.server.requests.clear()
        self.assert_not_restored("--fallback-on-error")
        self.assertEqual(self.server.requests, [("GET", self.BASE + "_manifest.json")])
        self.assert_not_restored(status=1)
        self.assertIn(f"under the generations {sorted([other, saved])}, not under one", self.stderr.getvalue())
        self.assertNotIn("Traceback", self.stderr.getvalue())

        self.put_manifest([{**entry, "object": f"{other}/{entry['path']}"} for entry in [first, *rest]])
        for entry in [first, *rest]:
            self.server.objects[f"{self.BASE}{other}/{entry['path']}"] = self.files[entry["path"]]
        self.assertEqual(self.run_cli("cache-restore", self.target), 0)

    def test_a_bucket_the_endpoint_does_not_hold_is_an_error_not_a_miss(self) -> None:
        with mock.patch.dict(os.environ, {"GENTS_ARCHIVE_S3_BUCKET": "absent-bucket"}):
            self.assert_not_restored(status=1)
            self.assert_not_restored("--fallback-on-error")
            self.assertEqual(self.run_cli("cache-save", self.source), 1)
            self.assertEqual(self.run_cli("cache-save", self.source, "--fallback-on-error"), 0)
        self.assertEqual(self.outputs(), ["cache-hit=false", "saved=false"])
        log = self.stderr.getvalue()
        self.assertEqual(log.count("cache-restore failed: GET lean-cache/"), 2)
        self.assertEqual(log.count("<Code>NoSuchBucket</Code>"), 4)
        self.assertNotIn("cache miss", log)
        self.assertNotIn("retrying", log)

    def test_a_key_the_cache_does_not_hold_is_a_miss_with_or_without_the_fallback(self) -> None:
        for extra in ((), ("--fallback-on-error",)):
            with self.subTest(extra=extra):
                self.server.requests.clear()
                self.assert_not_restored(*extra)
                self.assertEqual(self.server.requests, [("GET", self.BASE + "_manifest.json")])
        self.assertIn("cache miss", self.stderr.getvalue())
        self.assertNotIn("cache-restore failed", self.stderr.getvalue())

    def test_a_payload_that_fails_verification_is_no_hit_and_leaves_the_destination_untouched(self) -> None:
        self.save()
        intact = self.files["portable.tar.zst"]
        corrupt = bytearray(intact)
        corrupt[1000] ^= 0xFF
        for damaged in (bytes(corrupt), intact[:-1]):
            with self.subTest(size=len(damaged)):
                self.server.objects[self.stored("portable.tar.zst")] = damaged
                self.assert_not_restored("--fallback-on-error")
                self.assert_not_restored(status=1)
        self.assertIn("portable.tar.zst does not match its manifest entry", self.stderr.getvalue())

        self.server.objects[self.stored("portable.tar.zst")] = intact
        self.assertEqual(self.run_cli("cache-restore", self.target), 0)
        self.assertEqual(self.downloaded(), {"kept": b"not ours", **self.files})

    def test_a_manifest_without_one_of_its_files_is_an_error_not_a_miss(self) -> None:
        self.save()
        del self.server.objects[self.stored("meta/binaries.json")]
        self.assert_not_restored("--fallback-on-error")
        self.assert_not_restored(status=1)
        self.assertIn("HTTP 404", self.stderr.getvalue())
        self.assertNotIn("cache miss", self.stderr.getvalue())

    def test_a_manifest_for_another_key_is_refused_before_any_file_is_read(self) -> None:
        alias = self.KEY.replace("-v1-", "/v1/")
        self.assertEqual(archive_s3.cache_place(alias).base, archive_s3.cache_place(alias.replace("/", "_")).base)
        self.assertEqual(self.run_cli("cache-save", self.source, key=alias), 0)
        manifest_key = archive_s3.cache_place(alias).base + "_manifest.json"
        entries = json.loads(self.server.objects[manifest_key])["files"]
        for wrong in ({"key": alias.replace("/", "_")}, {"key": None}, {"key": 1}, {"schema": 2, "key": alias},
                      {"archive": "portable", "run_id": "777", "run_attempt": 1}):
            with self.subTest(wrong=wrong):
                self.server.objects[manifest_key] = json.dumps({"schema": 1, **wrong, "files": entries}).encode()
                self.server.requests.clear()
                self.assert_not_restored("--fallback-on-error", key=alias)
                self.assertEqual(self.server.requests, [("GET", manifest_key)])
                self.assert_not_restored(status=1, key=alias)
        self.assertNotIn("Traceback", self.stderr.getvalue())

    def test_a_cache_manifest_does_not_pass_for_a_run_archive_or_the_reverse(self) -> None:
        self.save()
        cached = self.manifest()
        archive = {"archive": "portable", "run_id": "777", "run_attempt": 1}
        plain = [{member: value for member, value in entry.items() if member != "object"}
                 for entry in cached["files"]]
        for relative, data in self.files.items():
            self.server.objects["777/1/portable/" + relative] = data
        target = self.root / "archive/target"
        download = ["download", "--dir", str(target), "--archive", "portable", "--run-id", "777",
                    "--run-attempt", "1"]
        for reason, manifest in {
            "a cache manifest": cached,
            "both identities, cache entries": {**cached, **archive},
            "both identities, archive entries": {**cached, **archive, "files": plain},
        }.items():
            with self.subTest(read_as="archive", reason=reason):
                self.server.objects["777/1/portable/_manifest.json"] = json.dumps(manifest).encode()
                self.assertEqual(archive_s3.main(download), 1)
                self.assertFalse(target.exists())
        archived = {"schema": 1, **archive, "files": plain}
        self.server.objects["777/1/portable/_manifest.json"] = json.dumps(archived).encode()
        self.assertEqual(archive_s3.main(download), 0)
        self.assertEqual(self.downloaded(target), self.files)

        for reason, manifest in {
            "an archive manifest": archived,
            "both identities, cache entries": {**cached, **archive},
            "both identities, archive entries": {**cached, **archive, "files": plain},
        }.items():
            with self.subTest(read_as="cache", reason=reason):
                self.server.objects[self.BASE + "_manifest.json"] = json.dumps(manifest).encode()
                self.assert_not_restored("--fallback-on-error")
                self.assert_not_restored(status=1)
        self.assertIn("exactly the members ['files', 'key', 'schema']", self.stderr.getvalue())

    def test_without_s3_settings_nothing_is_saved_or_restored_and_no_request_is_made(self) -> None:
        for unset in ("ENDPOINT", "ACCESS_KEY", "SECRET_KEY"):
            with self.subTest(unset=unset), mock.patch.dict(os.environ, {f"GENTS_ARCHIVE_S3_{unset}": ""}):
                self.output.unlink(missing_ok=True)
                self.assertEqual(self.run_cli("cache-save", self.source), 0)
                self.assertEqual(self.outputs(), ["saved=false"])
                self.assert_not_restored()
        self.assertEqual(self.server.requests, [])

    def test_a_save_that_fails_reports_nothing_saved_only_under_the_fallback(self) -> None:
        self.server.failures[self.BASE + "_manifest.json"] = [503] * 6
        self.assertEqual(self.run_cli("cache-save", self.source), 1)
        self.assertEqual(self.outputs(), [])
        self.assertEqual(self.run_cli("cache-save", self.source, "--fallback-on-error"), 0)
        self.assertEqual(self.outputs(), ["saved=false"])
        self.assertIn("cache-save failed", self.stderr.getvalue())
        self.assert_not_restored()

    def test_a_restore_the_cache_cannot_answer_is_no_hit_only_under_the_fallback(self) -> None:
        self.save()
        self.server.failures[self.BASE + "_manifest.json"] = [503] * 6
        self.assert_not_restored(status=1)
        self.assert_not_restored("--fallback-on-error")
        self.assertIn("cache-restore failed", self.stderr.getvalue())

    def test_symlinks_and_empty_directories_keep_their_archive_refusals(self) -> None:
        empty = self.root / "empty"
        empty.mkdir()
        self.assertEqual(self.run_cli("cache-save", empty, "--fallback-on-error"), 1)
        (self.source / "link").symlink_to(self.source / "meta/binaries.json")
        self.assertEqual(self.run_cli("cache-save", self.source), 1)
        self.assertEqual(self.server.requests, [])
        self.assertEqual(self.outputs(), [])

        (self.source / "link").unlink()
        self.save()
        elsewhere = self.root / "elsewhere"
        elsewhere.mkdir()
        self.target.parent.mkdir(parents=True)
        self.target.symlink_to(elsewhere, target_is_directory=True)
        self.assertEqual(self.run_cli("cache-restore", self.target, "--fallback-on-error"), 0)
        self.assertEqual(self.outputs(), ["cache-hit=false"])
        self.assertEqual(list(elsewhere.iterdir()), [])

    def test_a_key_that_cannot_name_a_prefix_is_refused_without_a_request(self) -> None:
        self.assertEqual(self.run_cli("cache-save", self.source, key=".."), 1)
        self.assertEqual(self.run_cli("cache-restore", self.target, key=".."), 1)
        self.assertEqual(self.run_cli("cache-restore", self.target, "--fallback-on-error", key=".."), 0)
        self.assertEqual(self.outputs(), ["cache-hit=false"])
        self.assertEqual(self.server.requests, [])
        self.assertNotIn("Traceback", self.stderr.getvalue())


class LeanCacheWiring(unittest.TestCase):
    HASH = "${{ needs.plan.outputs.lean_sources_hash }}"
    HASHED = "needs.plan.outputs.lean_sources_hash != ''"
    TRUSTED = ("(github.event_name == 'merge_group' || github.event_name == 'schedule' || "
               "github.event_name == 'workflow_dispatch')")
    NO_ARTIFACT = "steps.download-lean-contract.outcome != 'success'"
    S3_HIT = "steps.lean-contract-s3-cache.outputs.cache-hit == 'true'"
    NO_VERIFIED_S3 = "steps.lean-contract-s3-verified.outputs.verified != 'true'"
    VERIFY = (r"if python3 scripts/ci/gate\.py contract-fresh --prebuilt; then "
              r'echo "verified=true" >> "\$\{GITHUB_OUTPUT\}" '
              r"else rm -rf \.gate/lean-contract "
              r'echo "verified=false" >> "\$\{GITHUB_OUTPUT\}" fi\Z')
    SNAPSHOT = ("hashFiles('.gate/lean-contract/contracts.snapshot') != ''",
                "hashFiles('.gate/lean-contract/sources_hash.txt') != ''")

    def steps(self, job: str) -> list[str]:
        """The job's steps on one line each, an aliased step read as the step it names."""
        anchored = {}
        for step in workflow_steps(CI):
            named = re.match(r"&(\S+)\s+(.*)", step, flags=re.S)
            if named:
                anchored["*" + named.group(1)] = named.group(2)
        steps = []
        for step in workflow_steps(workflow_jobs(CI)[job]):
            step = anchored.get(step.strip(), re.sub(r"\A&\S+\s+", "", step))
            steps.append(" ".join(line.strip() for line in step.splitlines() if not line.lstrip().startswith("#")))
        return [" ".join(step.split()) for step in steps]

    def index(self, steps: list[str], marker: str) -> int:
        found = [index for index, step in enumerate(steps) if marker in step]
        self.assertEqual(len(found), 1, marker)
        return found[0]

    def terms(self, step: str) -> set[str]:
        """The conditions a step needs all of."""
        return set(re.search(r" if: (?:>- )?(.*?) (?:continue-on-error|run|uses|with):", step).group(1).split(" && "))

    def assert_cache_command(self, step: str, command: str, directory: str) -> None:
        self.assertTrue(step.endswith(
            f'run: >- python3 scripts/ci/archive_s3.py {command} --dir .gate/{directory} '
            f'--key "{directory}-v1-{self.HASH}" --timeout 10 --fallback-on-error'), step)

    def test_the_s3_keys_are_the_actions_cache_keys_and_no_cache_step_can_stall_or_fail_its_job(self) -> None:
        for directory in ("lean-contract", "lean-proofs"):
            self.assertIn(f"path: .gate/{directory}\n          key: {directory}-v1-{self.HASH}\n", CI)
        commands = []
        for job in workflow_jobs(CI):
            for step in self.steps(job):
                found = re.search(r"archive_s3\.py (cache-\S+) --dir \.gate/(\S+) ", step)
                if found:
                    commands.append(found.groups())
                    self.assert_cache_command(step, *found.groups())
        self.assertEqual(sorted(commands), [
            ("cache-restore", "lean-contract"), ("cache-restore", "lean-contract"), ("cache-restore", "lean-contract"),
            ("cache-restore", "lean-contract"), ("cache-restore", "lean-contract"), ("cache-restore", "lean-proofs"),
            ("cache-save", "lean-contract"), ("cache-save", "lean-contract"), ("cache-save", "lean-contract"),
            ("cache-save", "lean-proofs"),
        ])

    def test_every_s3_save_is_limited_to_merge_queue_scheduled_and_dispatched_runs(self) -> None:
        saves = 0
        for job in workflow_jobs(CI):
            for step in self.steps(job):
                if "archive_s3.py cache-save" in step:
                    saves += 1
                    with self.subTest(job=job):
                        terms = self.terms(step)
                        self.assertIn(self.TRUSTED, terms)
                        self.assertIn("success()", terms)
                        self.assertIn(self.HASHED, terms)
                        self.assertNotIn("pull_request", step)
        self.assertEqual(saves, 4)

    def test_lean_contract_verifies_an_s3_hit_before_it_stands_in_for_the_actions_cache(self) -> None:
        steps = self.steps("lean-contract")
        s3 = self.index(steps, "archive_s3.py cache-restore")
        verify = self.index(steps, "id: lean-contract-s3-verified")
        cache = self.index(steps, "uses: actions/cache/restore@")
        prebuilt = self.index(steps, "id: lean-contract-prebuilt")
        toolchains = self.index(steps, "uses: ./.github/actions/rust-runner")
        build = self.index(steps, "make gate-run JOB=lean-contract")
        save = self.index(steps, "archive_s3.py cache-save")
        cache_save = self.index(steps, "uses: actions/cache/save@")
        self.assertEqual([s3, verify, cache, prebuilt, toolchains, build],
                         sorted([s3, verify, cache, prebuilt, toolchains, build]))
        self.assertLess(build, save)
        self.assertLess(build, cache_save)

        verified = "steps.lean-contract-s3-verified.outputs.verified"
        self.assertIn("id: lean-contract-s3-cache ", steps[s3])
        self.assertEqual(self.terms(steps[s3]), {self.HASHED})
        self.assert_cache_command(steps[s3], "cache-restore", "lean-contract")
        self.assertEqual(self.terms(steps[verify]), {self.S3_HIT})
        self.assertRegex(steps[verify], self.VERIFY)
        self.assertEqual(self.terms(steps[cache]), {self.HASHED, f"{verified} != 'true'"})
        self.assertEqual(self.terms(steps[prebuilt]), {"steps.lean-contract-cache.outputs.cache-hit == 'true'"})
        self.assertEqual(self.terms(steps[toolchains]),
                         {f"{verified} != 'true'", "steps.lean-contract-prebuilt.outputs.verified != 'true'"})
        self.assertEqual(self.terms(steps[save]),
                         {"success()", self.HASHED, self.TRUSTED, f"{verified} != 'true'", *self.SNAPSHOT})
        self.assert_cache_command(steps[save], "cache-save", "lean-contract")
        self.assertEqual(self.terms(steps[cache_save]),
                         {"success()", self.HASHED, f"{verified} != 'true'",
                          "steps.lean-contract-cache.outputs.cache-hit != 'true'", *self.SNAPSHOT})
        self.assertNotIn(" if: ", steps[self.index(steps, "uses: actions/upload-artifact@v7")])

    def test_contract_checks_an_s3_hit_is_a_validated_snapshot_before_it_stands_in_for_the_actions_cache(self) -> None:
        steps = self.steps("contract")
        s3 = self.index(steps, "archive_s3.py cache-restore")
        check = self.index(steps, "id: lean-proofs-s3-valid")
        cache = self.index(steps, "uses: actions/cache/restore@")
        run = self.index(steps, "make gate-run JOB=contract")
        save = self.index(steps, "archive_s3.py cache-save")
        cache_save = self.index(steps, "uses: actions/cache/save@")
        self.assertEqual([s3, check, cache, run], sorted([s3, check, cache, run]))
        self.assertLess(run, save)
        self.assertLess(run, cache_save)

        valid = "steps.lean-proofs-s3-valid.outputs.valid"
        marked = "hashFiles('.gate/lean-proofs/validated.json') != ''"
        self.assertIn("id: lean-proofs-s3-cache ", steps[s3])
        self.assertEqual(self.terms(steps[s3]), {self.HASHED})
        self.assert_cache_command(steps[s3], "cache-restore", "lean-proofs")
        self.assertEqual(self.terms(steps[check]), {"steps.lean-proofs-s3-cache.outputs.cache-hit == 'true'"})
        self.assertRegex(steps[check],
                         r"if python3 scripts/ci/gate\.py contract-fresh --validated; then "
                         r'echo "valid=true" >> "\$\{GITHUB_OUTPUT\}" '
                         r"else rm -rf \.gate/lean-proofs "
                         r'echo "valid=false" >> "\$\{GITHUB_OUTPUT\}" fi\Z')
        self.assertEqual(self.terms(steps[cache]), {self.HASHED, f"{valid} != 'true'"})
        self.assertEqual(self.terms(steps[save]),
                         {"success()", self.HASHED, self.TRUSTED, f"{valid} != 'true'", marked})
        self.assert_cache_command(steps[save], "cache-save", "lean-proofs")
        self.assertEqual(self.terms(steps[cache_save]),
                         {"success()", self.HASHED, f"{valid} != 'true'",
                          "steps.lean-proofs-cache.outputs.cache-hit != 'true'", marked})

    def test_downstream_jobs_read_the_run_s_own_artifact_then_a_verified_s3_hit_then_the_actions_cache(self) -> None:
        needed = {"test": set(), "shard": set(), "build": {"matrix.run"}, "vera": {"matrix.run"}}
        for job, only in needed.items():
            with self.subTest(job=job):
                steps = self.steps(job)
                artifact = self.index(steps, "name: lean-contract-snapshot")
                s3 = self.index(steps, "archive_s3.py cache-restore")
                verify = self.index(steps, "id: lean-contract-s3-verified")
                cache = self.index(steps, "uses: actions/cache/restore@")
                self.assertEqual((s3, verify, cache), (artifact + 1, artifact + 2, artifact + 3))
                self.assertLess(cache, self.index(steps, "make gate-run JOB="))

                self.assertIn("id: download-lean-contract ", steps[artifact])
                self.assertIn("continue-on-error: true", steps[artifact])
                self.assertEqual(self.terms(steps[artifact]), {*only, "needs.lean-contract.result == 'success'"})
                self.assertIn("id: lean-contract-s3-cache ", steps[s3])
                self.assertEqual(self.terms(steps[s3]), {*only, self.NO_ARTIFACT, self.HASHED})
                self.assert_cache_command(steps[s3], "cache-restore", "lean-contract")
                self.assertEqual(self.terms(steps[verify]), {self.S3_HIT})
                self.assertRegex(steps[verify], self.VERIFY)
                self.assertEqual(self.terms(steps[cache]),
                                 {*only, self.NO_ARTIFACT, self.NO_VERIFIED_S3, self.HASHED})
                for step in steps:
                    self.assertNotIn("lean-contract-s3-cache.outputs.cache-hit != 'true'", step)
                    if "uses: actions/cache/save@" in step:
                        self.assertLessEqual({self.NO_ARTIFACT, self.NO_VERIFIED_S3}, self.terms(step))

    def test_only_a_trusted_build_without_a_verified_s3_hit_writes_its_verified_snapshot_back(self) -> None:
        # With slices the build runs no test and loads no contract: `vera` is then the job that writes it back.
        for job in ("build", "vera"):
            with self.subTest(job=job):
                steps = self.steps(job)
                save = self.index(steps, "archive_s3.py cache-save")
                self.assertLess(self.index(steps, "make gate-run JOB="), save)
                self.assertEqual(self.terms(steps[save]),
                                 {"success()", "matrix.run", self.HASHED, self.TRUSTED,
                                  self.NO_ARTIFACT, self.NO_VERIFIED_S3, *self.SNAPSHOT})
                self.assert_cache_command(steps[save], "cache-save", "lean-contract")
        for job in ("test", "shard"):
            self.assertNotIn("archive_s3.py cache-save", " ".join(self.steps(job)))


class WorkflowWiring(unittest.TestCase):
    ARCHIVE = ('--dir "${{ runner.temp }}/gents-tests" --archive "${{ matrix.archive }}" '
               '--run-id "${{ github.run_id }}" ')

    def steps(self, job: str) -> tuple[str, str, str]:
        steps = workflow_steps(workflow_jobs(CI)[job])
        s3 = next(index for index, step in enumerate(steps) if "--archive " in step)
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
                        self.assertEqual([entry["unit"] for entry in selection["archives"]], ["build:portable"])
                    else:
                        self.assertTrue(all(entry["run"] for entry in selection["archives"]))
        self.assertGreater(sliced, 0)

    def test_no_other_step_moves_the_test_archive(self) -> None:
        self.assertEqual(CI.count("archive_s3.py upload"), 1)
        self.assertEqual(CI.count("archive_s3.py download"), 1)
        self.assertEqual(CI.count("name: gents-tests-"), 2)
        self.assertEqual(CI.count("needs.build.outputs."), 4)
        vera = workflow_jobs(CI)["vera"]
        self.assertIn("    needs: [plan, lean-contract]\n", vera)
        self.assertNotIn("outputs:", vera)
        self.assertNotIn("gents-tests", vera)
        for job, text in workflow_jobs(CI).items():
            if job != "gate":
                self.assertNotRegex(text, r"(?m)^    needs:.*\bvera\b|^      - vera$", job)

    def test_the_selftest_target_runs_these_tests(self) -> None:
        self.assertIn("\tpython3 scripts/ci/test_archive_s3.py\n",
                      (REPO_ROOT / "Makefile").read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()

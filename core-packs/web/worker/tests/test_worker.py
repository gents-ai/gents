import importlib.util
import json
import socket
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest.mock import Mock, patch
from urllib.error import HTTPError
from urllib.request import Request, urlopen

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

spec = importlib.util.spec_from_file_location(
    "worker", Path(__file__).parents[1] / "browser_worker.py"
)
worker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(worker)


class FakeSession:
    def __init__(self, state=Path(), name="default", *args, **kwargs):
        self.root = state / "sessions" / name
        self.lock = threading.Lock()
        self.last_used = worker.time.monotonic()
        self.release = threading.Event()
        self.closed = False
        self.live_browser = None
        self.selected_target = None

    def execute(self, code, timeout, job, control):
        self.release.wait(3)
        return {"response": {"status": "completed", "stdout": code}}

    def close(self):
        self.closed = True
        self.release.set()


class WorkerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.worker = worker.Worker(Path(self.temp.name))
        self.fake = patch.object(worker, "Session", FakeSession)
        self.fake.start()

    def tearDown(self):
        self.worker.shutdown()
        self.fake.stop()
        self.temp.cleanup()

    def test_same_session_serialized_and_jobs_not_replayed(self):
        first = self.worker.call({"code": "first", "session": "a"})
        with self.assertRaisesRegex(ValueError, "busy"):
            self.worker.call({"code": "second", "session": "a"})
        second = self.worker.call({"code": "other", "session": "b"})
        self.assertNotEqual(first["job"], second["job"])
        self.worker.sessions["a"].release.set()
        record = self.worker.jobs[first["job"]]
        self.assertTrue(record.done.wait(2))
        self.assertEqual(record.result["response"]["stdout"], "first")
        self.assertEqual(
            self.worker.call({"op": "close", "session": "a"})["response"]["status"],
            "closed",
        )
        self.assertIn("b", self.worker.sessions)

    def test_inputs_do_not_create_resources(self):
        for value in [
            {"code": "x", "session": "../escape"},
            {"code": "x", "timeout_s": True},
            {"code": "x", "timeout_s": 301},
            {"code": ""},
            {"op": "arbitrary"},
        ]:
            with self.assertRaises(ValueError):
                self.worker.call(value)
        self.assertEqual(self.worker.sessions, {})

    def test_failed_job_thread_start_releases_session(self):
        with patch.object(
            worker.threading.Thread,
            "start",
            side_effect=RuntimeError("cannot start new thread"),
        ):
            with self.assertRaisesRegex(RuntimeError, "cannot start new thread"):
                self.worker.call({"code": "first", "session": "a"})
        self.assertEqual(self.worker.jobs, {})
        self.assertFalse(self.worker.sessions["a"].lock.locked())
        self.worker.sessions["a"].release.set()
        retry = self.worker.call({"code": "retry", "session": "a"})
        self.assertTrue(self.worker.jobs[retry["job"]].done.wait(1))

    def test_closing_one_session_does_not_block_another(self):
        self.worker.sessions["closing"] = FakeSession()
        closing, release, admitted = (
            threading.Event(),
            threading.Event(),
            threading.Event(),
        )

        def slow_close():
            closing.set()
            release.wait(3)

        self.worker.sessions["closing"].close = slow_close
        closer = threading.Thread(
            target=lambda: self.worker.call({"op": "close", "session": "closing"})
        )

        def admit():
            self.worker.call({"code": "other", "session": "other"})
            admitted.set()

        closer.start()
        self.assertTrue(closing.wait(1))
        other = threading.Thread(target=admit)
        other.start()
        try:
            self.assertTrue(admitted.wait(1), "Closing held the global admission lock")
        finally:
            release.set()
            closer.join(2)
            other.join(2)

    def test_http_auth_origin_and_polling(self):
        server = worker.ThreadingHTTPServer(
            ("127.0.0.1", 0), worker.handler(self.worker, "secret")
        )
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        origin = f"http://127.0.0.1:{server.server_port}"
        try:
            for headers in [
                {},
                {"Authorization": "Bearer incorrect"},
                {"Authorization": "Bearer secret", "Origin": "https://hostile.example"},
            ]:
                with self.assertRaises(HTTPError) as error:
                    urlopen(Request(origin + "/health", headers=headers), timeout=2)
                self.assertEqual(error.exception.code, 403)
                denied = json.load(error.exception)["response"]
                self.assertEqual(denied["phase"], "authorization")
                self.assertIsNone(denied["code_executed"])
                error.exception.close()
            conn = {"endpoint": origin, "token": "secret"}
            for html, expected in [
                ("漢" * 180000, "completed"),
                ('"' * 600000, "output_too_large"),
            ]:
                payload = {
                    "response": {
                        "status": "completed",
                        "page": {"html": html},
                        "session": "read-test",
                    }
                }
                with patch.object(self.worker, "call", return_value=payload):
                    response = worker.request(conn, "/health")["response"]
                self.assertEqual(response["status"], expected)
                if expected == "output_too_large":
                    self.assertEqual(response["phase"], "output")
                    self.assertEqual(response["session"], "read-test")
            with self.assertRaises(HTTPError) as error:
                worker.request(conn, "/jobs/missing")
            missing = json.load(error.exception)["response"]
            self.assertEqual(missing["phase"], "polling")
            self.assertIsNone(missing["code_executed"])
            error.exception.close()
            job = worker.request(conn, "/call", {"code": "ok"})
            self.worker.sessions["default"].release.set()
            result = worker.request(conn, "/jobs/" + job["job"])
            self.assertEqual(result["response"]["stdout"], "ok")
            self.assertEqual(worker.request(conn, "/jobs/" + job["job"]), result)
            self.assertEqual(
                worker.request(conn, "/jobs/" + job["job"] + "/cancel", {}), result
            )

            prepared = worker.request(conn, "/prepare", {})
            self.assertEqual(prepared["status"], "prepared")
            path = "/jobs/" + prepared["job"]
            self.assertEqual(worker.request(conn, path), prepared)
            cancelled = worker.request(conn, path + "/cancel", {})
            self.assertEqual(cancelled["response"]["status"], "cancelled")
            self.assertIs(cancelled["response"]["code_executed"], False)
            self.assertEqual(
                worker.request(
                    conn, path + "/start", {"code": "never", "session": "cancelled"}
                ),
                cancelled,
            )
            self.assertNotIn("cancelled", self.worker.sessions)

            prepared = worker.request(conn, "/prepare", {})
            path = "/jobs/" + prepared["job"]
            self.assertNotIn("prepared", self.worker.sessions)
            running = worker.request(
                conn, path + "/start", {"code": "first", "session": "prepared"}
            )
            self.assertEqual(running, {"status": "running", "job": prepared["job"]})
            self.assertEqual(
                worker.request(
                    conn, path + "/start", {"code": "duplicate", "session": "other"}
                ),
                running,
            )
            self.assertNotIn("other", self.worker.sessions)
            self.worker.sessions["prepared"].release.set()
            result = worker.request(conn, path)
            self.assertEqual(result["response"]["stdout"], "first")
            self.assertEqual(worker.request(conn, path + "/start", {"code": "late"}), result)
        finally:
            server.shutdown()
            server.server_close()
            thread.join(2)


class StartupTests(unittest.TestCase):
    def test_cancel_stops_the_job_and_preserves_the_session(self):
        launch = worker.subprocess.Popen
        startup = threading.Event()

        def start(session, requested):
            if session.root.name == "cold":
                startup.set()
                self.assertTrue(requested.wait(5))

        def interpreter(_command, **kwargs):
            return launch(
                [
                    sys.executable,
                    "-c",
                    "import sys; exec(sys.stdin.read(), {'capture_screenshot': None})",
                ],
                **kwargs,
            )

        with (
            tempfile.TemporaryDirectory() as root,
            socket.create_server(("127.0.0.1", 0)) as listener,
            patch.object(worker.Session, "start", start),
            patch.object(
                worker.Session, "close", lambda session: session.runtime.cleanup()
            ),
            patch.object(worker.subprocess, "Popen", interpreter),
        ):
            listener.settimeout(5)
            instance = worker.Worker(Path(root))
            server = worker.ThreadingHTTPServer(
                ("127.0.0.1", 0), worker.handler(instance, "secret")
            )
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            origin = f"http://127.0.0.1:{server.server_port}"
            conn = {"endpoint": origin, "token": "secret"}

            def submit(code, session):
                prepared = worker.request(conn, "/prepare", {})
                self.assertEqual(prepared["status"], "prepared")
                path = "/jobs/" + prepared["job"]
                result = worker.request(
                    conn,
                    path + "/start",
                    {"code": code, "session": session, "timeout_s": 300},
                )
                self.assertEqual(result["status"], "running")
                self.assertEqual(result["job"], prepared["job"])
                return path

            try:
                cold = submit("raise AssertionError('model code ran')", "cold")
                self.assertTrue(startup.wait(5))
                cancelled = worker.request(conn, cold + "/cancel", {})["response"]
                self.assertEqual(cancelled["status"], "cancelled")
                self.assertIs(cancelled["code_executed"], False)

                live = submit(
                    "import socket, threading\n"
                    "from pathlib import Path\n"
                    "Path('saved').write_text('session preserved')\n"
                    f"socket.create_connection({listener.getsockname()!r}).close()\n"
                    "threading.Event().wait()",
                    "warm",
                )
                peer, _ = listener.accept()
                peer.close()
                with self.assertRaises(HTTPError) as denied:
                    worker.request(
                        {"endpoint": origin, "token": "wrong"}, live + "/cancel", {}
                    )
                self.assertEqual(denied.exception.code, 403)
                denied.exception.close()
                result = worker.request(conn, live + "/cancel", {})
                self.assertEqual(result["response"]["status"], "cancelled")
                self.assertIs(result["response"]["code_executed"], True)
                self.assertEqual(worker.request(conn, live), result)
                self.assertEqual(worker.request(conn, live + "/cancel", {}), result)
                next_job = submit(
                    "from pathlib import Path; print(Path('saved').read_text())", "warm"
                )
                response = worker.request(conn, next_job)["response"]
                self.assertEqual(response["status"], "completed")
                self.assertEqual(response["stdout"], "session preserved\n")
            finally:
                for record in instance.jobs.values():
                    record.cancel()
                    record.done.wait(5)
                instance.shutdown()
                server.shutdown()
                server.server_close()
                thread.join(5)

    def test_binding_failure_preserves_healthy_worker_connection(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "connection.json"
            original = '{"endpoint":"http://127.0.0.1:18765","token":"existing"}'
            path.write_text(original)
            argv = [
                "worker",
                "setup",
                "--state",
                root,
                "--allow-host-execution",
                "--gents-home",
                root,
            ]
            with (
                patch.object(worker.sys, "argv", argv),
                patch.object(worker, "request", return_value={}),
                patch.object(
                    worker.subprocess,
                    "run",
                    side_effect=FileNotFoundError("gents unavailable"),
                ),
                patch.object(worker.subprocess, "Popen") as launch,
            ):
                with self.assertRaisesRegex(FileNotFoundError, "gents unavailable"):
                    worker.main()
                launch.assert_not_called()
            self.assertEqual(path.read_text(), original)

    def test_allocation_does_not_launch_and_timeout_never_executes_code(self):
        with (
            tempfile.TemporaryDirectory() as root,
            patch.object(worker.subprocess, "Popen") as launch,
            patch.object(worker, "chrome_binary", return_value="chrome"),
            patch.object(worker, "terminate") as terminate,
            patch.object(worker, "STARTUP_TIMEOUT", 0),
        ):
            session = worker.Session(Path(root), "cold")
            self.assertFalse(
                launch.called, "HTTP session allocation must not launch Chrome"
            )
            proc = Mock()
            launch.return_value = proc
            result = session.execute(
                "raise AssertionError('must not execute')", 1, "probe"
            )
            self.assertEqual(result["response"]["status"], "startup_failed")
            self.assertFalse(result["response"]["code_executed"])
            self.assertEqual(
                launch.call_count,
                1,
                "Only Chrome, never the model interpreter, may start",
            )
            terminate.assert_called_with(proc)
            self.assertIsNone(session.browser)
            session.runtime.cleanup()

    def test_delayed_start_does_not_block_health_or_another_job(self):
        started, release = threading.Event(), threading.Event()

        def execute(session, code, timeout, job, control):
            if code == "slow":
                started.set()
                release.wait(3)
            return {"response": {"status": "completed"}}

        with (
            tempfile.TemporaryDirectory() as root,
            patch.object(worker.Session, "execute", execute),
            patch.object(worker.Session, "close", lambda s: s.runtime.cleanup()),
            patch.object(worker.importlib.metadata, "version", return_value="test"),
        ):
            instance = worker.Worker(Path(root))
            try:
                first = instance.call({"code": "slow", "session": "cold"})
                self.assertTrue(started.wait(1))
                self.assertEqual(
                    instance.call({"op": "doctor"})["response"]["status"], "ready"
                )
                second = instance.call({"code": "fast", "session": "warm"})
                self.assertTrue(instance.jobs[second["job"]].done.wait(1))
            finally:
                release.set()
                instance.jobs[first["job"]].done.wait(1)
                instance.shutdown()

    def test_two_workers_run_concurrently_on_distinct_ports_with_isolated_tokens(self):
        with tempfile.TemporaryDirectory() as root:
            worker_a = worker.Worker(Path(root) / "a")
            worker_b = worker.Worker(Path(root) / "b")
            server_a = worker.ThreadingHTTPServer(
                ("127.0.0.1", 0), worker.handler(worker_a, "token-a")
            )
            server_b = worker.ThreadingHTTPServer(
                ("127.0.0.1", 0), worker.handler(worker_b, "token-b")
            )
            self.assertNotEqual(server_a.server_port, server_b.server_port)
            thread_a = threading.Thread(target=server_a.serve_forever, daemon=True)
            thread_b = threading.Thread(target=server_b.serve_forever, daemon=True)
            thread_a.start()
            thread_b.start()
            conn_a = {
                "endpoint": f"http://127.0.0.1:{server_a.server_port}",
                "token": "token-a",
            }
            conn_b = {
                "endpoint": f"http://127.0.0.1:{server_b.server_port}",
                "token": "token-b",
            }
            try:
                with patch.object(
                    worker.importlib.metadata, "version", return_value="test"
                ):
                    self.assertEqual(
                        worker.request(conn_a, "/health")["response"]["status"],
                        "ready",
                    )
                    self.assertEqual(
                        worker.request(conn_b, "/health")["response"]["status"],
                        "ready",
                    )
                    with self.assertRaises(HTTPError) as error:
                        worker.request(
                            {"endpoint": conn_b["endpoint"], "token": conn_a["token"]},
                            "/health",
                        )
                    self.assertEqual(error.exception.code, 403)
                    error.exception.close()
            finally:
                server_a.shutdown()
                server_b.shutdown()
                server_a.server_close()
                server_b.server_close()
                thread_a.join(2)
                thread_b.join(2)
                worker_a.shutdown()
                worker_b.shutdown()


if __name__ == "__main__":
    unittest.main()

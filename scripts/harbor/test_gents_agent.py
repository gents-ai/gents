"""Tests for the Harbor adapter's post-run metadata projection.

    python3 scripts/harbor/test_gents_agent.py

Harbor and certifi are stubbed before import so the adapter can be exercised
without a Harbor installation.
"""

from __future__ import annotations

import asyncio
import hashlib
import io
import json
import logging
import os
import subprocess
import sys
import tarfile
import tempfile
import types
import unittest
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[2]


def _stub_module(name: str, **attrs: object) -> None:
    module = types.ModuleType(name)
    for attr, value in attrs.items():
        setattr(module, attr, value)
    sys.modules.setdefault(name, module)


class _AgentContext:
    def __init__(self) -> None:
        self.metadata = None
        self.n_input_tokens = None
        self.n_cache_tokens = None
        self.n_output_tokens = None


class _CommandResult:
    def __init__(
        self, return_code: int = 0, stdout: str = "", stderr: str = ""
    ) -> None:
        self.return_code = return_code
        self.stdout = stdout
        self.stderr = stderr


class _RunEnvironment:
    def __init__(
        self,
        persisted_snapshot: dict[str, object],
        *,
        pwd_output: str = "/app",
        has_system_glibc: bool = True,
        in_container_fetch_rc: int = 0,
        in_container_fetch_stderr: str = "",
    ) -> None:
        self.persisted_snapshot = persisted_snapshot
        self.pwd_output = pwd_output
        self.has_system_glibc = has_system_glibc
        self.in_container_fetch_rc = in_container_fetch_rc
        self.in_container_fetch_stderr = in_container_fetch_stderr
        self.commands: list[str] = []
        self.exec_calls: list[dict[str, object]] = []
        self.uploads: list[tuple[Path, str]] = []

    async def upload_file(self, source: Path, destination: str) -> None:
        self.uploads.append((Path(source), destination))
        return None

    async def exec(self, command: str, **kwargs: object) -> _CommandResult:
        self.commands.append(command)
        self.exec_calls.append({"command": command, **kwargs})
        if command == "pwd":
            return _CommandResult(stdout=f"{self.pwd_output}\n")
        if "ld-linux-x86-64.so.2" in command and command.startswith("test -x "):
            return _CommandResult(return_code=0 if self.has_system_glibc else 1)
        if command == f"{GentsAgent._REMOTE_BINARY} utils debug trace project --help":
            return _CommandResult(stdout="--projection atif --format native-json\n")
        if command == f"cat {GentsAgent._REMOTE_PERSISTED_REQUEST}":
            return _CommandResult(stdout=json.dumps(self.persisted_snapshot))
        if "<<'PYFETCH'" in command:
            return _CommandResult(
                return_code=self.in_container_fetch_rc,
                stderr=self.in_container_fetch_stderr,
            )
        return _CommandResult()


_stub_module("certifi", where=lambda: "/nonexistent/ca-bundle.pem")
_stub_module("harbor")
_stub_module("harbor.agents")
_stub_module("harbor.agents.base", BaseAgent=object)
_stub_module("harbor.environments")
_stub_module("harbor.environments.base", BaseEnvironment=object)
_stub_module("harbor.models")
_stub_module("harbor.models.agent")
_stub_module("harbor.models.agent.context", AgentContext=_AgentContext)

sys.path.insert(0, str(_REPO_ROOT))

from scripts.harbor.gents_agent import GentsAgent  # noqa: E402
from scripts.harbor.test_frontierharness_job import (  # noqa: E402, F401
    FrontierHarnessJobTest,
)

_TRAJECTORY = {
    "session_id": "session-1",
    "trajectory_id": "trajectory-1",
    "final_metrics": {
        "total_steps": 7,
        "total_prompt_tokens": 300,
        "total_cached_tokens": 60,
        "total_completion_tokens": 100,
        "extra": {
            "aggregate_token_budget_limit": 1_000_000,
            "aggregate_token_budget_used": 400,
            "aggregate_token_budget_remaining": 999_600,
        },
    },
}


class PersistedRequestContractTest(unittest.TestCase):
    def test_run_stays_empty_until_harbor_syncs_logs_for_post_run(self) -> None:
        agent = GentsAgent.__new__(GentsAgent)
        agent.logger = logging.getLogger("test_gents_agent")
        agent.model_name = "fixture-model"
        agent.session_id = "trial-1"
        agent.extra_env = {
            "GENTS_INFERENCE_URL": "http://127.0.0.1:8000/v1",
            "GENTS_MAX_TOTAL": "1000000",
            "GENTS_SEED": "1",
        }
        persisted_snapshot = {
            "request": {"max_total_tokens": 1000000}
        }
        environment = _RunEnvironment(persisted_snapshot)
        context = _AgentContext()
        artifacts = {
            "trajectory.json": _TRAJECTORY,
            "request.json": {
                "request_id": "req-run",
            },
            "request-persisted.json": persisted_snapshot,
            "response.json": {
                "request": {"lifecycle_state": "failed", "failure_reason": "aggregate_token_budget_exhausted"},
            "output": {"kind": "terminal_no_message"},
            },
            "gents-outcome.json": {"outcome": "token_budget_exhausted"},
            "gents-profile.json": {
                "inference_profiles": [{"reasoning_effort": "max", "context_window": 458752,
                                        "max_output_tokens": 393216}],
                "inference_sampling": [{"temperature": 1.0, "top_p": 0.95, "seed": 1}],
                "inference_execution": [{"max_turns": 1000, "deadline_duration_secs": 28800}],
                "inference_retry_policies": [{"max_transport_retries": 3}],
            },
            "gents-init.json": {
                "init": {
                    "model_name": "fixture-model",
                    "endpoint": "http://127.0.0.1:8000/v1",
                }
            },
        }

        with tempfile.TemporaryDirectory() as temp_dir:
            agent.logs_dir = Path(temp_dir)
            asyncio.run(agent.run("finish the task", environment, context))
            self.assertIsNone(context.metadata)
            self.assertIsNone(context.n_input_tokens)
            for name, payload in artifacts.items():
                (agent.logs_dir / name).write_text(json.dumps(payload))
            agent.populate_context_post_run(context)

        self.assertEqual(context.n_input_tokens, 300)
        self.assertEqual(context.n_cache_tokens, 60)
        self.assertEqual(context.n_output_tokens, 100)
        gents = ((context.metadata or {}).get("gents") or {})
        self.assertEqual(gents.get("outcome"), "token_budget_exhausted")
        self.assertEqual(gents.get("model"), "fixture-model")
        self.assertEqual(gents.get("temperature"), 1.0)
        self.assertEqual(gents.get("top_p"), 0.95)
        self.assertEqual(gents.get("max_output_tokens"), 393216)
        self.assertEqual(gents.get("seed"), 1)
        self.assertEqual(gents.get("budget_mode"), "capped")
        self.assertEqual(gents.get("max_total_tokens"), 1_000_000)
        self.assertEqual(gents.get("aggregate_token_budget_used"), 400)
        self.assertEqual(gents.get("aggregate_token_budget_remaining"), 999_600)
        self.assertIn(
            f"cat {GentsAgent._REMOTE_PERSISTED_REQUEST}", environment.commands
        )

    def test_uncapped_budget_mode_persists_null_and_projects_usage(self) -> None:
        agent = GentsAgent.__new__(GentsAgent)
        agent.logger = logging.getLogger("test_gents_agent")
        agent.model_name = "openai/kimi-k3"
        agent.session_id = "trial-uncapped"
        agent.extra_env = {
            "OPENAI_BASE_URL": "http://127.0.0.1:4011/v1",
            "OPENAI_API_KEY": "stub-key",
            "GENTS_MODEL": "kimi-k3",
            "GENTS_MAX_TOTAL": "unlimited",
            "GENTS_TOOL_ROOT": "auto",
            "GENTS_MAX_OUTPUT": "131072",
            "GENTS_PROVIDER_IDLE_TIMEOUT_SECS": "900",
        }
        persisted_snapshot = {"request": {"max_total_tokens": None}}
        environment = _RunEnvironment(persisted_snapshot, pwd_output="/workspace")
        context = _AgentContext()
        uncapped_trajectory = {
            "session_id": "session-uncapped",
            "trajectory_id": "trajectory-uncapped",
            "final_metrics": {
                "total_steps": 4,
                "total_prompt_tokens": 520,
                "total_cached_tokens": 120,
                "total_completion_tokens": 180,
                "extra": {
                    "inference_call_count": 3,
                },
            },
        }
        artifacts = {
            "trajectory.json": uncapped_trajectory,
            "request.json": {"request_id": "req-uncapped"},
            "request-persisted.json": persisted_snapshot,
            "response.json": {
                "request": {"lifecycle_state": "completed", "failure_reason": None},
                "output": {"kind": "terminal_message"},
            },
            "gents-outcome.json": {
                "outcome": "completed",
                "max_total_tokens": None,
                "tool_root": "/workspace",
            },
            "gents-profile.json": {
                "inference_profiles": [
                    {
                        "reasoning_effort": "max",
                        "context_window": 262144,
                        "max_output_tokens": 131072,
                    }
                ],
                "inference_sampling": [{"temperature": 1.0, "top_p": 0.95}],
                "inference_execution": [
                    {
                        "max_turns": 1000,
                        "deadline_duration_secs": 86400,
                        "provider_idle_timeout_secs": 900,
                    }
                ],
                "inference_retry_policies": [{"max_transport_retries": 3}],
            },
            "gents-init.json": {
                "init": {
                    "model_name": "kimi-k3",
                    "endpoint": "http://127.0.0.1:4011/v1",
                }
            },
        }

        with tempfile.TemporaryDirectory() as temp_dir:
            agent.logs_dir = Path(temp_dir)
            asyncio.run(agent.run("fix the repo", environment, context))
            for name, payload in artifacts.items():
                (agent.logs_dir / name).write_text(json.dumps(payload))
            agent.populate_context_post_run(context)

        runner_call = next(
            call
            for call in environment.exec_calls
            if call["command"] == GentsAgent._REMOTE_RUNNER
        )
        self.assertEqual(runner_call["cwd"], "/workspace")
        runner_env = runner_call["env"]
        assert isinstance(runner_env, dict)
        self.assertEqual(runner_env["GENTS_INFERENCE_URL"], "http://127.0.0.1:4011/v1")
        self.assertEqual(runner_env["GENTS_API_KEY"], "stub-key")
        self.assertEqual(runner_env["GENTS_MODEL"], "kimi-k3")
        self.assertEqual(runner_env["GENTS_MAX_TOTAL"], "unlimited")
        self.assertEqual(runner_env["GENTS_TOOL_ROOT"], "/workspace")
        self.assertEqual(runner_env["GENTS_PROVIDER_IDLE_TIMEOUT_SECS"], "900")

        self.assertEqual(context.n_input_tokens, 520)
        self.assertEqual(context.n_cache_tokens, 120)
        self.assertEqual(context.n_output_tokens, 180)
        gents = (context.metadata or {}).get("gents") or {}
        self.assertEqual(gents.get("budget_mode"), "uncapped")
        self.assertIsNone(gents.get("max_total_tokens"))
        self.assertIsNone(gents.get("aggregate_token_budget_used"))
        self.assertIsNone(gents.get("aggregate_token_budget_remaining"))
        self.assertEqual(gents.get("tool_root"), "/workspace")
        self.assertEqual(gents.get("model"), "kimi-k3")
        self.assertEqual(gents.get("inference_url"), "http://127.0.0.1:4011/v1")
        self.assertEqual(gents.get("provider_idle_timeout_secs"), 900)

    def test_uncapped_mode_rejects_unexpected_persisted_cap(self) -> None:
        agent = GentsAgent.__new__(GentsAgent)
        agent.logger = logging.getLogger("test_gents_agent")
        agent.model_name = "kimi-k3"
        agent.session_id = "trial-mismatch"
        agent.extra_env = {
            "OPENAI_BASE_URL": "http://127.0.0.1:4011/v1",
            "GENTS_MAX_TOTAL": "unlimited",
        }
        environment = _RunEnvironment({"request": {"max_total_tokens": 50000}})
        with self.assertRaisesRegex(RuntimeError, "persistence mismatch"):
            asyncio.run(agent.run("fix the repo", environment, _AgentContext()))

    def test_invalid_max_total_values_rejected(self) -> None:
        for bad in (None, "", "0", "010", "-5", "none", "true"):
            with self.assertRaises(ValueError, msg=f"value={bad!r}"):
                GentsAgent._parse_max_total(bad)
        self.assertIsNone(GentsAgent._parse_max_total("unlimited"))
        self.assertEqual(GentsAgent._parse_max_total("100000"), 100000)

    def test_release_install_applies_sha256_and_glibc_bundle(self) -> None:
        agent = GentsAgent.__new__(GentsAgent)
        agent.logger = logging.getLogger("test_gents_agent")
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            tarball = root / "gents.tar.gz"
            with tarfile.open(tarball, "w:gz") as archive:
                payload = b"#!/bin/sh\necho gents\n"
                info = tarfile.TarInfo("gents-linux/gents")
                info.size = len(payload)
                info.mode = 0o755
                archive.addfile(info, io.BytesIO(payload))
            release_sha = hashlib.sha256(tarball.read_bytes()).hexdigest()
            release_url = tarball.as_uri()

            bundle = root / "glibc.tar.gz"
            bundle.write_bytes(b"fake-glibc-bundle")
            bundle_sha = hashlib.sha256(b"fake-glibc-bundle").hexdigest()

            agent.extra_env = {
                "GENTS_RELEASE_URL": release_url,
                "GENTS_BINARY_SHA256": release_sha,
                "GENTS_GLIBC_BUNDLE_PATH": str(bundle),
                "GENTS_GLIBC_BUNDLE_SHA256": bundle_sha,
            }
            environment = _RunEnvironment({}, has_system_glibc=False)
            asyncio.run(agent._install_release_binary(environment, release_url))
            self.assertTrue(
                any(
                    dest == GentsAgent._REMOTE_BINARY_UPLOAD
                    for _, dest in environment.uploads
                )
            )
            self.assertTrue(
                any(
                    "--library-path /usr/local/lib/gents-harbor-glibc" in cmd
                    and "-quit" not in cmd
                    for cmd in environment.commands
                )
            )
            self.assertIn((bundle, GentsAgent._REMOTE_GLIBC_BUNDLE), environment.uploads)

            agent.extra_env["GENTS_BINARY_SHA256"] = "a" * 64
            with self.assertRaisesRegex(ValueError, "GENTS_BINARY_SHA256 mismatch"):
                asyncio.run(agent._install_release_binary(_RunEnvironment({}), release_url))

            agent.extra_env["GENTS_BINARY_SHA256"] = release_sha
            agent.extra_env["GENTS_GLIBC_BUNDLE_SHA256"] = "b" * 64
            with self.assertRaisesRegex(ValueError, "GENTS_GLIBC_BUNDLE_SHA256 mismatch"):
                asyncio.run(agent._install_release_binary(_RunEnvironment({}), release_url))

    def test_in_container_release_fetch_skips_host_upload_and_fails_closed_on_sha(
        self,
    ) -> None:
        agent = GentsAgent.__new__(GentsAgent)
        agent.logger = logging.getLogger("test_gents_agent")
        url = "https://example.invalid/gents-x86_64-unknown-linux-gnu.tar.gz"
        agent.extra_env = {
            "GENTS_RELEASE_URL": url,
            "GENTS_BINARY_SHA256": "a" * 64,
        }
        env_ok = _RunEnvironment({}, in_container_fetch_rc=0)
        asyncio.run(agent._install_release_binary(env_ok, url))
        self.assertTrue(any("<<'PYFETCH'" in cmd for cmd in env_ok.commands))
        self.assertEqual(env_ok.uploads, [])

        env_bad_sha = _RunEnvironment(
            {},
            in_container_fetch_rc=42,
            in_container_fetch_stderr="GENTS_BINARY_SHA256 mismatch: expected=aaa actual=bbb\n",
        )
        with self.assertRaisesRegex(ValueError, "GENTS_BINARY_SHA256 mismatch"):
            asyncio.run(agent._install_release_binary(env_bad_sha, url))
        self.assertEqual(env_bad_sha.uploads, [])


class RunnerSupervisionTest(unittest.TestCase):
    def test_transient_graphql_waiter_failure_reconnects(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            logs = root / "logs"
            home = root / "home"
            instruction = root / "instruction.md"
            fake_gents = root / "gents"
            instruction.write_text("finish the task")
            fake_gents.write_text(_FAKE_GENTS)
            fake_gents.chmod(0o755)

            env = {
                **os.environ,
                "FAKE_WAITER_TRANSIENT_ONCE": "1",
                "GENTS_BINARY": str(fake_gents),
                "GENTS_HOME": str(home),
                "GENTS_INSTRUCTION_FILE": str(instruction),
                "GENTS_INFERENCE_URL": "http://127.0.0.1:8000/v1",
                "GENTS_MODEL": "fake-model",
                "GENTS_MAX_TOTAL": "100000",
                "GENTS_SEED": "1234",
                "GENTS_TOOL_ROOT": str(root),
                "GENTS_LOGS_DIR": str(logs),
                "GENTS_SERVER_STARTUP_TIMEOUT_SECS": "5",
                "GENTS_RESPONSE_WAITER_MAX_RESTARTS": "2",
                "GENTS_SUPERVISION_POLL_SECS": "0.05",
            }
            result = subprocess.run(
                ["sh", str(_REPO_ROOT / "scripts/harbor/run_gents.sh")],
                env=env,
                text=True,
                capture_output=True,
                timeout=15,
                check=False,
            )

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("restarting (1/2)", result.stderr)
            response = json.loads((logs / "response.json").read_text())
            self.assertEqual(response["request"]["lifecycle_state"], "completed")
            self.assertEqual(
                (home / "invocations.jsonl").read_text().count('["utils", "debug", "response", "wait"'),
                2,
            )
            self.assertTrue((logs / "trajectory.json").is_file())
            persisted = json.loads((logs / "request-persisted.json").read_text())
            self.assertEqual(persisted["request"]["max_total_tokens"], 100000)

    def test_uncapped_runner_omits_execution_cap_and_writes_null_outcome(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir).resolve()
            logs = root / "logs"
            home = root / "home"
            instruction = root / "instruction.md"
            fake_gents = root / "gents"
            instruction.write_text("finish the task")
            fake_gents.write_text(_FAKE_GENTS)
            fake_gents.chmod(0o755)

            env = {
                **os.environ,
                "FAKE_WAITER_TRANSIENT_ONCE": "1",
                "GENTS_BINARY": str(fake_gents),
                "GENTS_HOME": str(home),
                "GENTS_INSTRUCTION_FILE": str(instruction),
                "GENTS_INFERENCE_URL": "http://127.0.0.1:4011/v1/",
                "GENTS_MODEL": "kimi-k3",
                "GENTS_MAX_TOTAL": "unlimited",
                "GENTS_PROVIDER_IDLE_TIMEOUT_SECS": "900",
                "GENTS_TOOL_ROOT": "auto",
                "GENTS_ENGINEER": "1",
                "GENTS_ENABLE_CORE_PACKS": "gents/dynamic_workflows",
                "GENTS_LOGS_DIR": str(logs),
                "GENTS_SERVER_STARTUP_TIMEOUT_SECS": "5",
                "GENTS_RESPONSE_WAITER_MAX_RESTARTS": "2",
                "GENTS_SUPERVISION_POLL_SECS": "0.05",
            }
            result = subprocess.run(
                ["sh", str(_REPO_ROOT / "scripts/harbor/run_gents.sh")],
                cwd=str(root),
                env=env,
                text=True,
                capture_output=True,
                timeout=15,
                check=False,
            )

            self.assertEqual(result.returncode, 0, result.stderr)
            profile = json.loads((logs / "gents-profile.json").read_text())
            execution, = profile["inference_execution"]
            self.assertNotIn("max_total_tokens", execution)
            self.assertEqual(execution["provider_idle_timeout_secs"], 900)
            outcome = json.loads((logs / "gents-outcome.json").read_text())
            self.assertEqual(outcome["outcome"], "completed")
            self.assertIsNone(outcome["max_total_tokens"])
            self.assertEqual(outcome["tool_root"], str(root))
            self.assertTrue(outcome["engineer"])
            self.assertEqual(outcome["enable_core_packs"], ["gents/dynamic_workflows"])
            invocations = [
                json.loads(line)
                for line in (home / "invocations.jsonl").read_text().splitlines()
            ]
            init = next(args for args in invocations if args[:1] == ["init"])
            self.assertIn("--engineer", init)
            self.assertNotIn("--no-default-packs", init)
            starter = next(
                args for args in invocations if args[:3] == ["config", "pack", "starter"]
            )
            self.assertIn("--enable", starter)
            self.assertEqual(starter[starter.index("--enable") + 1], "gents/dynamic_workflows")
            persisted = json.loads((logs / "request-persisted.json").read_text())
            self.assertIsNone(persisted["request"]["max_total_tokens"])

    def test_server_signal_cancels_waiter_and_preserves_diagnostics(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            logs = root / "logs"
            home = root / "home"
            instruction = root / "instruction.md"
            fake_gents = root / "gents"
            instruction.write_text("finish the task")
            fake_gents.write_text(_FAKE_GENTS)
            fake_gents.chmod(0o755)

            env = {
                **os.environ,
                "GENTS_BINARY": str(fake_gents),
                "GENTS_HOME": str(home),
                "GENTS_INSTRUCTION_FILE": str(instruction),
                "GENTS_INFERENCE_URL": "http://127.0.0.1:8000/v1",
                "GENTS_MODEL": "fake-model",
                "GENTS_MAX_TOTAL": "100000",
                "GENTS_SEED": "1234",
                "GENTS_TOOL_ROOT": str(root),
                "GENTS_LOGS_DIR": str(logs),
                "GENTS_SERVER_STARTUP_TIMEOUT_SECS": "5",
                "GENTS_DIAGNOSTIC_TIMEOUT_SECS": "2",
                "GENTS_SUPERVISION_POLL_SECS": "0.05",
            }
            result = subprocess.run(
                ["sh", str(_REPO_ROOT / "scripts/harbor/run_gents.sh")],
                env=env,
                text=True,
                capture_output=True,
                timeout=15,
                check=False,
            )

            self.assertEqual(result.returncode, 70, result.stderr)
            self.assertIn(
                "Gents server exited during active request (signal 15)", result.stderr
            )
            self.assertTrue((home / "waiter-cancelled").is_file())
            self.assertEqual(
                json.loads((logs / "gents-server-exit.json").read_text())["signal"],
                15,
            )
            diagnostic = json.loads((logs / "gents-diagnostic.json").read_text())
            self.assertEqual(diagnostic["reason"], "server_lost_during_request")
            self.assertIs(diagnostic["graphql_available"], False)
            self.assertTrue((logs / "graphql-unavailable.txt").is_file())
            self.assertGreater((logs / "gents-server-tail.txt").stat().st_size, 0)
            self.assertGreater((logs / "process-tree.txt").stat().st_size, 0)
            self.assertGreater((logs / "gents-home-inventory.txt").stat().st_size, 0)
            self.assertGreater((logs / "gents-home.tar.gz").stat().st_size, 0)
            self.assertGreater((logs / "partial-timeline.json").stat().st_size, 0)
            trajectory = json.loads((logs / "trajectory.json").read_text())
            self.assertEqual(trajectory["trajectory_id"], "partial-trajectory")

            invocations = [
                json.loads(line)
                for line in (home / "invocations.jsonl").read_text().splitlines()
            ]
            init = next(args for args in invocations if args[:1] == ["init"])
            self.assertIn("--tool-package", init)
            self.assertEqual(init[init.index("--tool-package") + 1], "write")
            self.assertNotIn("--yolo", init)

            config = json.loads((logs / "gents-profile.json").read_text())
            profile, = config["inference_profiles"]
            sampling, = config["inference_sampling"]
            execution, = config["inference_execution"]
            self.assertEqual(profile["sampling_id"], sampling["sampling_id"])
            self.assertEqual(profile["execution_id"], execution["execution_id"])
            self.assertEqual(profile["max_output_tokens"], 393216)
            self.assertEqual(profile["reasoning_effort"], "max")
            self.assertEqual(sampling["temperature"], 1.0)
            self.assertEqual(sampling["top_p"], 0.95)
            self.assertEqual(sampling["seed"], 1234)
            self.assertEqual(execution["max_turns"], 1000)
            self.assertEqual(execution["max_total_tokens"], 100000)
            self.assertGreater(execution["stream_liveness_timeout_secs"], 0)
            self.assertLess(execution["stream_liveness_timeout_secs"], execution["deadline_duration_secs"])

            tools = next(
                args
                for args in invocations
                if args[:3] == ["config", "tools", "set"]
            )
            tools_file = Path(tools[tools.index("--file") + 1])
            tools_document = json.loads(tools_file.read_text())
            self.assertEqual(tools_document["node_did"], "did:key:fake")
            self.assertEqual(tools_document["tools_id"], "did:key:fake:tools")
            self.assertEqual(tools_document["host"]["root"], str(root))
            self.assertEqual(tools_document["host"]["files"]["mode"], "ReadWrite")
            self.assertEqual(
                tools_document["host"]["bash"],
                {
                    "mode": "Unrestricted",
                    "execution_mode": "unrestricted",
                    "background_enabled": True,
                },
            )
            self.assertTrue(
                any(args[:3] == ["config", "tools", "explain"] for args in invocations)
            )
            submitted = next(
                args for args in invocations if args[:4] == ["utils", "debug", "request", "submit"]
            )
            self.assertEqual(
                {arg for arg in submitted if arg.startswith("--")},
                {"--home", "--content-file", "--valid-until", "--no-wait", "--output-file"},
            )


_FAKE_GENTS = r'''#!/usr/bin/env python3
import json
import os
import signal
import sys
import time
from pathlib import Path

args = sys.argv[1:]

def option(name, default=None):
    if name not in args:
        return default
    return args[args.index(name) + 1]

home = Path(option("--home", os.environ.get("GENTS_HOME", "/tmp/fake-gents")))
home.mkdir(parents=True, exist_ok=True)
(home / "store-evidence.db").touch()
with (home / "invocations.jsonl").open("a") as invocations:
    invocations.write(json.dumps(args) + "\n")

if args[:1] == ["init"]:
    print(json.dumps({
        "node_did": "did:key:fake",
        "default_agent_did": "did:key:fake:default",
        "init": {"backend_id": "fixture-backend", "model_name": "fixture-model"},
        "inference_profile_id": "profile-1",
        "tools_id": "did:key:fake:tools",
    }, indent=2))
elif args[:1] == ["server"]:
    count_file = home / "server-count"
    count = int(count_file.read_text()) + 1 if count_file.exists() else 1
    count_file.write_text(str(count))
    print(f"fake server start {count}", flush=True)
    if count == 1:
        print("gents server is running with fake transport", flush=True)
        while True:
            time.sleep(1)
    time.sleep(0.2)
    (home / "second-server-ready").touch()
    print("gents server is running with fake transport", flush=True)
    if os.environ.get("FAKE_WAITER_TRANSIENT_ONCE"):
        while not (home / "waiter-finished").exists():
            time.sleep(0.01)
        while True:
            time.sleep(1)
    while not (home / "waiter-started").exists():
        time.sleep(0.01)
    time.sleep(0.05)
    (home / "server-lost").write_text("signal 15")
    os.kill(os.getpid(), signal.SIGTERM)
elif args[:2] == ["config", "apply"]:
    config = json.loads((Path(option("--root")) / "pack_config.json").read_text())
    (home / "applied-profile.json").write_text(json.dumps(config))
    print("{}")
elif args[:3] == ["config", "pack", "starter"]:
    print("{}")
elif args[:3] == ["config", "tools", "set"]:
    print("{}")
elif args[:3] == ["config", "tools", "explain"]:
    if not (home / "second-server-ready").exists():
        print("database is locked by the restarting server", file=sys.stderr)
        sys.exit(73)
    print(json.dumps({"agents": []}))
elif args[:1] == ["status"]:
    if (home / "server-lost").exists():
        print("GraphQL connection refused", file=sys.stderr)
        sys.exit(1)
    print(json.dumps({"process_state": "ready", "readiness_status": "ready"}, indent=2))
elif args[:4] == ["utils", "debug", "request", "submit"]:
    request = {
        "request_id": "request-1",
    }
    Path(option("--output-file")).write_text(json.dumps(request, indent=2))
    print(json.dumps(request, indent=2))
elif args[:4] == ["utils", "debug", "request", "show"]:
    applied = json.loads((home / "applied-profile.json").read_text())
    print(json.dumps({
        "request": {
            "request_id": option("--request-id"),
            "max_total_tokens": applied["inference_execution"][0].get("max_total_tokens"),
        }
    }, indent=2))
elif args[:4] == ["utils", "debug", "response", "wait"]:
    if os.environ.get("FAKE_WAITER_TRANSIENT_ONCE"):
        count_file = home / "waiter-count"
        count = int(count_file.read_text()) + 1 if count_file.exists() else 1
        count_file.write_text(str(count))
        if count == 1:
            print("Error: posting GraphQL to http://127.0.0.1:9191/api/v0/graphql", file=sys.stderr)
            sys.exit(1)
        print(json.dumps({
            "request": {"request_id": "request-1", "lifecycle_state": "completed", "failure_reason": None},
            "output": {"kind": "terminal_message", "presentation": {"body_markdown": "done"}},
        }, indent=2))
        (home / "waiter-finished").touch()
        sys.exit(0)
    (home / "waiter-started").touch()
    def cancelled(_signum, _frame):
        (home / "waiter-cancelled").touch()
        sys.exit(143)
    signal.signal(signal.SIGTERM, cancelled)
    while True:
        time.sleep(1)
elif args[:4] == ["utils", "debug", "response", "show"]:
    print("GraphQL connection refused", file=sys.stderr)
    sys.exit(1)
elif args[:4] == ["utils", "debug", "trace", "timeline"]:
    print(json.dumps({"request_id": "request-1", "events": [{"kind": "partial"}]}))
elif args[:4] == ["utils", "debug", "trace", "project"]:
    trajectory = {
        "trajectory_id": "partial-trajectory",
        "session_id": "partial-session",
        "steps": [{"step_id": "partial-step"}],
        "final_metrics": {
            "total_prompt_tokens": 300,
            "total_completion_tokens": 100,
            "total_cached_tokens": 60,
            "total_steps": 1,
            "extra": {
                "inference_call_count": 1,
                "aggregate_token_budget_used": 400,
            },
        },
    }
    Path(option("--output-file")).write_text(json.dumps(trajectory, indent=2))
else:
    print(f"unsupported fake gents invocation: {args}", file=sys.stderr)
    sys.exit(2)
'''


if __name__ == "__main__":
    unittest.main()

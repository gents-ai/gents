"""Harbor custom agent that runs the native Gents runtime inside a task container.

    harbor run ... --agent scripts.harbor.gents_agent:GentsAgent

The adapter installs Gents inside the task environment so native filesystem and
shell tools operate on the same ``/app`` tree that the Harbor verifier inspects.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shlex
import ssl
import tarfile
import tempfile
import urllib.request
import uuid
from pathlib import Path
from typing import Any

import certifi

from harbor.agents.base import BaseAgent
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

class GentsAgent(BaseAgent):
    SUPPORTS_ATIF = True
    _REMOTE_BINARY = "/usr/local/bin/gents"
    _REMOTE_REAL_BINARY = "/usr/local/libexec/gents"
    _REMOTE_BINARY_UPLOAD = "/tmp/gents-harbor-upload"
    _REMOTE_FS_RUNNER = "/usr/local/bin/gents-fs-runner"
    _REMOTE_RUNNER = "/usr/local/bin/run-gents-harbor"
    _REMOTE_RUNNER_UPLOAD = "/tmp/run-gents-harbor-upload"
    _REMOTE_CA_BUNDLE = "/tmp/gents-harbor-ca-bundle.pem"
    _REMOTE_PERSISTED_REQUEST = "/logs/agent/request-persisted.json"
    _REMOTE_GLIBC_BUNDLE = "/tmp/gents-harbor-glibc.tar.gz"
    _REMOTE_GLIBC_DIR = "/usr/local/lib/gents-harbor-glibc"
    _RUNNER_SOURCE = Path(__file__).with_name("run_gents.sh")

    def __init__(self, *args: Any, **kwargs: Any) -> None:
        super().__init__(*args, **kwargs)
        docker_platform = self._env("GENTS_DOCKER_PLATFORM")
        if docker_platform:
            # Harbor 0.20.0 does not honor DOCKER_DEFAULT_PLATFORM for buildx.
            os.environ["DOCKER_DEFAULT_PLATFORM"] = docker_platform
            from harbor.environments.docker import docker as harbor_docker
            from harbor.environments.docker import utils as harbor_docker_utils

            async def configured_docker_platform() -> str:
                return docker_platform

            harbor_docker.default_docker_platform = configured_docker_platform
            harbor_docker_utils.default_docker_platform = configured_docker_platform

    @staticmethod
    def name() -> str:
        return "gents"

    def version(self) -> str | None:
        return self._env("GENTS_VERSION") or "source"

    def _env(self, name: str, default: str | None = None) -> str | None:
        value = self.extra_env.get(name)
        if value is None:
            value = os.environ.get(name)
        if value is None:
            return default
        value = value.strip()
        return value or default

    @staticmethod
    def _require_success(command: str, result: Any) -> None:
        if result.return_code == 0:
            return
        stdout = (result.stdout or "")[-4_000:]
        stderr = (result.stderr or "")[-4_000:]
        raise RuntimeError(
            f"Gents Harbor command failed with exit {result.return_code}: {command}\n"
            f"stdout:\n{stdout}\nstderr:\n{stderr}"
        )

    @staticmethod
    def _persisted_request_value(request: dict[str, Any], field: str) -> Any:
        if field not in request:
            raise RuntimeError(
                "Gents request-show contract omits required persisted field: "
                f"{field}"
            )
        return request[field]

    @staticmethod
    def _parse_max_total(value: str | None) -> int | None:
        if not value:
            raise ValueError(
                "Set GENTS_MAX_TOTAL to a positive request-wide token budget "
                "or 'unlimited'"
            )
        if value == "unlimited":
            return None
        if not value.isdecimal() or int(value) <= 0 or (
            len(value) > 1 and value.startswith("0")
        ):
            raise ValueError(
                "GENTS_MAX_TOTAL must be a positive integer without leading "
                "zeros or 'unlimited'"
            )
        return int(value)

    @staticmethod
    def _validate_sha256(name: str, value: str | None) -> str | None:
        if not value:
            return None
        if not re.fullmatch(r"[0-9a-fA-F]{64}", value):
            raise ValueError(f"{name} must be a 64-character hex SHA-256 digest")
        return value.lower()

    @staticmethod
    def _sha256_file(path: Path) -> str:
        digest = hashlib.sha256()
        with path.open("rb") as handle:
            for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                digest.update(chunk)
        return digest.hexdigest()

    @staticmethod
    def _nonnegative_int(value: Any) -> int | None:
        if isinstance(value, bool) or not isinstance(value, int) or value < 0:
            return None
        return value

    @classmethod
    def _atif_final_metrics(cls, trajectory: dict[str, Any]) -> dict[str, Any]:
        final_metrics = trajectory.get("final_metrics") or {}
        return final_metrics if isinstance(final_metrics, dict) else {}

    @classmethod
    def _atif_budget_observation(
        cls, trajectory: dict[str, Any]
    ) -> dict[str, int | None]:
        final_metrics = cls._atif_final_metrics(trajectory)
        extra = final_metrics.get("extra") or {}
        if not isinstance(extra, dict):
            extra = {}
        return {
            "limit": cls._nonnegative_int(extra.get("aggregate_token_budget_limit")),
            "used": cls._nonnegative_int(extra.get("aggregate_token_budget_used")),
            "remaining": cls._nonnegative_int(
                extra.get("aggregate_token_budget_remaining")
            ),
        }

    @classmethod
    def _populate_token_usage(
        cls, context: AgentContext, trajectory: dict[str, Any]
    ) -> bool:
        final_metrics = cls._atif_final_metrics(trajectory)
        values: dict[str, int] = {}
        for attribute, key in (
            ("n_input_tokens", "total_prompt_tokens"),
            ("n_cache_tokens", "total_cached_tokens"),
            ("n_output_tokens", "total_completion_tokens"),
        ):
            value = cls._nonnegative_int(final_metrics.get(key))
            if value is None:
                return False
            values[attribute] = value
        for attribute, value in values.items():
            setattr(context, attribute, value)
        return True

    def _populate_context_from_artifacts(
        self,
        context: AgentContext,
        *,
        trajectory: dict[str, Any],
        request: dict[str, Any],
        outcome: dict[str, Any],
        response: dict[str, Any],
        diagnostic: dict[str, Any],
        server_exit: dict[str, Any],
        persisted_snapshot: dict[str, Any],
        profile: dict[str, Any],
        init: dict[str, Any],
    ) -> None:
        if not self._populate_token_usage(context, trajectory):
            final_metrics_probe = self._atif_final_metrics(trajectory)
            if final_metrics_probe:
                self.logger.warning(
                    "Gents ATIF final_metrics present but token columns incomplete; "
                    "leaving Harbor usage counters unset (fail-closed)"
                )
        final_metrics = self._atif_final_metrics(trajectory)
        budget = self._atif_budget_observation(trajectory)
        persisted_request = persisted_snapshot.get("request") or {}
        if not isinstance(persisted_request, dict):
            persisted_request = {}
        init_contract = init.get("init") or {}
        if not isinstance(init_contract, dict):
            init_contract = {}
        terminal_request = response.get("request") or {}
        if not isinstance(terminal_request, dict):
            terminal_request = {}
        failure_origin = None
        if diagnostic.get("reason") == "server_lost_during_request":
            failure_origin = "gents_server"
        elif outcome.get("outcome") == "compaction_provider_error":
            failure_origin = "compaction_provider"

        max_total_tokens = budget["limit"]
        if max_total_tokens is None:
            max_total_tokens = persisted_request.get("max_total_tokens")
        budget_mode = "uncapped" if max_total_tokens is None else "capped"

        inference = next(iter(profile.get("inference_profiles", [])), profile)
        sampling = next(iter(profile.get("inference_sampling", [])), request)
        execution = next(iter(profile.get("inference_execution", [])), profile)
        retry = next(iter(profile.get("inference_retry_policies", [])), {})
        context.metadata = {
            **(context.metadata or {}),
            "gents": {
                **((context.metadata or {}).get("gents") or {}),
                "model": init_contract.get("model_name"),
                "inference_url": init_contract.get("endpoint"),
                "tool_root": outcome.get("tool_root"),
                "engineer": outcome.get("engineer"),
                "enable_core_packs": outcome.get("enable_core_packs"),
                "temperature": sampling.get("temperature"),
                "top_p": sampling.get("top_p"),
                "seed": sampling.get("seed", persisted_request.get("seed")),
                "reasoning_effort": inference.get("reasoning_effort"),
                "context_window": inference.get("context_window"),
                "max_output_tokens": inference.get("max_output_tokens", request.get("max_tokens")),
                "budget_mode": budget_mode,
                "max_total_tokens": max_total_tokens,
                "aggregate_token_budget_used": budget["used"],
                "aggregate_token_budget_remaining": budget["remaining"],
                "max_turns": execution.get("max_turns"),
                "request_timeout_secs": execution.get("deadline_duration_secs"),
                "provider_idle_timeout_secs": execution.get("provider_idle_timeout_secs"),
                "retry_max_transport": retry.get("max_transport_retries", profile.get("retry_max_transport")),
                "request_id": request.get("request_id"),
                "session_id": trajectory.get("session_id"),
                "trajectory_id": trajectory.get("trajectory_id"),
                "total_steps": final_metrics.get("total_steps"),
                "outcome": outcome.get("outcome"),
                "budget_exhausted": outcome.get("outcome")
                in {"max_turns_exhausted", "token_budget_exhausted"},
                "terminal_error": terminal_request.get("failure_reason"),
                "failure_origin": failure_origin,
                "diagnostic_reason": diagnostic.get("reason"),
                "diagnostic_graphql_available": diagnostic.get("graphql_available"),
                "server_exit": server_exit or None,
            },
        }

    async def _install_ca_bundle(self, environment: BaseEnvironment) -> None:
        ca_bundle = Path(certifi.where())
        if not ca_bundle.is_file():
            raise FileNotFoundError(f"Harbor CA bundle is missing: {ca_bundle}")
        await environment.upload_file(ca_bundle, self._REMOTE_CA_BUNDLE)
        command = f"test -s {shlex.quote(self._REMOTE_CA_BUNDLE)}"
        result = await environment.exec(command=command, user="root")
        self._require_success("install Harbor CA bundle", result)

    @classmethod
    def _download_verified(
        cls, url: str, dest: Path, *, expected_sha256: str | None, sha_env_name: str
    ) -> Path:
        ssl_context = (
            ssl.create_default_context(cafile=certifi.where())
            if url.lower().startswith("https://")
            else None
        )
        request = urllib.request.Request(
            url, headers={"User-Agent": "gents-harbor-agent"}
        )
        with urllib.request.urlopen(request, context=ssl_context, timeout=300) as resp:
            with dest.open("wb") as out:
                while True:
                    chunk = resp.read(1024 * 1024)
                    if not chunk:
                        break
                    out.write(chunk)
        if expected_sha256:
            actual_sha = cls._sha256_file(dest)
            if actual_sha != expected_sha256:
                raise ValueError(
                    f"{sha_env_name} mismatch: "
                    f"expected={expected_sha256} actual={actual_sha}"
                )
        return dest

    async def _install_binary_with_loader(
        self, environment: BaseEnvironment, binary_source: str
    ) -> None:
        bundle_path = self._env("GENTS_GLIBC_BUNDLE_PATH")
        bundle_url = self._env("GENTS_GLIBC_BUNDLE_URL")
        bundle_sha256 = self._validate_sha256(
            "GENTS_GLIBC_BUNDLE_SHA256", self._env("GENTS_GLIBC_BUNDLE_SHA256")
        )
        if bundle_path and bundle_url:
            raise ValueError(
                "Set only one of GENTS_GLIBC_BUNDLE_PATH or GENTS_GLIBC_BUNDLE_URL"
            )
        if bundle_path:
            local_bundle = Path(bundle_path)
            if not local_bundle.is_file():
                raise ValueError(
                    f"GENTS_GLIBC_BUNDLE_PATH is not a file: {local_bundle}"
                )
            if bundle_sha256:
                actual_sha = self._sha256_file(local_bundle)
                if actual_sha != bundle_sha256:
                    raise ValueError(
                        "GENTS_GLIBC_BUNDLE_SHA256 mismatch: "
                        f"expected={bundle_sha256} actual={actual_sha}"
                    )
            await environment.upload_file(local_bundle, self._REMOTE_GLIBC_BUNDLE)
        elif bundle_url:
            with tempfile.TemporaryDirectory(prefix="gents-harbor-glibc-") as temp_dir:
                downloaded = self._download_verified(
                    bundle_url,
                    Path(temp_dir) / "gents-glibc.tar.gz",
                    expected_sha256=bundle_sha256,
                    sha_env_name="GENTS_GLIBC_BUNDLE_SHA256",
                )
                await environment.upload_file(downloaded, self._REMOTE_GLIBC_BUNDLE)

        if bundle_path or bundle_url:
            command = f"""
set -eu
mkdir -p {shlex.quote(self._REMOTE_GLIBC_DIR)} /usr/local/libexec /usr/local/bin
chmod 0755 {shlex.quote(self._REMOTE_GLIBC_DIR)} /usr/local/libexec /usr/local/bin
tar -xzf {shlex.quote(self._REMOTE_GLIBC_BUNDLE)} -C {shlex.quote(self._REMOTE_GLIBC_DIR)}
cp {shlex.quote(binary_source)} {shlex.quote(self._REMOTE_REAL_BINARY)}
chmod 0755 {shlex.quote(self._REMOTE_REAL_BINARY)}
loader=$(find {shlex.quote(self._REMOTE_GLIBC_DIR)} -maxdepth 1 -name 'ld-linux-*.so.*' -print | head -n 1)
test -n "$loader"
printf '%s\\n' '#!/bin/sh' "exec $loader --library-path {self._REMOTE_GLIBC_DIR} {self._REMOTE_REAL_BINARY} \"\\$@\"" > {shlex.quote(self._REMOTE_BINARY)}
chmod 0755 {shlex.quote(self._REMOTE_BINARY)}
rm -f {shlex.quote(binary_source)} {shlex.quote(self._REMOTE_GLIBC_BUNDLE)}
""".strip()
            result = await environment.exec(command=command, user="root")
            self._require_success("install Gents with glibc compatibility bundle", result)
            return

        loader_check = await environment.exec(
            command=(
                "test -x /lib64/ld-linux-x86-64.so.2 || "
                "test -x /lib/x86_64-linux-gnu/ld-linux-x86-64.so.2 || "
                "test -x /lib/ld-linux-aarch64.so.1 || "
                "test -x /lib/aarch64-linux-gnu/ld-linux-aarch64.so.1"
            )
        )
        if loader_check.return_code == 0:
            command = (
                f"mkdir -p /usr/local/bin && "
                f"cp {shlex.quote(binary_source)} {shlex.quote(self._REMOTE_BINARY)} && "
                f"chmod 0755 {shlex.quote(self._REMOTE_BINARY)} && "
                f"rm -f {shlex.quote(binary_source)}"
            )
            result = await environment.exec(command=command, user="root")
            self._require_success(command, result)
            return

        raise RuntimeError(
            "The task image has no glibc loader. Set GENTS_GLIBC_BUNDLE_PATH or "
            "GENTS_GLIBC_BUNDLE_URL to the matching glibc compatibility bundle."
        )

    async def _install_uploaded_binary(
        self, environment: BaseEnvironment, binary_path: Path
    ) -> None:
        if not binary_path.is_file():
            raise ValueError(f"GENTS_BINARY_PATH is not a file: {binary_path}")
        binary_sha256 = self._validate_sha256(
            "GENTS_BINARY_SHA256", self._env("GENTS_BINARY_SHA256")
        )
        if binary_sha256:
            actual_sha = self._sha256_file(binary_path)
            if actual_sha != binary_sha256:
                raise ValueError(
                    "GENTS_BINARY_SHA256 mismatch: "
                    f"expected={binary_sha256} actual={actual_sha}"
                )
        upload_path = self._REMOTE_BINARY_UPLOAD
        await environment.upload_file(binary_path, upload_path)
        await self._install_binary_with_loader(environment, upload_path)

    async def _try_in_container_release_fetch(
        self,
        environment: BaseEnvironment,
        release_url: str,
        binary_sha256: str | None,
    ) -> bool:
        if not release_url.startswith(("https://", "http://")):
            return False
        fetch_script = (
            "PY=''\n"
            "for cand in /opt/fhe-proxy/venv/bin/python \"$(command -v python3 2>/dev/null || true)\" \"$(command -v python 2>/dev/null || true)\"; do\n"
            "  if [ -n \"$cand\" ] && [ -x \"$cand\" ]; then PY=\"$cand\"; break; fi\n"
            "done\n"
            "if [ -z \"$PY\" ]; then exit 127; fi\n"
            "exec \"$PY\" - "
            f"{shlex.quote(release_url)} "
            f"{shlex.quote(self._REMOTE_BINARY_UPLOAD)} "
            f"{shlex.quote(binary_sha256 or '')} "
            f"{shlex.quote(self._REMOTE_CA_BUNDLE)} <<'PYFETCH'\n"
            "import hashlib, os, ssl, sys, tarfile, tempfile, time, urllib.error, urllib.request\n"
            "from pathlib import Path\n"
            "url, dest_str, expected_sha, ca_bundle = sys.argv[1:5]\n"
            "dest = Path(dest_str)\n"
            "ctx = None\n"
            "if url.startswith('https://'):\n"
            "    ca_path = next(\n"
            "        (\n"
            "            p for p in (\n"
            "                os.environ.get('SSL_CERT_FILE'),\n"
            "                os.environ.get('REQUESTS_CA_BUNDLE'),\n"
            "                os.environ.get('CURL_CA_BUNDLE'),\n"
            "                ca_bundle,\n"
            "            )\n"
            "            if p and Path(p).is_file()\n"
            "        ),\n"
            "        None,\n"
            "    )\n"
            "    if ca_path:\n"
            "        ctx = ssl.create_default_context(cafile=ca_path)\n"
            "tmp_dir = Path(tempfile.mkdtemp(prefix='gents-release-'))\n"
            "tarball = tmp_dir / 'gents.tar.gz'\n"
            "try:\n"
            "    actual_sha = ''\n"
            "    for attempt in range(1, 6):\n"
            "        try:\n"
            "            req = urllib.request.Request(url, headers={'User-Agent': 'gents-harbor-agent'})\n"
            "            digest = hashlib.sha256()\n"
            "            with urllib.request.urlopen(req, context=ctx, timeout=300) as resp, tarball.open('wb') as out:\n"
            "                while True:\n"
            "                    chunk = resp.read(1024 * 1024)\n"
            "                    if not chunk:\n"
            "                        break\n"
            "                    digest.update(chunk)\n"
            "                    out.write(chunk)\n"
            "            actual_sha = digest.hexdigest()\n"
            "            break\n"
            "        except (urllib.error.URLError, TimeoutError, OSError) as exc:\n"
            "            if attempt == 5:\n"
            "                raise\n"
            "            time.sleep(min(2 ** attempt, 16))\n"
            "    if expected_sha and actual_sha != expected_sha:\n"
            "        print(f'GENTS_BINARY_SHA256 mismatch: expected={expected_sha} actual={actual_sha}', file=sys.stderr)\n"
            "        sys.exit(42)\n"
            "    with tarfile.open(tarball, 'r:gz') as archive:\n"
            "        member = next((m for m in archive.getmembers() if m.isfile() and Path(m.name).name == 'gents'), None)\n"
            "        if member is None:\n"
            "            print(f'Release tarball did not contain a gents binary: {url}', file=sys.stderr)\n"
            "            sys.exit(43)\n"
            "        src = archive.extractfile(member)\n"
            "        if src is None:\n"
            "            print(f'Failed to read gents binary from release tarball: {url}', file=sys.stderr)\n"
            "            sys.exit(43)\n"
            "        dest.parent.mkdir(parents=True, exist_ok=True)\n"
            "        with src, dest.open('wb') as out:\n"
            "            while True:\n"
            "                chunk = src.read(1024 * 1024)\n"
            "                if not chunk:\n"
            "                    break\n"
            "                out.write(chunk)\n"
            "    dest.chmod(0o755)\n"
            "finally:\n"
            "    try:\n"
            "        if tarball.exists():\n"
            "            tarball.unlink()\n"
            "        tmp_dir.rmdir()\n"
            "    except OSError:\n"
            "        pass\n"
            "PYFETCH\n"
        )
        result = await environment.exec(command=fetch_script, user="root", timeout_sec=600)
        if result.return_code == 0:
            return True
        if result.return_code == 42:
            raise ValueError(
                (result.stderr or result.stdout or "GENTS_BINARY_SHA256 mismatch").strip()
            )
        if result.return_code == 43:
            raise RuntimeError(
                (
                    result.stderr
                    or result.stdout
                    or f"Release tarball did not contain a gents binary: {release_url}"
                ).strip()
            )
        self.logger.warning(
            "In-container release fetch failed (exit %s); falling back to host download + upload: %s",
            result.return_code,
            (result.stderr or result.stdout or "").strip(),
        )
        return False

    async def _install_release_binary(
        self, environment: BaseEnvironment, release_url: str
    ) -> None:
        binary_sha256 = self._validate_sha256(
            "GENTS_BINARY_SHA256", self._env("GENTS_BINARY_SHA256")
        )
        if await self._try_in_container_release_fetch(
            environment, release_url, binary_sha256
        ):
            await self._install_binary_with_loader(
                environment, self._REMOTE_BINARY_UPLOAD
            )
            return
        with tempfile.TemporaryDirectory(prefix="gents-harbor-release-") as temp_dir:
            tarball = self._download_verified(
                release_url,
                Path(temp_dir) / "gents.tar.gz",
                expected_sha256=binary_sha256,
                sha_env_name="GENTS_BINARY_SHA256",
            )
            extracted = Path(temp_dir) / "gents"
            with tarfile.open(tarball, "r:gz") as archive:
                member = next(
                    (
                        item
                        for item in archive.getmembers()
                        if item.isfile() and Path(item.name).name == "gents"
                    ),
                    None,
                )
                if member is None:
                    raise RuntimeError(
                        f"Release tarball did not contain a gents binary: {release_url}"
                    )
                source = archive.extractfile(member)
                if source is None:
                    raise RuntimeError(
                        f"Failed to read gents binary from release tarball: {release_url}"
                    )
                with source, extracted.open("wb") as out:
                    while True:
                        chunk = source.read(1024 * 1024)
                        if not chunk:
                            break
                        out.write(chunk)
            extracted.chmod(0o755)
            await environment.upload_file(extracted, self._REMOTE_BINARY_UPLOAD)
        await self._install_binary_with_loader(environment, self._REMOTE_BINARY_UPLOAD)

    async def setup(self, environment: BaseEnvironment) -> None:
        await self._install_ca_bundle(environment)

        binary_path = self._env("GENTS_BINARY_PATH")
        release_url = self._env("GENTS_RELEASE_URL")
        if binary_path:
            await self._install_uploaded_binary(environment, Path(binary_path))
        elif release_url:
            await self._install_release_binary(environment, release_url)
        else:
            raise ValueError(
                "Set GENTS_BINARY_PATH to a host Linux gents binary or "
                "GENTS_RELEASE_URL to a gents Linux release tarball"
            )

        # An explicit glibc loader becomes /proc/self/exe, so the server names
        # this shim with --fs-runner instead of its own executable.
        install_fs_runner = (
            f"printf '%s\\n' '#!/bin/sh' "
            f"'exec {self._REMOTE_BINARY} __native-fs-runner \"$@\"' "
            f"> {self._REMOTE_FS_RUNNER} && chmod 0755 {self._REMOTE_FS_RUNNER}"
        )
        result = await environment.exec(command=install_fs_runner, user="root")
        self._require_success("install Gents native filesystem runner", result)

        if not self._RUNNER_SOURCE.is_file():
            raise FileNotFoundError(f"Harbor runner is missing: {self._RUNNER_SOURCE}")
        runner_upload = self._REMOTE_RUNNER_UPLOAD
        await environment.upload_file(self._RUNNER_SOURCE, runner_upload)
        install_runner = (
            f"mkdir -p /usr/local/bin && "
            f"cp {shlex.quote(runner_upload)} {shlex.quote(self._REMOTE_RUNNER)} && "
            f"chmod 0755 {shlex.quote(self._REMOTE_RUNNER)} && "
            f"rm -f {shlex.quote(runner_upload)}"
        )
        result = await environment.exec(command=install_runner, user="root")
        self._require_success(install_runner, result)

        version_result = await environment.exec(command=f"{self._REMOTE_BINARY} runtime version")
        self._require_success("gents runtime version", version_result)
        detected_version = (version_result.stdout or "").strip()
        if detected_version:
            self.logger.debug("Installed %s", detected_version)

        help_result = await environment.exec(
            command=f"{self._REMOTE_BINARY} utils debug trace project --help"
        )
        self._require_success("gents utils debug trace project --help", help_result)
        help_text = f"{help_result.stdout or ''}\n{help_result.stderr or ''}"
        if "atif" not in help_text or "native-json" not in help_text:
            raise RuntimeError(
                "The installed Gents binary does not include Harbor ATIF support; "
                "build this branch or use a release containing PR #988"
            )

        fs_runner_result = await environment.exec(
            command=f"{self._REMOTE_FS_RUNNER} --self-test"
        )
        self._require_success("gents native filesystem runner self-test", fs_runner_result)

    async def _resolve_tool_root(self, environment: BaseEnvironment) -> str:
        configured = self._env("GENTS_TOOL_ROOT", "/app") or "/app"
        if configured != "auto":
            return configured
        pwd_result = await environment.exec(command="pwd")
        self._require_success("resolve task working directory", pwd_result)
        lines = [
            line.strip()
            for line in (pwd_result.stdout or "").splitlines()
            if line.strip()
        ]
        detected = lines[-1] if lines else ""
        if detected.startswith("/") and detected != "/":
            return detected
        return "/app"

    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        if not self.model_name:
            raise ValueError("Harbor --model is required for the Gents agent")

        model_name = self._env("GENTS_MODEL", self.model_name) or self.model_name
        inference_url = self._env("GENTS_INFERENCE_URL") or self._env(
            "OPENAI_BASE_URL"
        )
        if not inference_url:
            raise ValueError(
                "Set GENTS_INFERENCE_URL or OPENAI_BASE_URL to the OpenAI-compatible "
                "inference endpoint, including /v1"
            )
        max_total = self._env("GENTS_MAX_TOTAL")
        requested_max_total = self._parse_max_total(max_total)

        session_slug = re.sub(r"[^A-Za-z0-9_.-]+", "-", self.session_id or "trial")
        # Per-run suffix: a cancelled attempt must never leave the next retry
        # contending on the same persistent store.
        run_slug = f"{session_slug}-{uuid.uuid4().hex[:12]}"
        instruction_path = f"/tmp/gents-harbor-{run_slug}.instruction.md"
        with tempfile.TemporaryDirectory(prefix="gents-harbor-instruction-") as temp_dir:
            local_instruction = Path(temp_dir) / "instruction.md"
            local_instruction.write_text(instruction)
            await environment.upload_file(local_instruction, instruction_path)

        chmod_result = await environment.exec(
            command=f"chmod 0644 {shlex.quote(instruction_path)}", user="root"
        )
        self._require_success("prepare Gents instruction", chmod_result)

        request_timeout = int(self._env("GENTS_REQUEST_TIMEOUT_SECS", "86400") or 86400)
        tool_root = await self._resolve_tool_root(environment)
        prepare_tool_root = (
            f"mkdir -p {shlex.quote(tool_root)} && chmod 0755 {shlex.quote(tool_root)}"
        )
        prepare_result = await environment.exec(
            command=prepare_tool_root,
            cwd="/",
            user="root",
        )
        self._require_success("prepare Gents tool root", prepare_result)
        api_key = (
            self._env("GENTS_API_KEY")
            or self._env("OPENAI_API_KEY")
            or "no-key"
        )
        run_env = {
            "GENTS_BINARY": self._REMOTE_BINARY,
            "GENTS_FS_RUNNER": self._REMOTE_FS_RUNNER,
            "GENTS_HOME": f"/tmp/gents-harbor-{run_slug}",
            "GENTS_INSTRUCTION_FILE": instruction_path,
            "GENTS_INFERENCE_URL": inference_url.rstrip("/"),
            "GENTS_MODEL": model_name,
            "GENTS_TEMPERATURE": self._env("GENTS_TEMPERATURE", "1.0") or "1.0",
            "GENTS_TOP_P": self._env("GENTS_TOP_P", "0.95") or "0.95",
            "GENTS_TOP_K": self._env("GENTS_TOP_K", "") or "",
            "GENTS_SEED": self._env("GENTS_SEED", "") or "",
            "GENTS_REASONING_EFFORT": self._env(
                "GENTS_REASONING_EFFORT", "max"
            )
            or "max",
            # Harbor treats agent-env names containing TOKEN as secrets and
            # rewrites their values in downloaded artifacts, corrupting JSON.
            "GENTS_MAX_OUTPUT": self._env("GENTS_MAX_OUTPUT", "393216") or "393216",
            "GENTS_MAX_TOTAL": max_total,
            "GENTS_CONTEXT_WINDOW": self._env("GENTS_CONTEXT_WINDOW", "458752")
            or "458752",
            "GENTS_MAX_TURNS": self._env("GENTS_MAX_TURNS", "1000") or "1000",
            "GENTS_RETRY_MAX_TRANSPORT": self._env(
                "GENTS_RETRY_MAX_TRANSPORT", "3"
            )
            or "3",
            "GENTS_REQUEST_TIMEOUT_SECS": str(request_timeout),
            "GENTS_PROVIDER_IDLE_TIMEOUT_SECS": self._env(
                "GENTS_PROVIDER_IDLE_TIMEOUT_SECS", ""
            )
            or "",
            "GENTS_COMMAND_TIMEOUT_SECS": self._env(
                "GENTS_COMMAND_TIMEOUT_SECS", "600"
            )
            or "600",
            "GENTS_COMMAND_TIMEOUT_MAX_SECS": self._env(
                "GENTS_COMMAND_TIMEOUT_MAX_SECS", "3600"
            )
            or "3600",
            "GENTS_SERVER_STARTUP_TIMEOUT_SECS": self._env(
                "GENTS_SERVER_STARTUP_TIMEOUT_SECS", "300"
            )
            or "300",
            "GENTS_TOOL_ROOT": tool_root,
            "GENTS_ENGINEER": self._env("GENTS_ENGINEER", "0") or "0",
            "GENTS_NO_DEFAULT_PACKS": self._env("GENTS_NO_DEFAULT_PACKS", "0") or "0",
            "GENTS_ENABLE_CORE_PACKS": self._env("GENTS_ENABLE_CORE_PACKS", "") or "",
            "GENTS_API_KEY": api_key,
            "GENTS_FALLBACK_CA_BUNDLE": self._REMOTE_CA_BUNDLE,
        }
        result = await environment.exec(
            command=self._REMOTE_RUNNER,
            cwd=run_env["GENTS_TOOL_ROOT"],
            env=run_env,
            timeout_sec=request_timeout + 180,
        )
        runner_error: BaseException | None = None
        try:
            # Classify while GENTS_HOME still exists (failure trap projects
            # partial traces and captures diagnostics).
            self._require_success(self._REMOTE_RUNNER, result)
        except BaseException as error:
            runner_error = error
        cleanup_files = [
            self._REMOTE_BINARY,
            self._REMOTE_REAL_BINARY,
            self._REMOTE_BINARY_UPLOAD,
            self._REMOTE_FS_RUNNER,
            self._REMOTE_RUNNER,
            self._REMOTE_RUNNER_UPLOAD,
            self._REMOTE_CA_BUNDLE,
            self._REMOTE_GLIBC_BUNDLE,
            instruction_path,
        ]
        cleanup_dirs = [self._REMOTE_GLIBC_DIR, run_env["GENTS_HOME"]]
        cleanup_command = (
            "rm -f "
            + " ".join(shlex.quote(path) for path in cleanup_files)
            + "\nrm -rf "
            + " ".join(shlex.quote(path) for path in cleanup_dirs)
        )
        cleanup_result = await environment.exec(
            command=cleanup_command,
            cwd="/",
            user="root",
        )
        if cleanup_result.return_code != 0:
            self.logger.warning(
                "Failed to remove temporary Gents runtime artifacts: %s",
                (cleanup_result.stderr or cleanup_result.stdout or "").strip(),
            )
        if runner_error is not None:
            raise runner_error

        # Harbor 0.20.0 only invokes the post-run projection after syncing logs
        # when AgentContext.is_empty(); populating context here would suppress
        # the complete ATIF import.
        persisted_result = await environment.exec(
            command=f"cat {shlex.quote(self._REMOTE_PERSISTED_REQUEST)}"
        )
        self._require_success("read persisted Gents request", persisted_result)
        try:
            persisted_snapshot = json.loads(persisted_result.stdout or "")
        except (TypeError, ValueError) as error:
            raise RuntimeError("Gents emitted invalid persisted request JSON") from error
        if not isinstance(persisted_snapshot, dict):
            raise RuntimeError("Gents emitted non-object persisted request JSON")
        persisted_request = persisted_snapshot.get("request") or {}
        persisted_max_total = self._persisted_request_value(
            persisted_request, "max_total_tokens"
        )
        if persisted_max_total != requested_max_total:
            raise RuntimeError(
                "Gents aggregate token-budget persistence mismatch: "
                f"requested={requested_max_total!r} persisted={persisted_max_total!r}"
            )

    def populate_context_post_run(self, context: AgentContext) -> None:
        trajectory_path = self.logs_dir / "trajectory.json"
        trajectory: dict[str, Any] = {}
        if not trajectory_path.is_file():
            self.logger.warning("Gents did not emit %s", trajectory_path)
        else:
            try:
                parsed_trajectory = json.loads(trajectory_path.read_text())
                if isinstance(parsed_trajectory, dict):
                    trajectory = parsed_trajectory
            except (OSError, json.JSONDecodeError):
                self.logger.exception("Failed to read Gents ATIF trajectory")

        request = self._read_json_object(self.logs_dir / "request.json")
        outcome = self._read_json_object(self.logs_dir / "gents-outcome.json")
        response = self._read_json_object(self.logs_dir / "response.json")
        diagnostic = self._read_json_object(self.logs_dir / "gents-diagnostic.json")
        server_exit = self._read_json_object(self.logs_dir / "gents-server-exit.json")
        persisted_snapshot = self._read_json_object(
            self.logs_dir / "request-persisted.json"
        )
        profile = self._read_json_object(self.logs_dir / "gents-profile.json")
        init = self._read_json_object(self.logs_dir / "gents-init.json")
        self._populate_context_from_artifacts(
            context,
            trajectory=trajectory,
            request=request,
            outcome=outcome,
            response=response,
            diagnostic=diagnostic,
            server_exit=server_exit,
            persisted_snapshot=persisted_snapshot,
            profile=profile,
            init=init,
        )

    def _read_json_object(self, path: Path) -> dict[str, Any]:
        if not path.is_file():
            return {}
        try:
            parsed = json.loads(path.read_text())
        except (OSError, ValueError):
            self.logger.warning("Failed to read %s", path, exc_info=True)
            return {}
        return parsed if isinstance(parsed, dict) else {}

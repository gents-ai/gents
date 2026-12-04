"""Generate and validate a Gents-only Harbor job for FrontierHarness Eval v1.1.

    python3 scripts/harbor/frontierharness_job.py \
      --model kimi-k3 \
      --glibc-bundle /abs/path/to/gents-glibc-bookworm-x86_64.tar.gz \
      --glibc-bundle-sha256 <64-hex> \
      --out /tmp/gents-frontierharness-smoke.json

Upstream's `scripts/run_baseten_eval.py` narrows tasks and attempts with `--tasks`
and `--attempts`, but keeps every configured harness selected and silently drops
agents whose uploads are missing. This generator emits a Harbor job containing
exactly `scripts.harbor.gents_agent:GentsAgent`, pins the upstream runner SHA,
dataset version, Harbor lockfile digest, Gents release checksum, and matching
glibc loader bundle, and refuses paid multi-task/multi-attempt runs unless
`--allow-full-run` is explicitly passed.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
from datetime import datetime
from pathlib import Path
from typing import Any

UPSTREAM_REPO = "https://github.com/frontier-harness-eval/eval.git"
UPSTREAM_SHA = "84a29789534af5b316df642be279c23c84caa2e4"
UPSTREAM_UV_LOCK_SHA256 = (
    "0c212e438a3e8b829f2f0f42d8f3d617d291a93865c0e00e2c3db7955c084898"
)

DATASET_NAME = "frontier-harness-eval/frontier-harness-eval"
DATASET_VERSION = "v1.1.0"
EXPECTED_BASETEN_BASE_URL = "https://inference.baseten.co/v1"
LOOPBACK_PROXY_URL = "http://127.0.0.1:4011/v1"
STORAGE_MB = 32768

GENTS_AGENT_IMPORT_PATH = "gents_agent:GentsAgent"
ALLOWED_GENTS_IMPORT_PATHS = (
    "gents_agent:GentsAgent",
    "scripts.harbor.gents_agent:GentsAgent",
)
RUNTA_ENV_IMPORT_PATH = "adapters.runta_provider:ManagedProviderEnvironment"

GENTS_DEFAULT_VERSION = "1.0.0-rc4"
GENTS_DEFAULT_RELEASE_URL = (
    "https://github.com/gents-ai/gents/releases/download/"
    "v1.0.0-rc4/gents-x86_64-unknown-linux-gnu.tar.gz"
)
GENTS_DEFAULT_RELEASE_SHA256 = (
    "263be122515fc9269d8c38df9fbe37bcd5aac3e8f0728a87849b1c006b663ae6"
)

MODELS: dict[str, str] = {
    "glm-5.3": "zai-org/GLM-5.3",
    "glm-5.3-flash": "zai-org/GLM-5.3-Flash",
    "deepseek-v4.1-flash-1017": "deepseek-ai/DeepSeek-V4.1-Flash-1017",
    "muse-spark-open": "meta-models/muse-spark-open",
    "kimi-k3": "moonshotai/Kimi-K3",
}

DEFAULT_SMOKE_TASKS = ("*/fix-git",)
DEFAULT_MAX_OUTPUT = 131072
DEFAULT_CONTEXT_WINDOW = 262144
DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS = 900
DEFAULT_MAX_TOTAL = "unlimited"


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _validate_sha256(name: str, value: str) -> str:
    if not re.fullmatch(r"[0-9a-fA-F]{64}", value):
        raise ValueError(f"{name} must be a 64-character hex SHA-256 digest")
    return value.lower()


def verify_upstream_checkout(checkout: Path) -> dict[str, str]:
    """Fail-closed check that an upstream FrontierHarness checkout matches the pins."""
    if not checkout.is_dir():
        raise ValueError(f"Upstream checkout is not a directory: {checkout}")
    rev = subprocess.run(
        ["git", "-C", str(checkout), "rev-parse", "HEAD"],
        text=True,
        capture_output=True,
        check=False,
    )
    if rev.returncode != 0:
        raise RuntimeError(f"git rev-parse failed in {checkout}: {rev.stderr.strip()}")
    actual_sha = rev.stdout.strip()
    if actual_sha != UPSTREAM_SHA:
        raise ValueError(
            f"Upstream FrontierHarness SHA mismatch: expected={UPSTREAM_SHA} actual={actual_sha}"
        )
    uv_lock = checkout / "uv.lock"
    if not uv_lock.is_file():
        raise FileNotFoundError(f"Upstream uv.lock missing: {uv_lock}")
    actual_lock_sha = _sha256_file(uv_lock)
    if actual_lock_sha != UPSTREAM_UV_LOCK_SHA256:
        raise ValueError(
            "Upstream uv.lock SHA-256 mismatch: "
            f"expected={UPSTREAM_UV_LOCK_SHA256} actual={actual_lock_sha}"
        )
    return {"upstream_sha": actual_sha, "uv_lock_sha256": actual_lock_sha}


def build_gents_frontierharness_job(
    *,
    model_alias: str,
    job_name: str,
    tasks: tuple[str, ...] = DEFAULT_SMOKE_TASKS,
    attempts: int = 1,
    allow_full_run: bool = False,
    gents_version: str = GENTS_DEFAULT_VERSION,
    release_url: str | None = GENTS_DEFAULT_RELEASE_URL,
    binary_path: Path | None = None,
    binary_sha256: str = GENTS_DEFAULT_RELEASE_SHA256,
    glibc_bundle_path: Path | None = None,
    glibc_bundle_url: str | None = None,
    glibc_bundle_sha256: str | None = None,
    max_total: str = DEFAULT_MAX_TOTAL,
    max_output: int = DEFAULT_MAX_OUTPUT,
    context_window: int = DEFAULT_CONTEXT_WINDOW,
    provider_idle_timeout_secs: int = DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS,
    persona: str = "engineer",
    enable_core_packs: tuple[str, ...] = (),
    no_default_packs: bool = False,
    n_concurrent_trials: int = 1,
) -> dict[str, Any]:
    if model_alias not in MODELS:
        raise ValueError(
            f"Unknown Baseten model alias {model_alias!r}; expected one of {sorted(MODELS)}"
        )
    if attempts <= 0:
        raise ValueError("attempts must be a positive integer")
    is_full_or_paid_batch = (not tasks) or attempts > 1 or len(tasks) > 1
    if is_full_or_paid_batch and not allow_full_run:
        raise ValueError(
            "Refusing multi-task or multi-attempt paid run without --allow-full-run "
            f"(tasks={tasks!r}, attempts={attempts})"
        )
    if bool(binary_path) == bool(release_url):
        raise ValueError("Set exactly one of binary_path or release_url")
    if bool(glibc_bundle_path) == bool(glibc_bundle_url):
        raise ValueError(
            "Set exactly one of glibc_bundle_path or glibc_bundle_url for musl/glibc portability"
        )
    if not glibc_bundle_sha256:
        raise ValueError("glibc_bundle_sha256 is required to pin the loader bundle")

    if persona not in ("engineer", "minimal"):
        raise ValueError(f"persona must be 'engineer' or 'minimal'; got {persona!r}")
    if enable_core_packs and persona != "engineer":
        raise ValueError("enable_core_packs requires persona='engineer'")
    if no_default_packs and persona != "engineer":
        raise ValueError("no_default_packs requires persona='engineer'")
    normalized_binary_sha = _validate_sha256("binary_sha256", binary_sha256)
    normalized_bundle_sha = _validate_sha256("glibc_bundle_sha256", glibc_bundle_sha256)

    agent_env: dict[str, str] = {
        "OPENAI_API_KEY": "${PROVIDER_STUB_KEY}",
        "OPENAI_BASE_URL": LOOPBACK_PROXY_URL,
        "GENTS_VERSION": gents_version,
        "GENTS_MODEL": model_alias,
        "GENTS_BINARY_SHA256": normalized_binary_sha,
        "GENTS_GLIBC_BUNDLE_SHA256": normalized_bundle_sha,
        "GENTS_MAX_TOTAL": max_total,
        "GENTS_MAX_OUTPUT": str(max_output),
        "GENTS_CONTEXT_WINDOW": str(context_window),
        "GENTS_REASONING_EFFORT": "max",
        "GENTS_PROVIDER_IDLE_TIMEOUT_SECS": str(provider_idle_timeout_secs),
        "GENTS_TOOL_ROOT": "auto",
        "GENTS_ENGINEER": "1" if persona == "engineer" else "0",
    }
    if no_default_packs:
        agent_env["GENTS_NO_DEFAULT_PACKS"] = "1"
    if enable_core_packs:
        agent_env["GENTS_ENABLE_CORE_PACKS"] = ",".join(enable_core_packs)

    if binary_path is not None:
        resolved_binary = binary_path.resolve()
        if not resolved_binary.is_file():
            raise FileNotFoundError(f"Gents binary not found: {resolved_binary}")
        actual_binary_sha = _sha256_file(resolved_binary)
        if actual_binary_sha != normalized_binary_sha:
            raise ValueError(
                "Gents binary SHA-256 mismatch: "
                f"expected={normalized_binary_sha} actual={actual_binary_sha}"
            )
        agent_env["GENTS_BINARY_PATH"] = str(resolved_binary)
    else:
        assert release_url is not None
        agent_env["GENTS_RELEASE_URL"] = release_url

    if glibc_bundle_path is not None:
        resolved_bundle = glibc_bundle_path.resolve()
        if not resolved_bundle.is_file():
            raise FileNotFoundError(
                f"Gents glibc loader bundle not found: {resolved_bundle}"
            )
        actual_bundle_sha = _sha256_file(resolved_bundle)
        if actual_bundle_sha != normalized_bundle_sha:
            raise ValueError(
                "Gents glibc bundle SHA-256 mismatch: "
                f"expected={normalized_bundle_sha} actual={actual_bundle_sha}"
            )
        agent_env["GENTS_GLIBC_BUNDLE_PATH"] = str(resolved_bundle)
    else:
        assert glibc_bundle_url is not None
        agent_env["GENTS_GLIBC_BUNDLE_URL"] = glibc_bundle_url

    dataset: dict[str, Any] = {
        "name": DATASET_NAME,
        "version": DATASET_VERSION,
    }
    if tasks:
        dataset["task_names"] = list(tasks)

    config: dict[str, Any] = {
        "job_name": job_name,
        "n_attempts": attempts,
        "n_concurrent_trials": n_concurrent_trials,
        "environment_build_timeout_multiplier": 2.0,
        "environment": {
            "import_path": RUNTA_ENV_IMPORT_PATH,
            "kwargs": {
                "expected_base_url": EXPECTED_BASETEN_BASE_URL,
                "upstream_model": MODELS[model_alias],
                "startup_timeout_sec": 600,
            },
            "override_storage_mb": STORAGE_MB,
        },
        "datasets": [dataset],
        "agents": [
            {
                "import_path": GENTS_AGENT_IMPORT_PATH,
                "model_name": f"openai/{model_alias}",
                "override_setup_timeout_sec": 1200,
                "env": agent_env,
            }
        ],
    }
    assert_gents_only_job(config, expected_model_alias=model_alias)
    return config


def assert_gents_only_job(
    config: dict[str, Any], *, expected_model_alias: str | None = None
) -> None:
    """Assert that a Harbor job config runs exactly Gents on FrontierHarness."""
    agents = config.get("agents")
    if not isinstance(agents, list) or len(agents) != 1:
        raise AssertionError(
            f"Generated Harbor job must contain exactly 1 agent (Gents); got {len(agents) if isinstance(agents, list) else type(agents).__name__}"
        )
    agent = agents[0]
    if agent.get("import_path") not in ALLOWED_GENTS_IMPORT_PATHS:
        raise AssertionError(
            f"Generated Harbor job agent must be one of {ALLOWED_GENTS_IMPORT_PATHS!r}; got {agent.get('import_path')!r}"
        )
    env = agent.get("env") or {}
    if env.get("OPENAI_BASE_URL") != LOOPBACK_PROXY_URL:
        raise AssertionError(
            f"Gents agent must target loopback proxy {LOOPBACK_PROXY_URL!r}; got {env.get('OPENAI_BASE_URL')!r}"
        )
    if env.get("GENTS_TOOL_ROOT") != "auto":
        raise AssertionError(
            f"Gents agent must use task working directory (GENTS_TOOL_ROOT='auto'); got {env.get('GENTS_TOOL_ROOT')!r}"
        )
    if expected_model_alias is not None and env.get("GENTS_MODEL") != expected_model_alias:
        raise AssertionError(
            f"Gents model alias mismatch: expected={expected_model_alias!r} actual={env.get('GENTS_MODEL')!r}"
        )
    _validate_sha256("GENTS_BINARY_SHA256", str(env.get("GENTS_BINARY_SHA256") or ""))
    _validate_sha256(
        "GENTS_GLIBC_BUNDLE_SHA256", str(env.get("GENTS_GLIBC_BUNDLE_SHA256") or "")
    )
    if not (env.get("GENTS_RELEASE_URL") or env.get("GENTS_BINARY_PATH")):
        raise AssertionError("Gents agent must pin GENTS_RELEASE_URL or GENTS_BINARY_PATH")
    if not (env.get("GENTS_GLIBC_BUNDLE_PATH") or env.get("GENTS_GLIBC_BUNDLE_URL")):
        raise AssertionError(
            "Gents agent must pin GENTS_GLIBC_BUNDLE_PATH or GENTS_GLIBC_BUNDLE_URL"
        )

    environment = config.get("environment") or {}
    if environment.get("import_path") != RUNTA_ENV_IMPORT_PATH:
        raise AssertionError(
            f"Environment must use {RUNTA_ENV_IMPORT_PATH!r}; got {environment.get('import_path')!r}"
        )
    if environment.get("override_storage_mb") != STORAGE_MB:
        raise AssertionError(
            f"Environment must pin override_storage_mb={STORAGE_MB}; got {environment.get('override_storage_mb')!r}"
        )

    datasets = config.get("datasets") or []
    if len(datasets) != 1 or datasets[0].get("name") != DATASET_NAME or datasets[0].get("version") != DATASET_VERSION:
        raise AssertionError(
            f"Job must pin dataset {DATASET_NAME}@{DATASET_VERSION}; got {datasets!r}"
        )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", choices=tuple(MODELS), default="kimi-k3")
    parser.add_argument(
        "--tasks",
        nargs="*",
        default=list(DEFAULT_SMOKE_TASKS),
        help="Task glob patterns (default: */fix-git). Pass empty --tasks with --allow-full-run for all 62 tasks.",
    )
    parser.add_argument("--attempts", type=int, default=1)
    parser.add_argument("--allow-full-run", action="store_true")
    parser.add_argument("--job-name")
    parser.add_argument("--gents-version", default=GENTS_DEFAULT_VERSION)
    parser.add_argument("--release-url", default=GENTS_DEFAULT_RELEASE_URL)
    parser.add_argument("--binary-path", type=Path)
    parser.add_argument("--binary-sha256", default=GENTS_DEFAULT_RELEASE_SHA256)
    parser.add_argument("--glibc-bundle", type=Path)
    parser.add_argument("--glibc-bundle-url")
    parser.add_argument("--glibc-bundle-sha256", required=True)
    parser.add_argument("--max-total", default=DEFAULT_MAX_TOTAL)
    parser.add_argument("--max-output", type=int, default=DEFAULT_MAX_OUTPUT)
    parser.add_argument("--context-window", type=int, default=DEFAULT_CONTEXT_WINDOW)
    parser.add_argument(
        "--provider-idle-timeout-secs",
        type=int,
        default=DEFAULT_PROVIDER_IDLE_TIMEOUT_SECS,
    )
    parser.add_argument(
        "--persona",
        choices=("engineer", "minimal"),
        default="engineer",
        help="Agent persona: 'engineer' (gents init --engineer with core packs including script) or 'minimal' (bare gents init).",
    )
    parser.add_argument(
        "--enable-core-pack",
        action="append",
        default=[],
        help="Additional Engineer core pack to enable via `gents config pack starter --enable` (repeatable, e.g. gents/dynamic_workflows).",
    )
    parser.add_argument(
        "--no-default-packs",
        action="store_true",
        help="With --persona engineer: pass --no-default-packs to gents init.",
    )
    parser.add_argument("--n-concurrent-trials", type=int, default=1)
    parser.add_argument(
        "--verify-upstream-checkout",
        type=Path,
        help="Optional local clone of frontier-harness-eval/eval to verify against pinned SHA and uv.lock",
    )
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args(argv)

    if args.verify_upstream_checkout is not None:
        verify_upstream_checkout(args.verify_upstream_checkout)

    release_url = None if args.binary_path is not None else args.release_url
    job_name = (
        args.job_name
        or f"gents-fhe-{args.persona}-{args.model}-{datetime.now().strftime('%Y%m%d-%H%M%S')}"
    )
    config = build_gents_frontierharness_job(
        model_alias=args.model,
        job_name=job_name,
        tasks=tuple(args.tasks),
        attempts=args.attempts,
        allow_full_run=args.allow_full_run,
        gents_version=args.gents_version,
        release_url=release_url,
        binary_path=args.binary_path,
        binary_sha256=args.binary_sha256,
        glibc_bundle_path=args.glibc_bundle,
        glibc_bundle_url=args.glibc_bundle_url,
        glibc_bundle_sha256=args.glibc_bundle_sha256,
        max_total=args.max_total,
        max_output=args.max_output,
        context_window=args.context_window,
        provider_idle_timeout_secs=args.provider_idle_timeout_secs,
        persona=args.persona,
        enable_core_packs=tuple(args.enable_core_pack),
        no_default_packs=args.no_default_packs,
        n_concurrent_trials=args.n_concurrent_trials,
    )
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")
    print(
        f"wrote Gents-only FrontierHarness job to {args.out} "
        f"(model={args.model}, tasks={args.tasks or ['ALL(62)']}, attempts={args.attempts})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())

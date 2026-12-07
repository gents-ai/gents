"""Unit tests for the Gents-only FrontierHarness job generator."""

from __future__ import annotations

import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(_REPO_ROOT))

from scripts.harbor.frontierharness_job import (  # noqa: E402
    DATASET_NAME,
    DATASET_VERSION,
    GENTS_AGENT_IMPORT_PATH,
    GENTS_DEFAULT_RELEASE_SHA256,
    GENTS_DEFAULT_RELEASE_URL,
    LOOPBACK_PROXY_URL,
    RUNTA_ENV_IMPORT_PATH,
    UPSTREAM_SHA,
    UPSTREAM_UV_LOCK_SHA256,
    assert_gents_only_job,
    build_gents_frontierharness_job,
    main,
    verify_upstream_checkout,
)


class FrontierHarnessJobTest(unittest.TestCase):
    def test_generates_single_agent_smoke_job_with_pinned_checksums(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            bundle = Path(temp_dir) / "gents-glibc-bookworm-x86_64.tar.gz"
            bundle.write_bytes(b"glibc-bundle-bytes")
            bundle_sha = hashlib.sha256(b"glibc-bundle-bytes").hexdigest()
            out_path = Path(temp_dir) / "job.json"

            exit_code = main(
                [
                    "--model",
                    "kimi-k3",
                    "--glibc-bundle",
                    str(bundle),
                    "--glibc-bundle-sha256",
                    bundle_sha,
                    "--out",
                    str(out_path),
                ]
            )
            self.assertEqual(exit_code, 0)
            config = json.loads(out_path.read_text(encoding="utf-8"))
            assert_gents_only_job(config, expected_model_alias="kimi-k3")

            self.assertEqual(config["n_attempts"], 1)
            self.assertEqual(
                config["datasets"],
                [
                    {
                        "name": DATASET_NAME,
                        "version": DATASET_VERSION,
                        "task_names": ["*/fix-git"],
                    }
                ],
            )
            self.assertEqual(
                config["environment"]["import_path"], RUNTA_ENV_IMPORT_PATH
            )
            self.assertEqual(
                config["environment"]["kwargs"]["upstream_model"], "moonshotai/Kimi-K3"
            )
            self.assertEqual(len(config["agents"]), 1)
            agent = config["agents"][0]
            self.assertEqual(agent["import_path"], GENTS_AGENT_IMPORT_PATH)
            self.assertEqual(agent["model_name"], "openai/kimi-k3")
            env = agent["env"]
            self.assertEqual(env["OPENAI_BASE_URL"], LOOPBACK_PROXY_URL)
            self.assertEqual(env["GENTS_MODEL"], "kimi-k3")
            self.assertEqual(env["GENTS_MAX_TOTAL"], "unlimited")
            self.assertEqual(env["GENTS_MAX_OUTPUT"], "131072")
            self.assertEqual(env["GENTS_TOOL_ROOT"], "auto")
            self.assertEqual(env["GENTS_ENGINEER"], "1")
            self.assertNotIn("GENTS_ENABLE_CORE_PACKS", env)
            self.assertEqual(env["GENTS_RELEASE_URL"], GENTS_DEFAULT_RELEASE_URL)
            self.assertEqual(env["GENTS_BINARY_SHA256"], GENTS_DEFAULT_RELEASE_SHA256)
            self.assertEqual(env["GENTS_GLIBC_BUNDLE_PATH"], str(bundle.resolve()))
            self.assertEqual(env["GENTS_GLIBC_BUNDLE_SHA256"], bundle_sha)

            minimal = build_gents_frontierharness_job(
                model_alias="kimi-k3",
                job_name="minimal-smoke",
                persona="minimal",
                glibc_bundle_path=bundle,
                glibc_bundle_sha256=bundle_sha,
            )
            self.assertEqual(minimal["agents"][0]["env"]["GENTS_ENGINEER"], "0")
            with self.assertRaisesRegex(ValueError, "persona='engineer'"):
                build_gents_frontierharness_job(
                    model_alias="kimi-k3",
                    job_name="bad",
                    persona="minimal",
                    enable_core_packs=("gents/dynamic_workflows",),
                    glibc_bundle_path=bundle,
                    glibc_bundle_sha256=bundle_sha,
                )
            with_wf = build_gents_frontierharness_job(
                model_alias="kimi-k3",
                job_name="engineer-wf",
                persona="engineer",
                enable_core_packs=("gents/dynamic_workflows",),
                glibc_bundle_path=bundle,
                glibc_bundle_sha256=bundle_sha,
            )
            self.assertEqual(
                with_wf["agents"][0]["env"]["GENTS_ENABLE_CORE_PACKS"],
                "gents/dynamic_workflows",
            )

    def test_refuses_paid_batch_without_explicit_flag(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            bundle = Path(temp_dir) / "bundle.tar.gz"
            bundle.write_bytes(b"bundle")
            bundle_sha = hashlib.sha256(b"bundle").hexdigest()

            with self.assertRaisesRegex(ValueError, "--allow-full-run"):
                build_gents_frontierharness_job(
                    model_alias="kimi-k3",
                    job_name="full",
                    tasks=(),
                    attempts=4,
                    glibc_bundle_path=bundle,
                    glibc_bundle_sha256=bundle_sha,
                )

            config = build_gents_frontierharness_job(
                model_alias="kimi-k3",
                job_name="full",
                tasks=(),
                attempts=4,
                allow_full_run=True,
                glibc_bundle_path=bundle,
                glibc_bundle_sha256=bundle_sha,
            )
            assert_gents_only_job(config, expected_model_alias="kimi-k3")
            self.assertEqual(config["n_attempts"], 4)
            self.assertNotIn("task_names", config["datasets"][0])

    def test_refuses_missing_or_mismatched_bundle_instead_of_dropping_agent(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            missing = Path(temp_dir) / "missing.tar.gz"
            with self.assertRaises(FileNotFoundError):
                build_gents_frontierharness_job(
                    model_alias="kimi-k3",
                    job_name="smoke",
                    glibc_bundle_path=missing,
                    glibc_bundle_sha256="a" * 64,
                )

            bundle = Path(temp_dir) / "bundle.tar.gz"
            bundle.write_bytes(b"actual-bytes")
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                build_gents_frontierharness_job(
                    model_alias="kimi-k3",
                    job_name="smoke",
                    glibc_bundle_path=bundle,
                    glibc_bundle_sha256="a" * 64,
                )

    def test_assert_gents_only_job_rejects_extra_or_non_gents_agents(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            bundle = Path(temp_dir) / "bundle.tar.gz"
            bundle.write_bytes(b"bundle")
            bundle_sha = hashlib.sha256(b"bundle").hexdigest()
            config = build_gents_frontierharness_job(
                model_alias="kimi-k3",
                job_name="smoke",
                glibc_bundle_path=bundle,
                glibc_bundle_sha256=bundle_sha,
            )

            multi = json.loads(json.dumps(config))
            multi["agents"].append({"name": "codex"})
            with self.assertRaisesRegex(AssertionError, "exactly 1 agent"):
                assert_gents_only_job(multi)

            empty = json.loads(json.dumps(config))
            empty["agents"] = []
            with self.assertRaisesRegex(AssertionError, "exactly 1 agent"):
                assert_gents_only_job(empty)

            wrong = json.loads(json.dumps(config))
            wrong["agents"][0]["import_path"] = "adapters.command_agent:CommandAgent"
            with self.assertRaisesRegex(AssertionError, GENTS_AGENT_IMPORT_PATH):
                assert_gents_only_job(wrong)

    def test_verify_upstream_checkout_checks_sha_and_lockfile(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            repo = Path(temp_dir)
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            (repo / "uv.lock").write_text("wrong")
            subprocess.run(["git", "add", "uv.lock"], cwd=repo, check=True)
            subprocess.run(
                [
                    "git",
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "-q",
                    "-m",
                    "init",
                ],
                cwd=repo,
                check=True,
            )
            with self.assertRaisesRegex(ValueError, UPSTREAM_SHA):
                verify_upstream_checkout(repo)
            self.assertEqual(len(UPSTREAM_UV_LOCK_SHA256), 64)


if __name__ == "__main__":
    unittest.main()

#!/usr/bin/env python3
"""End-to-end tests for scripts/package-macos-runtime-app.sh and devproof CodeDirectory matching."""

from __future__ import annotations

import os
import plistlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

import macos_code_directory as mcd  # noqa: E402

PACKAGE_SCRIPT = ROOT / "scripts" / "package-macos-runtime-app.sh"


def _run(cmd: list[str], **kwargs) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, check=True, text=True, capture_output=True, **kwargs)


def _compile_fixture(out_bin: Path) -> None:
    src = out_bin.with_suffix(".c")
    src.write_text(
        '#include <stdio.h>\nint main(void) { puts("gents 1.0.0-test (fixture)"); return 0; }\n',
        encoding="utf-8",
    )
    _run(["/usr/bin/clang", "-O2", "-Wl,-reproducible", str(src), "-o", str(out_bin)])
    _run(["codesign", "--remove-signature", str(out_bin)])


@unittest.skipUnless(sys.platform == "darwin", "requires macOS codesign and plutil")
class PackageMacosRuntimeAppTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="gents-runtime-app-test-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def test_cross_team_resigned_runtime_apps_match_devproof_rule(self) -> None:
        raw_bin = self.tmp / "gents"
        _compile_fixture(raw_bin)

        profile_a = self.tmp / "team_a.provisionprofile"
        profile_b = self.tmp / "team_b.provisionprofile"
        profile_a.write_bytes(b"team-a-developer-id-profile-bytes")
        profile_b.write_bytes(b"team-b-completely-different-provisioning-profile-payload-bytes")

        app_a = self.tmp / "a" / "GentsRuntime.app"
        app_b = self.tmp / "b" / "GentsRuntime.app"

        _run(
            [
                "bash",
                str(PACKAGE_SCRIPT),
                "--binary",
                str(raw_bin),
                "--output",
                str(app_a),
                "--version",
                "1.0.0-rc8",
                "--bundle-id",
                "com.source-inc.gents.cli",
                "--sign-identity",
                "-",
                "--team-id",
                "TEAMAAAAAA",
                "--provision-profile",
                str(profile_a),
                "--keychain-access-group",
                "TEAMAAAAAA.com.source-inc.gents",
                "--skip-profile-cms-verify",
            ]
        )
        _run(
            [
                "bash",
                str(PACKAGE_SCRIPT),
                "--binary",
                str(raw_bin),
                "--output",
                str(app_b),
                "--version",
                "1.0.0-rc8",
                "--bundle-id",
                "org.independent-builder.gents.runtime.custom",
                "--sign-identity",
                "-",
                "--team-id",
                "TEAMBBBBBB",
                "--provision-profile",
                str(profile_b),
                "--keychain-access-group",
                "TEAMBBBBBB.org.independent-builder.gents",
                "--skip-profile-cms-verify",
            ]
        )

        # Verify Info.plist canonical metadata (numeric versions stripped of -rc8).
        info_a = plistlib.loads((app_a / "Contents" / "Info.plist").read_bytes())
        self.assertEqual(info_a["CFBundleExecutable"], "gents")
        self.assertEqual(info_a["CFBundleIdentifier"], "com.source-inc.gents.cli")
        self.assertEqual(info_a["CFBundleInfoDictionaryVersion"], "6.0")
        self.assertEqual(info_a["CFBundleShortVersionString"], "1.0.0")
        self.assertEqual(info_a["CFBundleVersion"], "1.0.0")
        self.assertIs(info_a["LSBackgroundOnly"], True)

        # Extract and compare via macos_code_directory.py: different CDHashes, exact rule match!
        rule_a = mcd.extract_build_rule(app_a)
        rule_b = mcd.extract_build_rule(app_b)
        self.assertEqual(rule_a["bundle_kind"], "app")
        self.assertEqual(rule_a["bundle"]["code_resources"]["mode"], "provisionprofile_template")
        self.assertNotEqual(rule_a["cdhash"], rule_b["cdhash"])

        report = mcd.compare_build_rules(rule_a, rule_b)
        self.assertTrue(report["matched"], report)
        self.assertEqual(report["mismatches"], [])

        # Confirm CDhash opt-in entitlement is pinned in DER entitlements.
        keys = [e["key"] for e in rule_a["der_entitlements"]]
        self.assertIn("com.apple.developer.devicecheck.app-attest-opt-in", keys)

    def test_dry_run_adhoc_bundle_without_profile_packages_and_extracts(self) -> None:
        raw_bin = self.tmp / "gents"
        _compile_fixture(raw_bin)
        app = self.tmp / "out" / "GentsRuntime.app"

        _run(
            [
                "bash",
                str(PACKAGE_SCRIPT),
                "--binary",
                str(raw_bin),
                "--output",
                str(app),
                "--version",
                "1.0.0-rc8",
                "--bundle-id",
                "com.source-inc.gents.cli",
                "--sign-identity",
                "-",
                "--timestamp",
                "none",
            ]
        )

        self.assertFalse((app / "Contents" / "embedded.provisionprofile").exists())
        symlink = self.tmp / "out" / "gents"
        os.symlink("GentsRuntime.app/Contents/MacOS/gents", symlink)
        out = _run([str(symlink)])
        self.assertIn("gents 1.0.0-test", out.stdout)

        rule = mcd.extract_build_rule(app)
        self.assertEqual(rule["bundle_kind"], "app")
        self.assertEqual(rule["bundle"]["code_resources"]["mode"], "exact")
        self.assertTrue(mcd.compare_build_rules(rule, rule)["matched"])

    def test_signed_mode_requires_profile_and_rejects_skip_cms_verify(self) -> None:
        raw_bin = self.tmp / "gents"
        _compile_fixture(raw_bin)
        app = self.tmp / "GentsRuntime.app"

        missing_profile = subprocess.run(
            [
                "bash",
                str(PACKAGE_SCRIPT),
                "--binary",
                str(raw_bin),
                "--output",
                str(app),
                "--version",
                "1.0.0-rc8",
                "--bundle-id",
                "com.source-inc.gents.cli",
                "--sign-identity",
                "Developer ID Application: Example (TEAM123456)",
            ],
            text=True,
            capture_output=True,
        )
        self.assertNotEqual(missing_profile.returncode, 0)
        self.assertIn("--provision-profile", missing_profile.stderr)

        dummy_profile = self.tmp / "dummy.provisionprofile"
        dummy_profile.write_bytes(b"not-cms")
        bad_skip = subprocess.run(
            [
                "bash",
                str(PACKAGE_SCRIPT),
                "--binary",
                str(raw_bin),
                "--output",
                str(app),
                "--version",
                "1.0.0-rc8",
                "--bundle-id",
                "com.source-inc.gents.cli",
                "--sign-identity",
                "Developer ID Application: Example (TEAM123456)",
                "--team-id",
                "TEAM123456",
                "--provision-profile",
                str(dummy_profile),
                "--skip-profile-cms-verify",
            ],
            text=True,
            capture_output=True,
        )
        self.assertNotEqual(bad_skip.returncode, 0)
        self.assertIn("--skip-profile-cms-verify", bad_skip.stderr)


if __name__ == "__main__":
    unittest.main()

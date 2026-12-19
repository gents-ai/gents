#!/usr/bin/env python3
"""Unit tests for scripts/check-macos-provisioning.py."""

from __future__ import annotations

import copy
import datetime
import runpy
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
validate = runpy.run_path(str(ROOT / "scripts" / "check-macos-provisioning.py"))["validate"]

NOW = datetime.datetime(2026, 12, 18, 12, 0, 0)
FUTURE = datetime.datetime(2027, 12, 18, 12, 0, 0)
PAST = datetime.datetime(2026, 1, 1, 0, 0, 0)
LEAF_CERT = b"fake-developer-id-leaf-cert-der-bytes"


def _valid_profile() -> dict:
    return {
        "Platform": ["OSX"],
        "TeamIdentifier": ["TEAM123456"],
        "DeveloperCertificates": [LEAF_CERT],
        "ProvisionsAllDevices": True,
        "ExpirationDate": FUTURE,
        "Entitlements": {
            "com.apple.developer.team-identifier": "TEAM123456",
            "com.apple.application-identifier": "TEAM123456.com.source-inc.gents.cli",
            "com.apple.developer.devicecheck.app-attest-opt-in": ["CDhash"],
            "keychain-access-groups": ["TEAM123456.*"],
        },
    }


class CheckMacosProvisioningTest(unittest.TestCase):
    def test_accepts_valid_developer_id_profile_with_cdhash_and_matching_cert(self) -> None:
        validate(
            _valid_profile(),
            "com.source-inc.gents.cli",
            "TEAM123456",
            NOW,
            require_keychain_group="TEAM123456.com.source-inc.gents",
            signing_cert_der=LEAF_CERT,
        )

    def test_rejects_mismatched_signing_certificate(self) -> None:
        with self.assertRaisesRegex(ValueError, "DeveloperCertificates"):
            validate(
                _valid_profile(),
                "com.source-inc.gents.cli",
                "TEAM123456",
                NOW,
                signing_cert_der=b"different-rotated-cert-der-bytes",
            )

    def test_rejects_missing_platform_team_identifier_or_developer_certificates(self) -> None:
        for key in ("Platform", "TeamIdentifier", "DeveloperCertificates"):
            with self.subTest(missing=key):
                p = _valid_profile()
                del p[key]
                with self.assertRaises(ValueError):
                    validate(p, "com.source-inc.gents.cli", "TEAM123456", NOW)

    def test_rejects_wrong_team_or_app_id(self) -> None:
        p = _valid_profile()
        with self.assertRaises(ValueError):
            validate(p, "com.source-inc.gents.cli", "OTHERTEAM1", NOW)
        with self.assertRaises(ValueError):
            validate(p, "com.source-inc.gents.other", "TEAM123456", NOW)

        wildcard = _valid_profile()
        wildcard["Entitlements"]["com.apple.application-identifier"] = "TEAM123456.*"
        with self.assertRaises(ValueError):
            validate(wildcard, "com.source-inc.gents.cli", "TEAM123456", NOW)

    def test_rejects_missing_app_attest_cdhash_opt_in(self) -> None:
        p = _valid_profile()
        del p["Entitlements"]["com.apple.developer.devicecheck.app-attest-opt-in"]
        with self.assertRaisesRegex(ValueError, "CDhash"):
            validate(p, "com.source-inc.gents.cli", "TEAM123456", NOW)
        validate(
            p,
            "com.source-inc.gents.cli",
            "TEAM123456",
            NOW,
            require_app_attest_cdhash=False,
        )

    def test_rejects_development_profile_unless_allowed(self) -> None:
        dev = _valid_profile()
        del dev["ProvisionsAllDevices"]
        dev["ProvisionedDevices"] = ["00008112-000000000000001E"]
        with self.assertRaisesRegex(ValueError, "Developer ID"):
            validate(dev, "com.source-inc.gents.cli", "TEAM123456", NOW)
        validate(dev, "com.source-inc.gents.cli", "TEAM123456", NOW, allow_dev_profile=True)

    def test_rejects_get_task_allow_even_with_allow_dev_profile(self) -> None:
        for key in ("com.apple.security.get-task-allow", "get-task-allow"):
            with self.subTest(key=key):
                p = _valid_profile()
                p["Entitlements"][key] = True
                with self.assertRaisesRegex(ValueError, "get-task-allow"):
                    validate(
                        p,
                        "com.source-inc.gents.cli",
                        "TEAM123456",
                        NOW,
                        allow_dev_profile=True,
                    )

    def test_rejects_wrong_team_keychain_group_even_with_team_wildcard(self) -> None:
        for bad_group in ("WRONGTEAM.com.source-inc.gents", "com.source-inc.gents", "TEAM123456."):
            with self.subTest(bad_group=bad_group):
                with self.assertRaisesRegex(ValueError, "must start with"):
                    validate(
                        _valid_profile(),
                        "com.source-inc.gents.cli",
                        "TEAM123456",
                        NOW,
                        require_keychain_group=bad_group,
                    )

    def test_rejects_expired_or_wrong_platform_or_missing_keychain_group(self) -> None:
        expired = _valid_profile()
        expired["ExpirationDate"] = PAST
        with self.assertRaisesRegex(ValueError, "expired"):
            validate(expired, "com.source-inc.gents.cli", "TEAM123456", NOW)

        ios_only = _valid_profile()
        ios_only["Platform"] = ["iOS"]
        with self.assertRaisesRegex(ValueError, "OSX"):
            validate(ios_only, "com.source-inc.gents.cli", "TEAM123456", NOW)

        narrow_kc = copy.deepcopy(_valid_profile())
        narrow_kc["Entitlements"]["keychain-access-groups"] = ["TEAM123456.com.other"]
        with self.assertRaisesRegex(ValueError, "keychain-access-groups"):
            validate(
                narrow_kc,
                "com.source-inc.gents.cli",
                "TEAM123456",
                NOW,
                require_keychain_group="TEAM123456.com.source-inc.gents",
            )


if __name__ == "__main__":
    unittest.main()

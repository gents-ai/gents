import datetime
import json
import os
import plistlib
import tempfile
from pathlib import Path
import runpy
import unittest
from unittest.mock import patch


checks = runpy.run_path(str(Path(__file__).with_name("check-ios-provisioning.py")))
validate = checks["validate"]
NOW = datetime.datetime(2026, 12, 4)
TEAM = "TEAM"
BUNDLE = "com.example.test"


class ProfileTests(unittest.TestCase):
    def setUp(self):
        self.profile = {
            "Platform": ["iOS", "visionOS"],
            "DeveloperCertificates": [b"distribution certificate"],
            "Entitlements": {
                "application-identifier": "PREFIX." + BUNDLE,
                "com.apple.developer.team-identifier": TEAM,
            },
            "ExpirationDate": NOW + datetime.timedelta(days=1),
        }

    def test_accepts_explicit_distribution_profile(self):
        validate(self.profile, BUNDLE, TEAM, NOW)

    def test_requires_ios_and_one_distribution_certificate(self):
        for platforms in (None, ["OSX"], ["tvOS"], "iOS"):
            with self.subTest(platforms=platforms), self.assertRaisesRegex(ValueError, "platform"):
                validate({**self.profile, "Platform": platforms}, BUNDLE, TEAM, NOW)
        for certificates in (None, [], [b""], ["certificate"], [b"first", b"second"]):
            with self.subTest(certificates=certificates), self.assertRaisesRegex(ValueError, "certificate"):
                validate({**self.profile, "DeveloperCertificates": certificates}, BUNDLE, TEAM, NOW)

    def test_refuses_team_and_identifier_mismatches(self):
        with self.assertRaisesRegex(ValueError, "different Apple Developer team"):
            validate(self.profile, BUNDLE, "OTHER", NOW)
        for identifier in ("PREFIX.com.example.other", "PREFIX.com.example.*"):
            self.profile["Entitlements"]["application-identifier"] = identifier
            with self.subTest(identifier=identifier), self.assertRaisesRegex(ValueError, "explicit"):
                validate(self.profile, BUNDLE, TEAM, NOW)

    def test_refuses_profiles_for_development_or_direct_device_distribution(self):
        for fields in ({"ProvisionedDevices": []}, {"ProvisionsAllDevices": True}):
            with self.subTest(fields=fields), self.assertRaisesRegex(ValueError, "distribution"):
                validate({**self.profile, **fields}, BUNDLE, TEAM, NOW)
        self.profile["Entitlements"]["get-task-allow"] = True
        with self.assertRaisesRegex(ValueError, "distribution"):
            validate(self.profile, BUNDLE, TEAM, NOW)

    def test_refuses_invalid_or_expired_profiles(self):
        with self.assertRaisesRegex(ValueError, "no entitlements"):
            validate([], BUNDLE, TEAM, NOW)
        for expires in (None, NOW, NOW - datetime.timedelta(days=1)):
            with self.subTest(expires=expires), self.assertRaisesRegex(ValueError, "expired"):
                validate({**self.profile, "ExpirationDate": expires}, BUNDLE, TEAM, NOW)


class ExportTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.app = Path(temp.name)
        config = self.app / "src-tauri"
        config.mkdir()
        (config / "tauri.conf.json").write_text(
            json.dumps({"identifier": BUNDLE, "version": "1.0.0-rc8+build"})
        )
        (config / "tauri.ios.conf.json").write_text(
            json.dumps({"bundle": {"iOS": {"developmentTeam": TEAM}}})
        )
        self.entitlements = {
            "application-identifier": "PREFIX." + BUNDLE,
            "com.apple.developer.team-identifier": TEAM,
        }
        self.profile = {
            "Platform": ["iOS"],
            "DeveloperCertificates": [b"distribution certificate"],
            "Entitlements": self.entitlements.copy(),
            "ExpirationDate": datetime.datetime(2099, 1, 1),
        }
        self.embedded = {**self.profile, "Entitlements": self.entitlements.copy()}
        self.info = {
            "CFBundleIdentifier": BUNDLE,
            "CFBundleShortVersionString": "1.0.0",
            "CFBundleVersion": "42",
            "DTPlatformName": "iphoneos",
        }

    def check(self, **info_overrides):
        files = []
        for name, data in (
            ("profile", self.profile),
            ("embedded", self.embedded),
            ("info", {**self.info, **info_overrides}),
            ("entitlements", self.entitlements),
        ):
            path = self.app / name
            path.write_bytes(plistlib.dumps(data))
            files.append(path)
        with patch.dict(os.environ, IOS_BUILD_NUMBER="42"):
            checks["main"](files[0], self.app, *files[1:])

    def test_accepts_matching_device_export(self):
        self.check()

    def test_rejects_device_profile_in_export(self):
        self.embedded["ProvisionedDevices"] = ["device"]
        with self.assertRaisesRegex(ValueError, "distribution"):
            self.check()

    def test_rejects_wrong_platform_or_certificate_in_export(self):
        self.embedded["Platform"] = ["OSX"]
        with self.assertRaisesRegex(ValueError, "platform"):
            self.check()
        self.embedded["Platform"] = ["iOS"]
        self.embedded["DeveloperCertificates"] = [b"another certificate"]
        with self.assertRaisesRegex(ValueError, "different distribution certificate"):
            self.check()

    def test_rejects_different_prefix_in_embedded_profile(self):
        self.embedded["Entitlements"]["application-identifier"] = "OTHER." + BUNDLE
        with self.assertRaisesRegex(ValueError, "embedded profile"):
            self.check()

    def test_rejects_wrong_signed_prefix_even_with_correct_bundle_suffix(self):
        self.entitlements["application-identifier"] = "OTHER." + BUNDLE
        with self.assertRaisesRegex(ValueError, "signed application identifier"):
            self.check()

    def test_rejects_development_entitlement(self):
        self.entitlements["get-task-allow"] = True
        with self.assertRaisesRegex(ValueError, "development signing"):
            self.check()

    def test_rejects_wrong_build_or_platform(self):
        for key, value in (("CFBundleVersion", "41"), ("DTPlatformName", "iphonesimulator")):
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, key):
                self.check(**{key: value})


if __name__ == "__main__":
    unittest.main()
